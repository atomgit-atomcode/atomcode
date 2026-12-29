//! Launch the installed HarmonyOS app through the exported ability. A HAP does
//! not put an executable in any of the Linux desktop installation directories.

use atomcode_i18n::screen::{t as tr, Msg};

const BUNDLES: [&str; 2] = ["com.atomgit.atomcode.desktop", "com.atomgit.atomcode"];

/// How long a cold start may take to show a process when `aa` said nothing.
const START_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug, PartialEq)]
pub(crate) enum Launch {
    Opened(&'static str),
    Missing,
    /// It is installed, or the reason has nothing to do with being installed.
    Failed(String),
    /// It did not start, and it may be that it is not installed: `bm` answers
    /// an unknown bundle and a refused query with the same general error.
    Unconfirmed(String),
}

impl Launch {
    /// What `/desktop` answers.
    pub(crate) fn message(&self) -> String {
        let url = super::download_url();
        match self {
            Launch::Opened(path) => tr(Msg::DesktopOpening {
                name: "AtomCode",
                path,
            }),
            Launch::Failed(error) => tr(Msg::DesktopLaunchFailed {
                path: "AtomCode",
                error,
            }),
            Launch::Unconfirmed(error) => tr(Msg::DesktopLaunchUnconfirmed {
                path: "AtomCode",
                error,
                url,
            }),
            Launch::Missing => tr(Msg::DesktopNotInstalled { url }),
        }
        .into_owned()
    }
}

#[cfg(target_env = "ohos")]
async fn run(tool: &str, args: &[&str]) -> Result<(bool, String), String> {
    use atomcode_config::i18n::{t as pt, Msg as PMsg};
    use std::process::Stdio;
    use std::time::Duration;

    let mut cmd = tokio::process::Command::new(tool);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| {
            pt(PMsg::CliTimedOut {
                tool: &tool.to_string(),
            })
            .into_owned()
        })?
        .map_err(|e| format!("{tool}: {e}"))?;
    Ok((
        output.status.success(),
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
    ))
}

fn start_args(bundle: &str) -> [&str; 5] {
    ["start", "-a", "EntryAbility", "-b", bundle]
}

// aa can exit 0 on failure. In particular 10104001 is returned for *both* a
// missing bundle and an incorrect ability name inside an installed bundle.
fn classify(bundle: &'static str, ok: bool, reply: &str) -> Launch {
    if ok
        && reply
            .lines()
            .any(|line| line.trim().trim_end_matches('.') == "start ability successfully")
    {
        return Launch::Opened(bundle);
    }
    let detail = reply
        .lines()
        .find(|line| line.contains("Error Code:"))
        .unwrap_or(reply.trim())
        .chars()
        .take(256)
        .collect::<String>();
    let detail = if detail.is_empty() {
        "no launch confirmation"
    } else {
        &detail
    };
    Launch::Failed(format!("{bundle}: aa: {detail}"))
}

fn lookup_failed(reply: &str) -> bool {
    reply.contains("10104001") || reply.contains("10103001") || reply.contains("not installed")
}

// Don't interpret an exit code, a permission error or an ambiguous bm response
// as proof that the user needs to install the desktop app.
fn confirmed_missing(reply: &str) -> bool {
    let text = reply.trim().to_ascii_lowercase();
    text.starts_with("error: bundle not found")
        || text.starts_with("error: bundle is not installed")
}

// `bm dump -n` heads the information of an installed bundle with its name.
fn confirmed_installed(bundle: &str, reply: &str) -> bool {
    reply
        .lines()
        .any(|line| line.trim().strip_suffix(':') == Some(bundle))
}

#[cfg(target_env = "ohos")]
pub(crate) async fn launch() -> Launch {
    launch_with(run).await
}

async fn launch_with(run: impl AsyncFn(&str, &[&str]) -> Result<(bool, String), String>) -> Launch {
    let mut failure = None;
    for bundle in BUNDLES {
        let (ok, reply) = match run("/bin/aa", &start_args(bundle)).await {
            Ok(output) => output,
            Err(error) => return Launch::Unconfirmed(error),
        };
        let result = classify(bundle, ok, &reply);
        // HarmonyOS 7 can suppress both success AND error text when aa is
        // piped, so silence is settled by looking at the bundle itself.
        let silent = ok && reply.trim().is_empty();
        if !silent && (matches!(result, Launch::Opened(_)) || !lookup_failed(&reply)) {
            return result;
        }
        // Query only the candidate, without listing other installed apps.
        let info = match run("/bin/bm", &["dump", "-n", bundle]).await {
            Ok((_, info)) => info,
            Err(_) => String::new(),
        };
        if confirmed_missing(&info) {
            continue;
        }
        if silent && comes_up(bundle, &run).await {
            return Launch::Opened(bundle);
        }
        // This one is here and was asked to start. Going on to the legacy
        // bundle could open a second app beside it.
        if confirmed_installed(bundle, &info) {
            return result;
        }
        failure.get_or_insert(result);
    }
    match failure {
        Some(Launch::Failed(error)) => Launch::Unconfirmed(error),
        Some(other) => other,
        None => Launch::Missing,
    }
}

