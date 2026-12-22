//! Launch the installed HarmonyOS app through the exported ability. A HAP does
//! not put an executable in any of the Linux desktop installation directories.

const BUNDLES: [&str; 2] = ["com.atomgit.atomcode.desktop", "com.atomgit.atomcode"];

#[derive(Debug, PartialEq)]
pub(crate) enum Launch {
    Opened(&'static str),
    Missing,
    Failed(String),
}

#[cfg(target_env = "ohos")]
async fn run(tool: &str, args: &[&str]) -> Result<(bool, String), String> {
    use std::process::Stdio;
    use std::time::Duration;

    let mut cmd = tokio::process::Command::new(tool);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), cmd.output())
        .await
        .map_err(|_| format!("{tool} timed out"))?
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

#[cfg(target_env = "ohos")]
pub(crate) async fn launch() -> Launch {
    launch_with(run).await
}

async fn launch_with(run: impl AsyncFn(&str, &[&str]) -> Result<(bool, String), String>) -> Launch {
    let mut failure = None;
    for bundle in BUNDLES {
        let (ok, reply) = match run("/bin/aa", &start_args(bundle)).await {
            Ok(output) => output,
            Err(error) => return Launch::Failed(error),
        };
        let result = classify(bundle, ok, &reply);
        // HarmonyOS 7 can suppress both success AND error text when aa is
        // piped. Verify that the requested process is running before reporting
        // "Opening". This is not a guarantee that its window has focus.
        let silent = ok && reply.trim().is_empty();
        if silent {
            for attempt in 0..4 {
                if attempt > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                match run("/bin/pidof", &[bundle]).await {
                    Ok((true, pids))
                        if pids
                            .split_whitespace()
                            .any(|v| v.parse::<u32>().is_ok_and(|n| n > 0)) =>
                    {
                        return Launch::Opened(bundle);
                    }
                    Err(_) => break,
                    _ => {}
                }
            }
        } else if matches!(result, Launch::Opened(_)) || !lookup_failed(&reply) {
            return result;
        }
        // Query only the candidate, without listing other installed apps.
        match run("/bin/bm", &["dump", "-n", bundle]).await {
            Ok((_, info)) if confirmed_missing(&info) => {}
            _ => {
                failure.get_or_insert(result);
            }
        }
    }
    failure.unwrap_or(Launch::Missing)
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
            assert_eq!(tool, "/bin/pidof");
            assert_eq!(args, [BUNDLES[0]]);
            Ok((true, "13894\n".into()))
        })
        .await;
        assert_eq!(outcome, Launch::Opened(BUNDLES[0]));
        let outcome = launch_with(async |tool, _| match tool {
            "/bin/aa" => Ok((true, String::new())),
            _ => Err("denied".into()),
        })
        .await;
        assert!(matches!(outcome, Launch::Failed(_)));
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
        assert!(matches!(outcome, Launch::Failed(_)));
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
        assert!(!confirmed_missing("com.atomgit.atomcode.desktop:\n{}"));
        assert!(!confirmed_missing(
            "error: failed to get information and the parameters may be wrong."
        ));
        assert!(!confirmed_missing("error: permission denied"));
        assert!(confirmed_missing("error: bundle not found"));
    }
}
