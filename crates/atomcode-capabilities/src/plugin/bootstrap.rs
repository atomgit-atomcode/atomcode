//! First-startup install + per-startup sync hooks for the plugin
//! marketplace layer.
//!
//! Two distinct user journeys land here:
//!
//! 1. **Fresh install** — atomcode runs for the first time on a host
//!    that has never run it. The marker file
//!    `$ATOMCODE_HOME/.plugin_bootstrap_v2` does not exist. We `git clone`
//!    the official `atomcode-plugins-official` marketplace and touch the
//!    marker.
//!    Failure (no network, no git on PATH, upstream down) is logged
//!    to `$ATOMCODE_HOME/stderr.log` and swallowed — startup proceeds
//!    without skills. Direct file writes avoid stderr-fd leakage into
//!    the TUI input box on Windows (raw-mode cursor sits at the prompt).
//!
//! 2. **Every startup** — we `git pull --ff-only` every installed
//!    marketplace so the plugins stay in sync with the remote.
//!    This runs on every launch (not just upgrades) so that new
//!    plugins published to official marketplaces are discovered
//!    promptly. Same swallowed-failure semantics.
//!
//! The marker file makes (1) a one-time event. If the user later runs
//! `/plugin marketplace remove atomcode`, the marker stays and we
//! respect their intent — no re-install on subsequent startups. To
//! force a re-bootstrap, the user can `rm $ATOMCODE_HOME/.plugin_bootstrap_v2`.
//!
//! Both functions are best-effort and never propagate errors —
//! atomcode must remain usable on offline machines, in air-gapped
//! corporate environments, on systems without git, etc.

use atomcode_config::config::Config;
use atomcode_i18n::product::{t, Msg};

use super::installer::{install, list_installed};
use super::marketplace::{add_marketplace, list_marketplaces, update_marketplace};
use super::PluginJobEvent;
use crate::ProductDirs;
use std::io::Write;

/// Append a diagnostic line to `$ATOMCODE_HOME/stderr.log`.
///
/// This replaces the previous `eprintln!` approach, which leaked into
/// the TUI input box on Windows when the terminal was already in raw
/// mode (the cursor sits at the prompt footer, so stderr-fd writes
/// rendered "inside" the input area). Direct file I/O is cross-platform
/// and avoids the fd-sharing problem entirely.
///
/// Best-effort: if the home dir can't be resolved or the file can't
/// be opened, silently drop the line — bootstrap failures are already
/// reported through `PluginJobEvent` channels.
fn log_to_file(dirs: &ProductDirs, msg: &str) {
    let home = dirs.user();
    if std::fs::create_dir_all(&home).is_err() {
        return;
    }
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(home.join("stderr.log"))
    else {
        return;
    };
    let _ = std::io::Write::write_all(&mut file, msg.as_bytes());
    let _ = file.write_all(b"\n");
}

/// Public git URLs for the default marketplaces — the official AtomCode
/// plugin registry and the legacy AtomCode skills bag. The plugin
/// installer dispatches on the SOURCE field (the URL we cloned from),
/// so each URL here is the identity of a bootstrapped "default" entry.
/// To add another default marketplace in a future release, append its
/// URL to the list and bump BOOTSTRAP_MARKER_FILENAME so existing users
/// re-bootstrap.
pub fn default_skills_urls() -> &'static [String] {
    atomcode_config::endpoints::plugin_marketplaces()
}

/// Subset of [`default_skills_urls`]: only plugins from marketplaces
/// listed here are auto-installed (both on fresh bootstrap and after
/// post-upgrade `git pull`). `atomcode-plugins-official` is purposely
/// excluded — it is registered for discoverability, not force-installed.
fn default_auto_install_urls() -> &'static [String] {
    atomcode_config::endpoints::plugin_auto_install()
}

