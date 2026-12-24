//! Whether to leave the mouse to the terminal because of the tmux around us.
//!
//! tmux with `mouse off` still passes reports to a pane that asks for them, so
//! an app alone in its window takes the mouse like in any terminal. Beside
//! other panes it does not: the terminal then sends drags to the app, and text
//! in the neighbouring panes can no longer be selected by dragging over it.
//!
//! Asked with a bounded helper and no terminal-input reader; only an explicit
//! answer keeps the mouse from us. Panes come and go and the option can be
//! flipped at any time, so the answer is asked for again while we run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// The answer as of the last time tmux gave one.
fn answer() -> &'static AtomicBool {
    static LEFT: OnceLock<AtomicBool> = OnceLock::new();
    LEFT.get_or_init(|| AtomicBool::new(ask().unwrap_or(false)))
}

/// Whether tmux has its mouse off and shows other panes beside ours.
pub(crate) fn left_to_terminal() -> bool {
    answer().load(Ordering::SeqCst)
}

/// Ask tmux again. Blocks for as long as [`crate::tmux::query`] may; no answer
/// leaves the last one standing.
pub(crate) fn refresh() -> bool {
    let kept = answer();
    if let Some(left) = ask() {
        kept.store(left, Ordering::SeqCst);
    }
    kept.load(Ordering::SeqCst)
}

/// Whether there is a tmux to ask.
pub(crate) fn inside() -> bool {
    inside_for(&|key| std::env::var(key).ok())
}

fn inside_for(env: &impl Fn(&str) -> Option<String>) -> bool {
    ["TMUX_PANE", "TMUX"]
        .into_iter()
        .any(|key| env(key).is_some_and(|value| !value.is_empty()))
}

fn ask() -> Option<bool> {
    ask_for(
        |key| std::env::var(key).ok(),
        |args| crate::tmux::query(args, 32),
    )
}

/// The mouse option, and how many panes the window shows: a zoomed pane hides
/// the others, so there is nothing beside it to select from.
const FORMAT: &str = "#{mouse} #{?window_zoomed_flag,1,#{window_panes}}";

fn ask_for(
    env: impl Fn(&str) -> Option<String>,
    mut query: impl FnMut(&[&str]) -> Option<String>,
) -> Option<bool> {
    if !inside_for(&env) {
        return None;
    }
    let pane = env("TMUX_PANE").filter(|value| !value.is_empty());
    let mut args = vec!["display-message", "-p"];
    if let Some(pane) = pane.as_deref() {
        args.extend(["-t", pane]);
    }
    args.push(FORMAT);
    let answer = query(&args)?;
    let (mouse, panes) = answer.trim().split_once(' ')?;
    let panes: u32 = panes.parse().ok()?;
    match mouse {
        "0" | "off" => Some(panes > 1),
        "1" | "on" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinary_terminals_never_spawn_a_tmux_query() {
        assert_eq!(ask_for(|_| None, |_| panic!("not in tmux")), None);
        assert_eq!(
            ask_for(|_| Some(String::new()), |_| panic!("empty markers")),
            None
        );
    }

    #[test]
    fn the_mouse_is_left_only_beside_other_panes_with_tmux_mouse_off() {
        for (answer, left) in [
            (Some("0 2\n"), Some(true)),
            (Some("off 3\n"), Some(true)),
            (Some("0 1\n"), Some(false)),
            (Some("1 2\n"), Some(false)),
            (Some("on 1\n"), Some(false)),
            (Some(""), None),
            (Some("0"), None),
            (Some("0 many"), None),
            (Some("unknown 2"), None),
            (None, None),
        ] {
            let got = ask_for(
                |key| (key == "TMUX").then(|| "/socket,123,0".into()),
                |args| {
                    assert_eq!(args, &["display-message", "-p", FORMAT]);
                    answer.map(String::from)
                },
            );
            assert_eq!(got, left, "{answer:?}");
        }
    }

    #[test]
    fn queries_the_current_pane_instead_of_only_global_defaults() {
        let left = ask_for(
            |key| (key == "TMUX_PANE").then(|| "%17".into()),
            |args| {
                assert_eq!(args, &["display-message", "-p", "-t", "%17", FORMAT]);
                Some("0 2".into())
            },
        );
        assert_eq!(left, Some(true));
    }
}
