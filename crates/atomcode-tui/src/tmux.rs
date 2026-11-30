//! Bounded questions to the tmux server this pane belongs to, and the client a
//! clipboard write can be forwarded to through it.

/// Ask tmux, and wait at most a moment: the server is the one running this
/// pane, so a slow answer is a wedged server, not a slow one. `None` on any
/// failure, or when the answer is longer than `limit` bytes.
pub(crate) fn query(args: &[&str], limit: u64) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let mut output = tempfile::tempfile().ok()?;
    let mut child = Command::new("tmux")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(output.try_clone().ok()?))
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + Duration::from_millis(150);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return None,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    if output.metadata().ok()?.len() > limit {
        return None;
    }
    output.seek(SeekFrom::Start(0)).ok()?;
    let mut answer = String::new();
    output.take(limit).read_to_string(&mut answer).ok()?;
    Some(answer)
}

/// The client tmux would hand a clipboard write to, for `load-buffer -w -t`.
///
/// tmux's default `set-clipboard external` drops an application's OSC 52, so
/// a copy written as one never leaves tmux. A buffer loaded with `-w` is
/// tmux's own copy, which it forwards to the attached terminal itself. Only
/// when that can happen: forwarding is not `off`, a client is attached to this
/// pane's session (the most recently active one, as tmux's own choice would
/// be, but never one of another session), and its terminal declares `Ms`.
pub(crate) fn clipboard_client() -> Option<String> {
    clipboard_client_for(|key| std::env::var(key).ok(), |args| query(args, 64 * 1024))
}

fn clipboard_client_for(
    env: impl Fn(&str) -> Option<String>,
    mut query: impl FnMut(&[&str]) -> Option<String>,
) -> Option<String> {
    let pane = env("TMUX_PANE").filter(|pane| !pane.is_empty())?;
    if query(&["show-options", "-gv", "set-clipboard"])?.trim() == "off" {
        return None;
    }
    let session = query(&["display-message", "-p", "-t", &pane, "#{session_id}"])?;
    let clients = query(&[
        "list-clients",
        "-t",
        session.trim(),
        "-F",
        "#{client_activity} #{client_name}",
    ])?;
    let client = clients
        .lines()
        .filter_map(|line| {
            let (activity, name) = line.split_once(' ')?;
            Some((activity.parse::<u64>().ok()?, name.trim()))
        })
        .filter(|(_, name)| !name.is_empty())
        .max_by_key(|(activity, _)| *activity)
        .map(|(_, name)| name.to_string())?;
    let terminal = query(&["show-messages", "-T", "-t", &client])?;
    terminal
        .lines()
        .any(|line| {
            line.split_once("Ms: (string) ")
                .is_some_and(|(_, sequence)| !sequence.trim().is_empty())
        })
        .then_some(client)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_pane(key: &str) -> Option<String> {
        (key == "TMUX_PANE").then(|| "%14".into())
    }

    /// What a tmux with one stale and one live client answers.
    fn tmux(
        set_clipboard: &'static str,
        ms: &'static str,
    ) -> impl FnMut(&[&str]) -> Option<String> {
        move |args| {
            Some(
                match args {
                    ["show-options", "-gv", "set-clipboard"] => set_clipboard,
                    ["display-message", "-p", "-t", "%14", "#{session_id}"] => "$3\n",
                    ["list-clients", "-t", "$3", ..] => {
                        "1700000000 /dev/pts/1\n1700000900 /dev/pts/4\n"
                    }
                    ["show-messages", "-T", "-t", "/dev/pts/4"] => ms,
                    other => panic!("unexpected tmux query {other:?}"),
                }
                .to_string(),
            )
        }
    }

    const MS: &str = " 182: Ms: (string) \\033]52;%p1%s;%p2%s\\a\n 183: Nobr: [missing]\n";

    #[test]
    fn the_most_recently_active_client_with_ms_receives_the_copy() {
        for setting in ["external\n", "on\n"] {
            assert_eq!(
                clipboard_client_for(in_pane, tmux(setting, MS)).as_deref(),
                Some("/dev/pts/4"),
                "{setting}"
            );
        }
    }

    #[test]
    fn no_client_when_tmux_cannot_forward() {
        assert_eq!(clipboard_client_for(in_pane, tmux("off\n", MS)), None);
        assert_eq!(
            clipboard_client_for(in_pane, tmux("external\n", " 182: Ms: [missing]\n")),
            None
        );
        assert_eq!(
            clipboard_client_for(in_pane, |args: &[&str]| match args {
                ["list-clients", ..] => Some(String::new()),
                _ => tmux("external\n", MS)(args),
            }),
            None,
            "no attached client"
        );
        assert_eq!(clipboard_client_for(in_pane, |_: &[&str]| None), None);
    }

    #[test]
    fn outside_a_tmux_pane_tmux_is_never_asked() {
        assert_eq!(
            clipboard_client_for(|_| None, |_: &[&str]| panic!("not in tmux")),
            None
        );
    }
}