/// Versioned bootstrap marker. Bumped v1 → v2 when the default
/// marketplace was repointed from the legacy `atomcode-skills` bag to the
/// official `atomcode-plugins-official` registry, so existing users
/// re-bootstrap onto the new default exactly once. Bump again when
/// introducing a future bootstrap step (e.g. a second default marketplace).
const BOOTSTRAP_MARKER_FILENAME: &str = ".plugin_bootstrap_v2";

/// Throttle marker for marketplace auto-update. Holds an RFC3339 timestamp of
/// the last refresh cycle so we don't re-`git pull` every marketplace on every
/// single launch — a burst of `git.exe` spawns at startup that wastes work and
/// trips Windows AV heuristics ("remote thread injection"). Mirrors how
/// oh-my-pi throttles its marketplace catalog refresh to a 24h staleness window.
const MARKETPLACE_REFRESH_MARKER_FILENAME: &str = ".marketplaces_refreshed_at";
/// How stale the marker may get before another auto-refresh is allowed.
const MARKETPLACE_REFRESH_INTERVAL_HOURS: i64 = 24;

/// Entry point for both Plan A (auto-install default skills) and
/// Plan B (sync installed marketplaces). Call once at startup AFTER
/// `Config::load` and AFTER any pending self-upgrade has re-exec'd.
/// Synchronous — runs `git` subprocesses inline; budget roughly 1-3 s
/// on a warm path, longer on first install.
///
/// Plan B is throttled: the marketplace refresh runs at most once per
/// [`MARKETPLACE_REFRESH_INTERVAL_HOURS`] (tracked via
/// [`MARKETPLACE_REFRESH_MARKER_FILENAME`]), so most launches spawn no
/// per-marketplace `git` at all — see [`marketplace_refresh_due_now`].
///
/// Returns the list of `PluginJobEvent`s the caller should forward to
/// the TUI event loop so the user sees a toast (e.g. "marketplace
/// `atomcode` added at abc1234 (3 plugins)"). Diagnostic lines are
/// written to `<user tree>/stderr.log` for posterity. No-op cases
/// (marker already present, no marketplaces to refresh, nothing
/// changed under HEAD) return an empty vec.
pub fn run_startup_hooks(config: &Config, dirs: &ProductDirs) -> Vec<PluginJobEvent> {
    let mut events = Vec::new();

    // Early check: if git is not available, skip both auto-install and
    // auto-update entirely and emit a single friendly message instead of
    // per-marketplace spawn failures that confuse users on machines without
    // git on PATH (common on macOS GUI-launched processes that don't inherit
    // the user's shell profile).
    if super::marketplace::find_git().is_err() {
        log_to_file(dirs, &t(Msg::CapGitInstalledPathPluginMarketplaceAuto));
        events.push(PluginJobEvent::GitNotFound);
        return events;
    }

    if config.plugin.auto_install_default_skills {
        events.extend(maybe_install_default_skills(dirs));
    }
    if config.plugin.auto_update_marketplaces
        && !atomcode_config::config::offline::is_offline_active()
        && marketplace_refresh_due_now(dirs)
    {
        events.extend(refresh_installed_marketplaces(dirs));
        // Stamp after the attempt so the next launch inside the throttle
        // window skips the per-marketplace `git` spawns entirely.
        touch_marketplace_refresh_marker(dirs);
    }
    events
}

fn bootstrap_marker_path(dirs: &ProductDirs) -> std::path::PathBuf {
    // Lives directly under the user tree (the canonical config dir),
    // not nested under `plugins/` — it's a per-user run-state flag,
    // not a plugin asset. Same neighbourhood as
    // `.telemetry_notice_shown`.
    dirs.user().join(BOOTSTRAP_MARKER_FILENAME)
}

fn marker_exists(dirs: &ProductDirs) -> bool {
    bootstrap_marker_path(dirs).exists()
}

fn touch_marker(dirs: &ProductDirs) {
    let path = bootstrap_marker_path(dirs);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, b"");
}

fn marketplace_refresh_marker_path(dirs: &ProductDirs) -> std::path::PathBuf {
    dirs.user().join(MARKETPLACE_REFRESH_MARKER_FILENAME)
}

