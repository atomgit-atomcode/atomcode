//! Whether the clipboard this process would read is the person's own although
//! they are here over SSH: the X11 display their connection forwards (`ssh -Y`,
//! MobaXterm).
//!
//! Over SSH this machine's clipboard is the wrong one and is never read. A
//! forwarded display is not this machine's: `DISPLAY` then leads back to the X
//! server the person sits at, so what it holds is what they copied.

/// The longest a paste waits. Longer than for a local clipboard: a screenshot
/// of a few megabytes crosses the network first.
const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// One paste looks for a picture and then for text; a display that did not
/// answer the first is not waited for again by the second.
static STALLED: crate::surface::StallGate = crate::surface::StallGate::new();

/// What `read` finds on the clipboard, when that is the person's own.
///
/// On a thread of its own: a display whose connection has died accepts the
/// call and never answers, and the paste would wait for it for good.
pub(crate) fn read<T: Send + 'static>(read: fn() -> Option<T>) -> Option<T> {
    // A browser terminal started from an SSH login inherits that login's
    // display; the person in the browser is somewhere else.
    if crate::browser_terminal::detected()
        || !persons_own(
            |key| std::env::var(key).ok(),
            |args| crate::tmux::query(args, 4096),
        )
    {
        return None;
    }
    if STALLED.holding(std::time::Instant::now()) {
        return None;
    }
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("x11-clipboard".into())
        .spawn(move || {
            let _ = done.send(read());
        })
        .ok()?;
    answer.recv_timeout(LIMIT).unwrap_or_else(|_| {
        STALLED.trip(std::time::Instant::now());
        None
    })
}

/// Whether the display this process has is one an SSH connection forwards,
/// so that reading it crosses the network first.
///
/// The clipboard child asks the same question, because a read of a forwarded
/// display needs a longer bound than a read of the local one: the picture
/// travels before it is read.
pub(crate) fn forwarded_display() -> bool {
    std::env::var("DISPLAY")
        .ok()
        .is_some_and(|display| is_forwarded(&display))
}

fn persons_own(
    env: impl Fn(&str) -> Option<String>,
    tmux: impl FnOnce(&[&str]) -> Option<String>,
) -> bool {
    let Some(display) = env("DISPLAY").filter(|display| is_forwarded(display)) else {
        return false;
    };
    // A pane keeps the display of the connection it was made on, and that number
    // may since have gone to another. The session has the display of whoever
    // attached last, or `-DISPLAY` when they have none.
    if env("TMUX").is_some() {
        if let Some(answer) = tmux(&["show-environment", "DISPLAY"]) {
            return answer.trim().strip_prefix("DISPLAY=") == Some(display.as_str());
        }
    }
    true
}

/// Whether `display` is one sshd made: a host and a number from 10 up
/// (`localhost:10.0`). `:0` is the desktop of this machine, and so is the
/// socket path XQuartz uses.
fn is_forwarded(display: &str) -> bool {
    let Some((host, screen)) = display.rsplit_once(':') else {
        return false;
    };
    let number = screen
        .split('.')
        .next()
        .and_then(|number| number.parse::<u32>().ok());
    !host.is_empty()
        && host != "unix"
        && !host.contains('/')
        && number.is_some_and(|number| number >= 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_display_sshd_made_is_the_persons_own() {
        for forwarded in ["localhost:10.0", "localhost:11", "build-box:10.0"] {
            assert!(is_forwarded(forwarded), "{forwarded}");
        }
        for here in [
            "",
            ":0",
            ":10",
            ":1.0",
            "unix:10",
            "localhost:0.0",
            "localhost",
            "localhost:",
            "/private/tmp/com.apple.launchd.x/org.xquartz:0",
        ] {
            assert!(!is_forwarded(here), "{here}");
        }
    }

    /// A tmux session outlives the connection it was begun on, and the pane
    /// goes on naming that connection's display.
    #[test]
    fn in_tmux_the_display_counts_only_while_its_person_is_attached() {
        let pane = |key: &str| match key {
            "TMUX" => Some("/tmp/tmux-1000/default,1,0".to_string()),
            "DISPLAY" => Some("localhost:10.0".to_string()),
            _ => None,
        };
        let asked = |answer: Option<&str>| {
            let answer = answer.map(str::to_owned);
            persons_own(pane, move |args| {
                assert_eq!(args, ["show-environment", "DISPLAY"]);
                answer
            })
        };
        assert!(asked(Some("DISPLAY=localhost:10.0\n")));
        // Someone else's connection now, one without forwarding, the desktop.
        assert!(!asked(Some("DISPLAY=localhost:12.0\n")));
        assert!(!asked(Some("-DISPLAY\n")));
        assert!(!asked(Some("DISPLAY=:0\n")));
        // tmux cannot say: the pane's own decides.
        assert!(asked(None));
        // Outside tmux, tmux is never asked.
        let shell = |key: &str| (key == "DISPLAY").then(|| "localhost:10.0".to_string());
        assert!(persons_own(shell, |_| panic!("asked tmux outside tmux")));
        assert!(!persons_own(|_| None, |_| None));
    }
}
