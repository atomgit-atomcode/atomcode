//! Bounded questions to the tmux server this pane belongs to: which of its
//! clients a clipboard write can be forwarded to, and whether the person at it
//! is on this machine or came in over SSH.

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

/// One client attached to this pane's session, as `list-clients` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Client {
    /// Seconds: two clients used within the same second tie.
    activity: u64,
    pid: u32,
    name: String,
}

const CLIENT_FORMAT: &str =
    "#{client_activity} #{client_control_mode} #{client_pid} #{client_name}";

/// The terminals attached to this pane's session. Control-mode clients
/// (`tmux -C`) are not terminals a person reads or copies from, so they are
/// left out rather than allowed to stand in for one.
fn session_clients(
    env: &impl Fn(&str) -> Option<String>,
    query: &mut impl FnMut(&[&str]) -> Option<String>,
) -> Option<Vec<Client>> {
    let pane = env("TMUX_PANE").filter(|pane| !pane.is_empty())?;
    let session = query(&["display-message", "-p", "-t", &pane, "#{session_id}"])?;
    let listed = query(&["list-clients", "-t", session.trim(), "-F", CLIENT_FORMAT])?;
    Some(
        listed
            .lines()
            .filter_map(|line| {
                let mut fields = line.splitn(4, ' ');
                let activity = fields.next()?.parse().ok()?;
                let control = fields.next()? == "1";
                let pid = fields.next()?.parse().ok()?;
                let name = fields.next()?.trim().to_string();
                (!control && !name.is_empty()).then_some(Client {
                    activity,
                    pid,
                    name,
                })
            })
            .collect(),
    )
}

/// Every client tmux can hand a clipboard write to, for `load-buffer -w -t`.
///
/// tmux's default `set-clipboard external` drops an application's OSC 52, so
/// a copy written as one never leaves tmux. A buffer loaded with `-w` is
/// tmux's own copy, which it forwards to the client's terminal itself, when
/// forwarding is not `off` and that terminal declares `Ms`.
///
/// All of them, not a guess at one: activity is kept in whole seconds, so the
/// person copying cannot be told apart from another client used in the same
/// second. tmux itself, under `set-clipboard on`, sends an application's copy
/// to every client — this is that, without asking anyone to change it.
pub(crate) fn clipboard_clients() -> Vec<String> {
    clipboard_clients_for(|key| std::env::var(key).ok(), |args| query(args, 64 * 1024))
}

fn clipboard_clients_for(
    env: impl Fn(&str) -> Option<String>,
    mut query: impl FnMut(&[&str]) -> Option<String>,
) -> Vec<String> {
    if env("TMUX_PANE").is_none_or(|pane| pane.is_empty()) {
        return Vec::new();
    }
    if query(&["show-options", "-gv", "set-clipboard"]).is_none_or(|v| v.trim() == "off") {
        return Vec::new();
    }
    let Some(clients) = session_clients(&env, &mut query) else {
        return Vec::new();
    };
    clients
        .into_iter()
        .filter(|client| {
            query(&["show-messages", "-T", "-t", &client.name]).is_some_and(|terminal| {
                terminal.lines().any(|line| {
                    line.split_once("Ms: (string) ")
                        .is_some_and(|(_, sequence)| !sequence.trim().is_empty())
                })
            })
        })
        .map(|client| client.name)
        .collect()
}

/// Whether the person at this tmux session is there over SSH; `None` when
/// tmux cannot say.
///
/// A pane's own `SSH_*` are the session's when the pane was made, so a tmux
/// begun over SSH and reattached at the desktop keeps saying "remote". The
/// session's `SSH_CONNECTION` is no better with two clients: it is whichever
/// attached last, not whichever is in use. So the client in use decides — the
/// most recently active one, by the environment its own `tmux attach` was run
/// in. On a tie, any SSH client among them makes it remote: reading this
/// machine's clipboard for someone elsewhere hands them the wrong one, while
/// the other way round only costs a terminal paste. Without a readable client
/// environment (no `/proc`), the session's `SSH_CONNECTION` is the answer.
pub(crate) fn attached_over_ssh() -> Option<bool> {
    attached_over_ssh_for(
        |key| std::env::var(key).ok(),
        |args| query(args, 64 * 1024),
        client_environ,
    )
}

fn attached_over_ssh_for(
    env: impl Fn(&str) -> Option<String>,
    mut query: impl FnMut(&[&str]) -> Option<String>,
    environ: impl Fn(u32) -> Option<Vec<u8>>,
) -> Option<bool> {
    let in_use = session_clients(&env, &mut query).and_then(|clients| {
        let latest = clients.iter().map(|client| client.activity).max()?;
        let answers: Vec<Option<bool>> = clients
            .iter()
            .filter(|client| client.activity == latest)
            .map(|client| environ(client.pid).map(|environ| environ_over_ssh(&environ)))
            .collect();
        if answers.contains(&Some(true)) {
            Some(true)
        } else if answers.iter().all(|answer| *answer == Some(false)) {
            Some(false)
        } else {
            None
        }
    });
    in_use.or_else(|| {
        query(&["show-environment", "SSH_CONNECTION"])
            .as_deref()
            .and_then(session_ssh_connection)
    })
}

fn environ_over_ssh(environ: &[u8]) -> bool {
    environ.split(|byte| *byte == 0).any(|entry| {
        [&b"SSH_CONNECTION="[..], b"SSH_TTY=", b"SSH_CLIENT="]
            .iter()
            .any(|key| entry.starts_with(key))
    })
}

#[cfg(target_os = "linux")]
fn client_environ(pid: u32) -> Option<Vec<u8>> {
    std::fs::read(format!("/proc/{pid}/environ")).ok()
}