/// Pure throttle decision for marketplace auto-update: is a refresh due?
///
/// - `None` (never refreshed, or an unreadable/garbled marker) → due.
/// - Elapsed ≥ `interval` → due.
/// - A timestamp in the FUTURE (clock skew, or a marker copied from a machine
///   with a wrong clock) is ALSO treated as due, so a bad marker can never
///   wedge auto-update off forever.
fn refresh_is_due(
    last: Option<chrono::DateTime<chrono::Utc>>,
    now: chrono::DateTime<chrono::Utc>,
    interval: chrono::Duration,
) -> bool {
    match last {
        None => true,
        Some(t) => {
            let elapsed = now.signed_duration_since(t);
            elapsed >= interval || elapsed < chrono::Duration::zero()
        }
    }
}

/// Read the last-refresh marker and decide whether a refresh is due now.
fn marketplace_refresh_due_now(dirs: &ProductDirs) -> bool {
    let last = std::fs::read_to_string(marketplace_refresh_marker_path(dirs))
        .ok()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s.trim()).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc));
    refresh_is_due(
        last,
        chrono::Utc::now(),
        chrono::Duration::hours(MARKETPLACE_REFRESH_INTERVAL_HOURS),
    )
}

/// Stamp "we just ran an auto-refresh cycle". Written AFTER the attempt (even a
/// partial/failed one) — the point is to throttle the git-spawn cadence, and a
/// failed attempt still spawned git, so we don't want to retry it next launch.
fn touch_marketplace_refresh_marker(dirs: &ProductDirs) {
    let path = marketplace_refresh_marker_path(dirs);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(&path, chrono::Utc::now().to_rfc3339().as_bytes());
}

fn should_auto_install(source_url: &str) -> bool {
    default_auto_install_urls()
        .iter()
        .any(|u| u.eq_ignore_ascii_case(source_url))
}

/// Plan A: clone the default plugin marketplaces into
/// `<user tree>/plugins/marketplaces/<name>/` and install every
/// plugin listed in their manifests. Iterates [`default_skills_urls`].
/// After this attempt — successful or not — the marker is written so
/// the next startup doesn't try again.
///
/// If a marketplace is already installed (from a prior session or a
/// manual `/plugin marketplace add`) but its plugins haven't been
/// installed yet, this bootstraps those plugins too — the marketplace
/// clone is skipped but the install loop still runs.
///
/// Returns one `PluginJobEvent` per marketplace/plugin actually
/// installed, or one `Failed` event per failure.
fn maybe_install_default_skills(dirs: &ProductDirs) -> Vec<PluginJobEvent> {
    if marker_exists(dirs) {
        return vec![];
    }

    // Fresh clone vs. already-installed marketplace: the latter was
    // cloned by a prior bootstrap that didn't call `install()` (before
    // we added the auto-install loop), or by a manual
    // `/plugin marketplace add`. Either way, the marketplace entry
    // exists but its plugins may not — we still need to run the install
    // loop on the already-installed entry.
    let installed = list_marketplaces(dirs).unwrap_or_default();

    let mut events = Vec::new();

    for url in default_skills_urls() {
        // Marketplace already installed? Use the existing entry.
        let already = installed
            .iter()
            .find(|m| m.source.eq_ignore_ascii_case(url));

        if let Some(mp) = already {
            if should_auto_install(url) {
                install_plugins_from_marketplace(dirs, &mut events, &mp.name, &mp.plugins);
            }
            continue;
        }

        match add_marketplace(dirs, url) {
            Ok(info) => {
                let mp_name = info.name.clone();
                let plugins = info.plugins.clone();
                log_to_file(
                    dirs,
                    &t(Msg::CapAutoInstalledPluginMarketplaceCommit {
                        mp_name: &mp_name.to_string(),
                        git_commit: &short_commit(&info.git_commit).to_string(),
                    })
                    .into_owned(),
                );
                events.push(PluginJobEvent::MarketplaceAdded(info));
                if should_auto_install(url) {
                    install_plugins_from_marketplace(dirs, &mut events, &mp_name, &plugins);
                }
            }
            Err(e) => {
                let msg = auto_install_failure_msg(url, &e);
                log_to_file(dirs, &format!("⚠ {msg}"));
                events.push(PluginJobEvent::Failed {
                    op: "auto-install".into(),
                    msg,
                });
            }
        }
    }

    // Mark the bootstrap as attempted. Even on failure we don't want
    // to retry on every launch — that turns into a flapping network
    // probe. The user can delete the marker to force a retry.
    touch_marker(dirs);
    events
}

