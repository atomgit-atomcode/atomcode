//! Shared human authorization flow for CLI and the launcher's TUI row.
use anyhow::{bail, Result};
use atomcode_i18n::product::{t, Msg};
use std::{
    path::Path,
    time::{Duration, Instant},
};

pub fn online() -> Result<()> {
    if atomcode_config::config::offline::is_offline_active() {
        bail!(t(Msg::GrapeOffline));
    }
    Ok(())
}

pub fn status(user_dir: &Path) -> Result<String> {
    Ok(match atomcode_auth::grape::load(user_dir)? {
        Some(c) => t(Msg::GrapeStatusConnected {
            account: &c.username,
            server: &c.server,
        })
        .into_owned(),
        None => t(Msg::GrapeStatusNotConnected {
            app: atomcode_auth::grape::CLOUD_APP,
        })
        .into_owned(),
    })
}

pub fn connect(
    user_dir: &Path,
    server: &str,
    no_browser: bool,
    say: &dyn Fn(&str),
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    online()?;
    let _lease = atomcode_auth::grape::lease(user_dir)?;
    let previous = atomcode_auth::grape::load(user_dir)?;
    if let Some(previous) = &previous {
        if previous.server != atomcode_auth::grape::server_url(server)?.as_str() {
            bail!(t(Msg::GrapeOtherService));
        }
    }
    if cancelled() {
        bail!(t(Msg::GrapeCancelledUnchanged));
    }
    let pending = atomcode_auth::grape::start(server)?;
    say(&t(Msg::GrapeAuthorize {
        code: &pending.user_code,
        url: &pending.verification_url,
    }));
    if cancelled() {
        bail!(t(Msg::GrapeCancelledUnchanged));
    }
    if !no_browser && atomcode_auth::oauth::open_browser(&pending.verification_url).is_err() {
        say(&t(Msg::GrapeOpenByHand));
    }
    let deadline = Instant::now() + Duration::from_secs(pending.expires_in);
    let mut interval = pending.interval;
    loop {
        let next = Instant::now() + Duration::from_secs(interval);
        if next >= deadline {
            bail!(t(Msg::GrapeExpired));
        }
        while Instant::now() < next {
            if cancelled() {
                bail!(t(Msg::GrapeCancelledUnchanged));
            }
            std::thread::sleep(
                Duration::from_millis(100).min(next.saturating_duration_since(Instant::now())),
            );
        }
        match pending.poll()? {
            atomcode_auth::grape::Poll::Pending => {}
            atomcode_auth::grape::Poll::SlowDown => interval = interval.saturating_add(5),
            atomcode_auth::grape::Poll::Connected(c) => {
                // A reply arriving after cancellation must never replace the local connection.
                if cancelled() {
                    if atomcode_auth::grape::revoke(&c).is_err() {
                        bail!(t(Msg::GrapeCancelledKeyLeft));
                    }
                    bail!(t(Msg::GrapeCancelledUnchanged));
                }
                if let Err(error) = c.save(user_dir) {
                    if atomcode_auth::grape::revoke(&c).is_err() {
                        say(&t(Msg::GrapeNewKeyLeft));
                    }
                    return Err(error);
                }
                if let Some(old) = &previous {
                    if atomcode_auth::grape::revoke(old).is_err() {
                        say(&t(Msg::GrapeOldKeyLeft));
                    }
                }
                say(&t(Msg::GrapeConnected {
                    account: &c.username,
                    server: &c.server,
                }));
                return Ok(());
            }
        }
    }
}
