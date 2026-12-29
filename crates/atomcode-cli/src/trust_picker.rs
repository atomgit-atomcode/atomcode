//! The first workspace decision precedes agent and project initialization.
use std::io::IsTerminal;
use std::path::Path;

use anyhow::Result;
use atomcode_capabilities::project_trust::directory::{self, Decision};
use atomcode_capabilities::ProductDirs;
use atomcode_tui::frame::{Frame, Line, Rect};
use atomcode_tui::i18n::{t, Msg};
use atomcode_tui::surface::{from_crossterm, Input, Key, Mods, Surface, Terminal};
use atomcode_tui::theme::{self, Role};
use atomcode_tui::{widget, width};

pub enum Opened {
    /// The person left without opening the project.
    Quit,
    /// Go on, with a line for the opening screen when the choice could not be
    /// read or kept. The project is restricted until that is repaired, so a
    /// damaged record costs questions rather than the terminal itself.
    Go(Option<String>),
}

fn unsaved(error: std::io::Error) -> Opened {
    let error = error.to_string();
    Opened::Go(Some(t(Msg::TrustError { error: &error }).into_owned()))
}

pub fn open(cwd: &Path, dirs: &ProductDirs, theme_name: Option<&str>) -> Result<Opened> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(Opened::Go(None));
    }
    let project = match directory::lookup(dirs, cwd) {
        Ok(Some(project)) if project.decision.is_none() => project,
        Ok(_) => return Ok(Opened::Go(None)),
        Err(error) => return Ok(unsaved(error)),
    };
    let theme = theme::forced(theme_name).map_err(anyhow::Error::msg)?;
    let choice = {
        let term = Terminal::enter(theme, false, Default::default())?;
        choose(&term, &project.root)?
    };
    let Some(choice) = choice else {
        return Ok(Opened::Quit);
    };
    Ok(match directory::set(dirs, cwd, &project.root, choice) {
        Ok(()) => Opened::Go(None),
        Err(error) => unsaved(error),
    })
}

fn choose(term: &dyn Surface, root: &Path) -> Result<Option<Decision>> {
    let path = directory::shown(root);
    let caps = term.caps();
    let options = [
        Msg::TrustAllow,
        Msg::TrustRestrict,
        Msg::TrustDetails,
        Msg::TrustQuit,
    ]
    .map(|msg| widget::Choice::new(t(msg)));
    let mut selected = 0;
    let mut details = false;
    let mut offset = 0usize;
    loop {
        let (w, h) = term.size();
        let cols = usize::from(w.saturating_sub(4).max(1));
        let height = usize::from(h.saturating_sub(2));
        let muted = theme::fg(Role::Muted);
        let mut rows = vec![Line::styled(
            t(if details {
                Msg::TrustDetails
            } else {
                Msg::TrustTitle
            }),
            theme::fg(Role::Accent).bold(),
        )];
        rows.extend(width::wrap(&path, cols).into_iter().map(Line::raw));
        rows.push(Line::raw(""));
        let mut end = 0;
        if details {
            let mut body = Vec::new();
            for msg in [
                Msg::TrustStandard,
                Msg::TrustLimited,
                Msg::TrustSeparate,
                Msg::TrustRemember,
            ] {
                body.extend(width::wrap(&t(msg), cols).into_iter().map(Line::raw));
                body.push(Line::raw(""));
            }
            let room = height.saturating_sub(rows.len() + 1);
            end = body.len().saturating_sub(room);
            offset = offset.min(end);
            rows.extend(body.into_iter().skip(offset).take(room));
            rows.push(Line::styled(t(Msg::TrustBack), muted));
        } else {
            for msg in [Msg::TrustWarning, Msg::TrustRemember] {
                rows.extend(
                    width::wrap(&t(msg), cols)
                        .into_iter()
                        .map(|s| Line::styled(s, muted)),
                );
            }
            rows.push(Line::raw(""));
            rows.extend(widget::list_lines(&options, selected, 4, caps));
            rows.push(Line::raw(""));
            rows.push(Line::styled(t(Msg::TrustKeys), muted));
        }
        // Never acknowledge a clipped directory name or invisible selection.
        let fits = rows.len() <= height && cols >= 32;
        if !fits {
            rows = width::wrap(&t(Msg::TrustSmall), cols)
                .into_iter()
                .map(Line::raw)
                .collect();
        }
        let mut frame = Frame::new(w, h);
        frame.place(
            "trust",
            Rect::new(2, 1, w.saturating_sub(4), h.saturating_sub(1)),
            rows,
        );
        term.present(&frame);
        let Some(Input::Key(press)) = from_crossterm(crossterm::event::read()?) else {
            continue;
        };
        if press.mods.ctrl && press.key == Key::Char('c') {
            return Ok(None);
        }
        if press.mods != Mods::NONE {
            continue;
        }
        match press.key {
            Key::Esc if !details || !fits => return Ok(None),
            _ if !fits => continue,
            Key::Esc | Key::Enter if details => {
                details = false;
                offset = 0;
            }
            Key::Up if details => offset = offset.saturating_sub(1),
            Key::Down if details => offset = (offset + 1).min(end),
            _ if details => continue,
            Key::Up => selected = (selected + 3) % 4,
            Key::Down => selected = (selected + 1) % 4,
            Key::Enter => match selected {
                0 => return Ok(Some(Decision::Trusted)),
                1 => return Ok(Some(Decision::Restricted)),
                2 => details = true,
                _ => return Ok(None),
            },
            _ => {}
        }
    }
}