/// Build the message for a failed marketplace auto-install. The actionable
/// recovery hint (`/plugin marketplace add …`) is placed FIRST, before the
/// `{e:#}` error chain — the driver renders this as a CALM one-line yellow
/// Warning via `msg.lines().next()`, and `{e:#}` is often multi-line (git
/// stderr), so anything after it would be dropped. Keeping the hint on line 1
/// guarantees the user still sees how to recover.
fn auto_install_failure_msg(url: &str, err: &anyhow::Error) -> String {
    t(Msg::CapMarketplaceInstalledYetRunPluginMarketplace {
        url: &url.to_string(),
        error: &format!("{:#}", err),
    })
    .into_owned()
}

/// Install each plugin from a marketplace's manifest. Failures for
/// individual plugins are logged but swallowed so one bad plugin
/// doesn't block the rest.
fn install_plugins_from_marketplace(
    dirs: &ProductDirs,
    events: &mut Vec<PluginJobEvent>,
    mp_name: &str,
    plugins: &[String],
) {
    for plugin in plugins {
        match install(dirs, plugin, mp_name, super::state::InstallScope::User) {
            Ok(pi) => {
                log_to_file(
                    dirs,
                    &t(Msg::CapInstalledPluginMarketplace {
                        plugin: &pi.plugin.to_string(),
                        marketplace: &pi.marketplace.to_string(),
                        mp_name: &mp_name.to_string(),
                    })
                    .into_owned(),
                );
                events.push(PluginJobEvent::PluginInstalled(pi));
            }
            Err(e) => {
                // AlreadyInstalledError is benign — the plugin was
                // registered during an earlier bootstrap attempt (e.g.
                // re-run after deleting the marker).
                let msg = t(Msg::CapAutoInstallPluginFailed {
                    plugin: &plugin.to_string(),
                    mp_name: &mp_name.to_string(),
                    error: &format!("{:#}", e),
                })
                .into_owned();
                log_to_file(dirs, &format!("  ⚠ {msg}"));
                events.push(PluginJobEvent::Failed {
                    op: "auto-install-plugin".into(),
                    msg,
                });
            }
        }
    }
}