#[cfg(not(target_os = "linux"))]
fn client_environ(_pid: u32) -> Option<Vec<u8>> {
    None
}

/// Read `tmux show-environment SSH_CONNECTION`: `SSH_CONNECTION=…` for an SSH
/// client, `-SSH_CONNECTION` for one that is not; anything else is unknown.
fn session_ssh_connection(output: &str) -> Option<bool> {
    let line = output.trim();
    if line.starts_with("SSH_CONNECTION=") {
        Some(true)
    } else if line == "-SSH_CONNECTION" {
        Some(false)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn in_pane(key: &str) -> Option<String> {
        (key == "TMUX_PANE").then(|| "%14".into())
    }

    const MS: &str = " 182: Ms: (string) \\033]52;%p1%s;%p2%s\\a\n 183: Nobr: [missing]\n";
    const NO_MS: &str = " 182: Ms: [missing]\n";

    /// A tmux whose session has the clients `listed`; `/dev/pts/9` has no `Ms`.
    fn tmux(
        set_clipboard: &'static str,
        listed: &'static str,
        session_env: Option<&'static str>,
    ) -> impl FnMut(&[&str]) -> Option<String> {
        move |args| match args {
            ["show-options", "-gv", "set-clipboard"] => Some(set_clipboard.into()),
            ["display-message", "-p", "-t", "%14", "#{session_id}"] => Some("$3\n".into()),
            ["list-clients", "-t", "$3", "-F", format] => {
                assert_eq!(*format, CLIENT_FORMAT);
                Some(listed.into())
            }
            ["show-messages", "-T", "-t", "/dev/pts/9"] => Some(NO_MS.into()),
            ["show-messages", "-T", "-t", _] => Some(MS.into()),
            ["show-environment", "SSH_CONNECTION"] => session_env.map(String::from),
            other => panic!("unexpected tmux query {other:?}"),
        }
    }

    const LOCAL_THEN_SSH: &str = "1700000900 0 101 /dev/pts/4\n1700000900 0 202 /dev/pts/1\n";

    fn environ(pid: u32) -> Option<Vec<u8>> {
        match pid {
            101 => Some(b"HOME=/home/u\0DISPLAY=:0\0".to_vec()),
            202 => Some(b"HOME=/home/u\0SSH_CONNECTION=a 1 b 22\0".to_vec()),
            303 => Some(b"HOME=/home/u\0".to_vec()),
            _ => None,
        }
    }

    #[test]
    fn a_copy_reaches_every_terminal_that_can_take_one() {
        // Same second: no guess between them.
        assert_eq!(
            clipboard_clients_for(in_pane, tmux("external\n", LOCAL_THEN_SSH, None)),
            ["/dev/pts/4", "/dev/pts/1"]
        );
        // A later control-mode client, or one without Ms, stands in for nobody.
        let listed = "1700000000 0 101 /dev/pts/4\n\
                      1700000500 0 303 /dev/pts/9\n\
                      1700000900 1 404 client-404\n";
        assert_eq!(
            clipboard_clients_for(in_pane, tmux("on\n", listed, None)),
            ["/dev/pts/4"]
        );
    }

    #[test]
    fn no_client_when_tmux_cannot_forward() {
        assert!(clipboard_clients_for(in_pane, tmux("off\n", LOCAL_THEN_SSH, None)).is_empty());
        assert!(clipboard_clients_for(in_pane, tmux("external\n", "", None)).is_empty());
        assert!(clipboard_clients_for(in_pane, |_: &[&str]| None).is_empty());
        assert!(clipboard_clients_for(|_| None, |_: &[&str]| panic!("not in tmux")).is_empty());
    }

    #[test]
    fn the_client_in_use_decides_not_the_last_to_attach() {
        // The session says local (a local client attached last), but the SSH
        // client is the one in use.
        let ssh_in_use = "1700000000 0 101 /dev/pts/4\n1700000900 0 202 /dev/pts/1\n";
        assert_eq!(
            attached_over_ssh_for(
                in_pane,
                tmux("external\n", ssh_in_use, Some("-SSH_CONNECTION\n")),
                environ
            ),
            Some(true)
        );
        // Reattached at the desktop after an SSH start: local.
        let local_in_use = "1700000000 0 202 /dev/pts/1\n1700000900 0 101 /dev/pts/4\n";
        assert_eq!(
            attached_over_ssh_for(in_pane, tmux("external\n", local_in_use, None), environ),
            Some(false)
        );
        // A tie with an SSH client among them is remote.
        assert_eq!(
            attached_over_ssh_for(in_pane, tmux("external\n", LOCAL_THEN_SSH, None), environ),
            Some(true)
        );
        // A control-mode client is not the person.
        let control_last = "1700000000 0 101 /dev/pts/4\n1700000900 1 202 client-202\n";
        assert_eq!(
            attached_over_ssh_for(in_pane, tmux("external\n", control_last, None), environ),
            Some(false)
        );
    }

    #[test]
    fn without_a_client_environment_the_session_answers() {
        let unreadable = "1700000900 0 999 /dev/pts/4\n";
        for (session, expected) in [
            (Some("-SSH_CONNECTION\n"), Some(false)),
            (Some("SSH_CONNECTION=a 1 b 22\n"), Some(true)),
            (Some("unknown variable: SSH_CONNECTION\n"), None),
            (None, None),
        ] {
            assert_eq!(
                attached_over_ssh_for(in_pane, tmux("external\n", unreadable, session), environ),
                expected,
                "{session:?}"
            );
        }
    }
}