/// Whether the bundle has a process within [`START_WINDOW`]. This is not a
/// guarantee that its window has focus.
async fn comes_up(
    bundle: &str,
    run: &impl AsyncFn(&str, &[&str]) -> Result<(bool, String), String>,
) -> bool {
    let deadline = tokio::time::Instant::now() + START_WINDOW;
    loop {
        match run("/bin/pidof", &[bundle]).await {
            Ok((true, pids))
                if pids
                    .split_whitespace()
                    .any(|v| v.parse::<u32>().is_ok_and(|n| n > 0)) =>
            {
                return true;
            }
            Err(_) => return false,
            _ => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn silent_dispatch_requires_a_live_process_for_the_same_bundle() {
        let outcome = launch_with(async |tool, args| {
            if tool == "/bin/aa" {
                return Ok((true, String::new()));
            }
            assert_eq!(args.last(), Some(&BUNDLES[0]));
            if tool == "/bin/bm" {
                return Ok((true, String::new()));
            }
            assert_eq!(tool, "/bin/pidof");
            Ok((true, "13894\n".into()))
        })
        .await;
        assert_eq!(outcome, Launch::Opened(BUNDLES[0]));
        let outcome = launch_with(async |tool, _| match tool {
            "/bin/aa" => Ok((true, String::new())),
            _ => Err("denied".into()),
        })
        .await;
        assert!(matches!(outcome, Launch::Unconfirmed(_)));
    }

    /// Runs `launch_with` on a device where `aa` never answers and the new
    /// bundle has a process only after `starts_after_ms`; `bm` answers `info`
    /// for it and `legacy` for the old one. Returns the bundles started too.
    async fn silent_device(
        starts_after_ms: u64,
        info: &str,
        legacy: &str,
    ) -> (Launch, Vec<String>) {
        let started = std::cell::RefCell::new(vec![]);
        let begun = tokio::time::Instant::now();
        let outcome = launch_with(async |tool, args| {
            let bundle = *args.last().unwrap();
            Ok(match tool {
                "/bin/aa" => {
                    started.borrow_mut().push(bundle.to_string());
                    (true, String::new())
                }
                "/bin/bm" if bundle == BUNDLES[0] => (true, info.to_string()),
                "/bin/bm" => (true, legacy.to_string()),
                _ => {
                    let up = bundle == BUNDLES[0]
                        && begun.elapsed().as_millis() as u64 >= starts_after_ms;
                    (up, if up { "42".into() } else { String::new() })
                }
            })
        })
        .await;
        (outcome, started.into_inner())
    }

    const NEW_INSTALLED: &str = "com.atomgit.atomcode.desktop:\n{}";
    const LEGACY_INSTALLED: &str = "com.atomgit.atomcode:\n{}";
    const DUMP_FAILED: &str = "error: failed to get information and the parameters may be wrong.";

    #[tokio::test(start_paused = true)]
    async fn a_slow_silent_start_is_waited_for_and_opens_one_app() {
        for info in [NEW_INSTALLED, DUMP_FAILED] {
            let (outcome, started) = silent_device(2_500, info, LEGACY_INSTALLED).await;
            assert_eq!(outcome, Launch::Opened(BUNDLES[0]));
            assert_eq!(started, [BUNDLES[0]]);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_installed_app_that_never_comes_up_does_not_open_the_legacy_one() {
        let begun = tokio::time::Instant::now();
        let (outcome, started) = silent_device(u64::MAX, NEW_INSTALLED, LEGACY_INSTALLED).await;
        assert!(matches!(outcome, Launch::Failed(_)));
        assert_eq!(started, [BUNDLES[0]]);
        assert!(begun.elapsed() < std::time::Duration::from_secs(4));

        // The same when aa names the reason: the bundle is there.
        let outcome = launch_with(async |tool, args| {
            assert_eq!(args.last(), Some(&BUNDLES[0]));
            Ok(match tool {
                "/bin/aa" => (true, "Error Code:10104001".into()),
                _ => (true, NEW_INSTALLED.into()),
            })
        })
        .await;
        assert!(matches!(outcome, Launch::Failed(_)));
    }

    #[tokio::test(start_paused = true)]
    async fn a_bundle_known_to_be_missing_is_not_waited_for() {
        let begun = tokio::time::Instant::now();
        let missing = "error: bundle not found";
        let (outcome, started) = silent_device(u64::MAX, missing, missing).await;
        assert_eq!(outcome, Launch::Missing);
        assert_eq!(started, BUNDLES);
        assert!(begun.elapsed() < std::time::Duration::from_millis(200));
    }

    /// What stock `bm` says about a bundle that is not installed proves
    /// nothing, so the person gets the reason and where to download it.
    #[tokio::test(start_paused = true)]
    async fn an_unconfirmed_failure_still_says_where_to_download() {
        for reply in ["", "Error Code:10104001"] {
            let outcome = launch_with(async |tool, _| {
                Ok(match tool {
                    "/bin/aa" => (true, reply.into()),
                    "/bin/bm" => (true, DUMP_FAILED.into()),
                    _ => (false, String::new()),
                })
            })
            .await;
            assert!(matches!(outcome, Launch::Unconfirmed(_)), "{outcome:?}");
            assert!(outcome.message().contains(crate::desktop::download_url()));
        }
        let url = crate::desktop::download_url();
        assert!(Launch::Missing.message().contains(url));
        // A locked screen is no reason to download anything.
        let locked = Launch::Failed("the device screen is locked".into()).message();
        assert!(locked.contains("locked") && !locked.contains(url));
    }

    #[tokio::test]
    async fn tries_legacy_bundle_on_lookup_failure_only() {
        let outcome = launch_with(async |tool, args| {
            if tool == "/bin/bm" {
                return Ok((true, "error: failed to get information".into()));
            }
            if args.last() == Some(&BUNDLES[0]) {
                return Ok((true, "Error Code:10104001".into()));
            }
            Ok((true, "start ability successfully.".into()))
        })
        .await;
        assert_eq!(outcome, Launch::Opened(BUNDLES[1]));

        let outcome = launch_with(async |tool, args| {
            assert_eq!(tool, "/bin/aa");
            assert_eq!(args, start_args(BUNDLES[0]));
            Ok((true, "Error Code:10106102".into()))
        })
        .await;
        assert!(matches!(outcome, Launch::Failed(_)));
    }

    #[tokio::test]
    async fn requires_two_confirmed_misses_before_suggesting_a_download() {
        let outcome = launch_with(async |tool, _| {
            let text = if tool == "/bin/bm" {
                "error: bundle not found"
            } else {
                "Error Code:10104001"
            };
            Ok((true, text.into()))
        })
        .await;
        assert_eq!(outcome, Launch::Missing);
        let outcome = launch_with(async |_, _| Err("permission denied".into())).await;
        assert!(matches!(outcome, Launch::Unconfirmed(_)));
    }

    #[test]
    fn explicit_ability_and_commercial_bundle_first() {
        assert_eq!(
            start_args(BUNDLES[0]),
            [
                "start",
                "-a",
                "EntryAbility",
                "-b",
                "com.atomgit.atomcode.desktop"
            ]
        );
        assert_eq!(BUNDLES[1], "com.atomgit.atomcode");
    }

    #[test]
    fn requires_a_success_reply_and_exit_status() {
        let ok = "start ability successfully.\r\n";
        assert_eq!(classify(BUNDLES[0], true, ok), Launch::Opened(BUNDLES[0]));
        assert!(matches!(classify(BUNDLES[0], false, ok), Launch::Failed(_)));
        assert!(matches!(classify(BUNDLES[0], true, ""), Launch::Failed(_)));
    }

    #[test]
    fn locked_or_denied_launch_is_not_an_installation_problem() {
        for reason in [
            "Error Code:10106102  Error Message:The device screen is locked",
            "permission denied",
        ] {
            assert!(!lookup_failed(reason));
            assert!(
                matches!(classify(BUNDLES[0], true, reason), Launch::Failed(message) if message.contains(reason))
            );
        }
    }

    #[test]
    fn missing_ability_is_not_proof_of_a_missing_bundle() {
        for code in ["10104001", "10103001"] {
            let reply = format!("error: failed to start ability.\nError Code:{code}");
            assert!(lookup_failed(&reply));
            assert!(matches!(
                classify(BUNDLES[0], true, &reply),
                Launch::Failed(_)
            ));
        }
        assert!(confirmed_installed(BUNDLES[0], NEW_INSTALLED));
        assert!(!confirmed_installed(BUNDLES[1], NEW_INSTALLED));
        assert!(!confirmed_installed(BUNDLES[0], DUMP_FAILED));
        assert!(!confirmed_missing("com.atomgit.atomcode.desktop:\n{}"));
        assert!(!confirmed_missing(
            "error: failed to get information and the parameters may be wrong."
        ));
        assert!(!confirmed_missing("error: permission denied"));
        assert!(confirmed_missing("error: bundle not found"));
    }
}