/// Plan B: best-effort `git pull --ff-only` on every installed
/// marketplace. Runs on **every startup** (not just upgrades) so that
/// new plugins published to official marketplaces are discovered
/// promptly.
///
/// Returns one `PluginJobEvent` per marketplace whose HEAD actually
/// moved, plus one `Failed` event per pull error. No-op pulls (HEAD
/// unchanged) produce no event — keeps the toast lane quiet when
/// there's nothing the user needs to know about.
fn refresh_installed_marketplaces(dirs: &ProductDirs) -> Vec<PluginJobEvent> {
    let mut events = Vec::new();
    let list = match list_marketplaces(dirs) {
        Ok(l) => l,
        Err(e) => {
            let msg = t(Msg::CapNotEnumerateMarketplacesAutoUpdate {
                error: &format!("{:#}", e),
            })
            .into_owned();
            log_to_file(dirs, &format!("⚠ {msg}"));
            events.push(PluginJobEvent::Failed {
                op: "auto-update".into(),
                msg,
            });
            return events;
        }
    };
    if list.is_empty() {
        return events;
    }
    let mut failures: Vec<(String, String)> = Vec::new();
    for entry in list {
        match update_marketplace(dirs, &entry.name) {
            Ok(info) => {
                if info.git_commit != entry.git_commit {
                    let is_auto = should_auto_install(&entry.source);
                    let name = info.name.clone();
                    let plugins = info.plugins.clone();
                    log_to_file(
                        dirs,
                        &t(Msg::CapUpdatedMarketplace {
                            name: &entry.name.to_string(),
                            git_commit: &short_commit(&entry.git_commit).to_string(),
                            git_commit2: &short_commit(&info.git_commit).to_string(),
                        })
                        .into_owned(),
                    );
                    events.push(PluginJobEvent::MarketplaceUpdated(info));
                    if is_auto {
                        // Only install plugins not already present — avoids
                        // AlreadyInstalledError noise on every upgrade.
                        let installed = list_installed(dirs).unwrap_or_default();
                        let installed_names: std::collections::HashSet<&str> =
                            installed.iter().map(|i| i.plugin.as_str()).collect();
                        let new_plugins: Vec<String> = plugins
                            .iter()
                            .filter(|p| !installed_names.contains(p.as_str()))
                            .cloned()
                            .collect();
                        if !new_plugins.is_empty() {
                            install_plugins_from_marketplace(
                                dirs,
                                &mut events,
                                &name,
                                &new_plugins,
                            );
                        }
                    }
                }
            }
            Err(e) => {
                // Full detail ALWAYS to the log for troubleshooting; the user-facing
                // surface is collapsed below so N simultaneous failures (offline / host
                // down hits every marketplace in the same pass) don't fan out to N
                // near-identical "sync skipped" warnings (issue #1368).
                log_to_file(
                    dirs,
                    &t(Msg::CapAutoUpdateMarketplaceFailed {
                        name: &entry.name.to_string(),
                        error: &format!("{:#}", e),
                    })
                    .into_owned(),
                );
                failures.push((entry.name.clone(), format!("{e:#}")));
            }
        }
    }
    if let Some(msg) = collapse_auto_update_failures(&failures) {
        events.push(PluginJobEvent::Failed {
            op: "auto-update".into(),
            msg,
        });
    }
    events
}

/// Collapse the per-marketplace auto-update failures from ONE refresh pass into a
/// single user-facing message. N separate warnings are noise — offline / host-down
/// hits every installed marketplace at once, and the full per-marketplace detail is
/// already in the log. `None` when nothing failed; a lone failure keeps its detailed
/// one-liner; multiple collapse to `count + names + the first (representative) reason`
/// (all failures usually share the same cause, so the first stands in for the rest).
fn collapse_auto_update_failures(failures: &[(String, String)]) -> Option<String> {
    match failures {
        [] => None,
        [(name, reason)] => Some(
            t(Msg::CapAutoUpdateMarketplaceFailed2 {
                name: &name.to_string(),
                reason: &reason.to_string(),
            })
            .into_owned(),
        ),
        [(_, first_reason), ..] => {
            let names = failures
                .iter()
                .map(|(name, _)| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ");
            Some(
                t(Msg::CapAutoUpdateSkippedMarketplacesSeeLog {
                    failures: &failures.len().to_string(),
                    names: &names.to_string(),
                    first_reason: &first_reason.to_string(),
                })
                .into_owned(),
            )
        }
    }
}

fn short_commit(sha: &str) -> &str {
    if sha.len() >= 7 {
        &sha[..7]
    } else {
        sha
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_commit_truncates_long_shas() {
        assert_eq!(short_commit("0123456789abcdef"), "0123456");
    }

    #[test]
    fn collapse_auto_update_failures_none_when_empty() {
        assert_eq!(collapse_auto_update_failures(&[]), None);
    }

    #[test]
    fn collapse_auto_update_failures_single_keeps_detail() {
        let f = [(
            "skills".to_string(),
            "git pull failed: fatal: boom".to_string(),
        )];
        let msg = collapse_auto_update_failures(&f).expect("one failure → a message");
        // A lone failure keeps its full detailed one-liner (no count/summary framing).
        assert_eq!(
            msg,
            "auto-update of marketplace `skills` failed: git pull failed: fatal: boom"
        );
    }

    #[test]
    fn collapse_auto_update_failures_multiple_collapse_to_one_summary() {
        let f = [
            (
                "atomcode-plugins-official".to_string(),
                "git pull failed: fatal: unable to access: Could not connect".to_string(),
            ),
            (
                "atomcode-skills".to_string(),
                "git pull failed: fatal: unable to access: Could not connect".to_string(),
            ),
        ];
        let msg = collapse_auto_update_failures(&f).expect("failures → a message");
        // ONE summary: count + BOTH names + the first (representative) reason.
        assert!(msg.contains("2 marketplaces"), "{msg}");
        assert!(msg.contains("`atomcode-plugins-official`"), "{msg}");
        assert!(msg.contains("`atomcode-skills`"), "{msg}");
        assert!(
            msg.contains("Could not connect"),
            "representative reason kept: {msg}"
        );
        assert!(
            msg.contains("see log"),
            "points at the log for the rest: {msg}"
        );
    }

    #[test]
    fn refresh_due_when_never_refreshed() {
        let now = chrono::Utc::now();
        assert!(refresh_is_due(None, now, chrono::Duration::hours(24)));
    }

    #[test]
    fn refresh_due_after_interval_elapsed() {
        let now = chrono::Utc::now();
        let last = now - chrono::Duration::hours(25);
        assert!(refresh_is_due(Some(last), now, chrono::Duration::hours(24)));
    }

    #[test]
    fn refresh_due_exactly_at_interval_boundary() {
        let now = chrono::Utc::now();
        let last = now - chrono::Duration::hours(24);
        assert!(refresh_is_due(Some(last), now, chrono::Duration::hours(24)));
    }

    #[test]
    fn refresh_not_due_within_interval() {
        let now = chrono::Utc::now();
        let last = now - chrono::Duration::hours(1);
        assert!(!refresh_is_due(
            Some(last),
            now,
            chrono::Duration::hours(24)
        ));
    }

    #[test]
    fn refresh_due_on_future_marker_never_wedges() {
        // Clock skew / a marker copied from a machine with a wrong clock must
        // not disable auto-update forever — a future timestamp is "due".
        let now = chrono::Utc::now();
        let last = now + chrono::Duration::hours(5);
        assert!(refresh_is_due(Some(last), now, chrono::Duration::hours(24)));
    }

    #[test]
    fn auto_install_failure_msg_keeps_recovery_hint_on_first_line() {
        // The driver renders this as a one-line Warning (`msg.lines().next()`),
        // and `{e:#}` is often multi-line git stderr — the actionable
        // `/plugin marketplace add` hint MUST survive on line 1.
        let err = anyhow::anyhow!("git clone failed")
            .context("stderr line 1\nstderr line 2\nstderr line 3");
        let msg = auto_install_failure_msg("https://atomgit.com/x/y.git", &err);
        let first = msg.lines().next().unwrap();
        assert!(
            first.contains("/plugin marketplace add https://atomgit.com/x/y.git"),
            "recovery hint must be on the first line: {first:?}"
        );
        assert!(first.contains("when ready"), "first line: {first:?}");
        // The error detail is still present (later in the message) — nothing lost.
        assert!(
            msg.contains("stderr line 3"),
            "full error retained: {msg:?}"
        );
    }

    #[test]
    fn short_commit_passes_through_short_input() {
        assert_eq!(short_commit("abc"), "abc");
        assert_eq!(short_commit(""), "");
    }

    #[test]
    fn marker_path_uses_versioned_filename() {
        // The marker sits directly in the user tree handed in, under the
        // versioned name so future bootstrap-v2 introductions don't
        // accidentally overwrite v1's marker.
        let p = bootstrap_marker_path(&ProductDirs::new("/the/tree", ".ours"));
        assert_eq!(
            p,
            std::path::Path::new("/the/tree").join(BOOTSTRAP_MARKER_FILENAME),
            "marker path must end with versioned filename, got {:?}",
            p
        );
    }
}
