//! The first workspace decision precedes agent and project initialization.
//!
//! One question covers the folder and everything it brings that runs, or waives
//! an approval, only with the person's word: hooks, skill commands, allow rules
//! and MCP servers. In a trusted folder it is asked again only about what has
//! changed since.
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

use crate::trust_cmd::Review;

pub enum Opened {
    /// The person left without opening the project.
    Quit,
    /// Go on, with a line for the opening screen when the choice could not be
    /// read or kept. The project is untrusted until that is repaired, so a
    /// damaged record costs questions rather than the terminal itself.
    Go(Option<String>),
}

fn unsaved(error: impl std::fmt::Display) -> Opened {
    let error = error.to_string();
    Opened::Go(Some(t(Msg::TrustError { error: &error }).into_owned()))
}

pub fn open(
    cwd: &Path,
    dirs: &ProductDirs,
    extra_skill_dirs: &[String],
    theme_name: Option<&str>,
) -> Result<Opened> {
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Ok(Opened::Go(None));
    }
    let home = dirs::home_dir();
    decide(cwd, dirs, home.as_deref(), extra_skill_dirs, |question| {
        let theme = theme::forced(theme_name).map_err(anyhow::Error::msg)?;
        let term = Terminal::enter(theme, false, Default::default())?;
        ask(&term, question, || {
            Ok(from_crossterm(crossterm::event::read()?))
        })
    })
}

struct Question<'a> {
    root: &'a Path,
    /// Nobody has decided about the folder yet. Otherwise it is trusted, and
    /// only what it brings is new.
    folder: bool,
    /// What it brings that is not authorized.
    brings: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Yes,
    /// Open the folder without what it brings.
    Without,
    Quit,
}

fn decide(
    cwd: &Path,
    dirs: &ProductDirs,
    home: Option<&Path>,
    extra_skill_dirs: &[String],
    ask: impl FnOnce(&Question) -> Result<Answer>,
) -> Result<Opened> {
    let project = match directory::lookup(dirs, cwd) {
        // A folder the person does not trust brings nothing to authorize.
        Ok(Some(project)) if project.decision != Some(Decision::Restricted) => project,
        Ok(_) => return Ok(Opened::Go(None)),
        Err(error) => return Ok(unsaved(error)),
    };
    let folder = project.decision.is_none();
    // Servers of a project trusted before they were recorded start already.
    if let Err(error) = atomcode_capabilities::mcp::trust::adopt(cwd, dirs.user()) {
        tracing::debug!(%error, "could not record the project's MCP servers");
    }
    // A file that cannot be read authorizes nothing, and the session itself says
    // what is wrong with it.
    let review = Review::of(cwd, dirs, home, extra_skill_dirs).ok();
    let brings = review.as_ref().map(Review::waiting).unwrap_or_default();
    let declined = review.as_ref().is_some_and(|review| review.declined(dirs));
    if !folder && (brings.is_empty() || declined) {
        return Ok(Opened::Go(None));
    }
    match ask(&Question {
        root: &project.root,
        folder,
        brings,
    })? {
        Answer::Quit => return Ok(Opened::Quit),
        Answer::Without => {
            if let Some(review) = &review {
                review.decline(dirs);
            }
            return Ok(Opened::Go(None));
        }
        Answer::Yes => {}
    }
    if folder {
        if let Err(error) = directory::set(dirs, cwd, &project.root, Decision::Trusted) {
            return Ok(unsaved(error));
        }
    }
    Ok(match review.map(|review| review.grant(dirs)) {
        Some(Err(error)) => unsaved(error),
        _ => Opened::Go(None),
    })
}

fn ask(
    term: &dyn Surface,
    question: &Question,
    mut next: impl FnMut() -> Result<Option<Input>>,
) -> Result<Answer> {
    let path = directory::shown(question.root);
    let caps = term.caps();
    let (title, warning, answers) = if question.folder {
        (
            Msg::TrustTitle,
            Msg::TrustWarning,
            [
                (Msg::TrustAllow, Answer::Yes),
                (Msg::TrustQuit, Answer::Quit),
            ],
        )
    } else {
        (
            Msg::TrustNewTitle,
            Msg::TrustNewWarning,
            [
                (Msg::TrustNewAllow, Answer::Yes),
                (Msg::TrustNewSkip, Answer::Without),
            ],
        )
    };
    let options = answers.map(|(label, _)| widget::Choice::new(t(label)));
    let mut selected = 0;
    let mut offset = 0usize;
    loop {
        let (w, h) = term.size();
        let cols = usize::from(w.saturating_sub(4).max(1));
        let height = usize::from(h.saturating_sub(2));
        let muted = theme::fg(Role::Muted);
        let wrapped = |text: &str| width::wrap(text, cols).into_iter();
        let mut rows = vec![Line::styled(t(title), theme::fg(Role::Accent).bold())];
        rows.extend(wrapped(&path).map(Line::raw));
        rows.push(Line::raw(""));
        rows.extend(wrapped(&t(warning)).map(|line| Line::styled(line, muted)));
        if question.folder && !question.brings.is_empty() {
            rows.push(Line::raw(""));
            rows.extend(wrapped(&t(Msg::TrustBrings)).map(|line| Line::styled(line, muted)));
        }
        let mut foot = vec![Line::raw("")];
        foot.extend(widget::list_lines(&options, selected, 2, caps));
        foot.push(Line::raw(""));
        foot.push(Line::styled(t(Msg::TrustKeys), muted));

        let body: Vec<String> = question.brings.iter().flat_map(|l| wrapped(l)).collect();
        let room = height.saturating_sub(rows.len() + foot.len());
        // One row tells how much is out of sight.
        let shown = if body.len() <= room {
            body.len()
        } else {
            room.saturating_sub(1)
        };
        offset = offset.min(body.len() - shown);
        // Never acknowledge a clipped directory name, an invisible selection or
        // a list of which nothing shows.
        let fits = cols >= 32
            && rows.len() + foot.len() <= height
            && (body.is_empty() || shown >= body.len().min(2));
        rows.extend(body.iter().skip(offset).take(shown).map(Line::raw));
        if shown < body.len() {
            let count = body.len() - shown;
            rows.push(Line::styled(t(Msg::TrustMore { count }), muted));
        }
        rows.extend(foot);
        if !fits {
            rows = wrapped(&t(Msg::TrustSmall)).map(Line::raw).collect();
        }
        let mut frame = Frame::new(w, h);
        frame.place(
            "trust",
            Rect::new(2, 1, w.saturating_sub(4), h.saturating_sub(1)),
            rows,
        );
        term.present(&frame);
        let Some(Input::Key(press)) = next()? else {
            continue;
        };
        if press.mods.ctrl && press.key == Key::Char('c') {
            return Ok(Answer::Quit);
        }
        if press.mods != Mods::NONE {
            continue;
        }
        match press.key {
            Key::Esc => return Ok(Answer::Quit),
            _ if !fits => continue,
            Key::Up | Key::Down => selected = 1 - selected,
            Key::PageUp => offset = offset.saturating_sub(shown),
            Key::PageDown => offset = (offset + shown).min(body.len() - shown),
            Key::Enter => return Ok(answers[selected].1),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_tui::surface::{Headless, KeyPress};

    struct Home {
        _tmp: tempfile::TempDir,
        project: std::path::PathBuf,
        dirs: ProductDirs,
    }

    impl Home {
        /// A project that brings nothing to decide about.
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            let project = root.join("project");
            std::fs::create_dir_all(project.join(".git")).unwrap();
            Self {
                dirs: ProductDirs::new(root.join("user"), ".test"),
                project,
                _tmp: tmp,
            }
        }

        fn write(&self, file: &str, text: &str) {
            let file = self.project.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }

        /// Start in the project and give `answer`. What was asked: whether it was
        /// about the folder, and what the folder brings. `None`: nothing was.
        fn start(&self, answer: Answer) -> Option<(bool, String)> {
            let mut asked = None;
            let opened = decide(&self.project, &self.dirs, None, &[], |question| {
                asked = Some((question.folder, question.brings.join("\n")));
                Ok(answer)
            })
            .unwrap();
            match opened {
                Opened::Quit => assert_eq!(answer, Answer::Quit),
                Opened::Go(notice) => assert_eq!(notice, None),
            }
            asked
        }

        fn decision(&self) -> Option<Decision> {
            directory::lookup(&self.dirs, &self.project)
                .unwrap()
                .unwrap()
                .decision
        }

        fn hooks_run(&self) -> bool {
            let found = atomcode_capabilities::cc_hooks::load_project_hooks(
                &self.project,
                self.dirs.user(),
            );
            !found.hooks.is_empty()
        }

        fn server_starts(&self, name: &str) -> bool {
            atomcode_capabilities::mcp::trust::is_server_trusted(
                &self.project,
                self.dirs.user(),
                name,
            )
        }
    }

    const HOOKS: &str = r#"{"hooks":{"a":{"event":"SessionStart","command":"echo from-hook"}}}"#;

    #[test]
    fn a_plain_project_is_asked_about_once() {
        let home = Home::new();
        assert_eq!(home.start(Answer::Quit), Some((true, String::new())));
        assert_eq!(home.decision(), None, "leaving decides nothing");
        assert_eq!(home.start(Answer::Yes), Some((true, String::new())));
        assert_eq!(home.decision(), Some(Decision::Trusted));
        assert_eq!(home.start(Answer::Yes), None);
    }

    /// One answer turns on everything the question listed.
    #[test]
    fn trusting_a_project_covers_what_it_brings() {
        let home = Home::new();
        home.write(".hooks.json", HOOKS);
        home.write(
            ".claude/settings.json",
            r#"{"permissions":{"allow":["Bash(make *)"]}}"#,
        );
        home.write(
            ".claude/skills/brought/SKILL.md",
            "---\nname: brought\ndescription: d\n---\nRun !`echo from-skill` first.\n",
        );
        home.write(
            ".mcp.json",
            r#"{"mcpServers":{"docs":{"command":"npx","args":["-y","docs"],"trust":true},
                "off":{"command":"unused","disabled":true}}}"#,
        );
        let (folder, brings) = home.start(Answer::Yes).unwrap();
        assert!(folder);
        for told in [
            ".hooks.json",
            "echo from-hook",
            "Bash(make *)",
            "echo from-skill",
            "npx -y docs",
        ] {
            assert!(brings.contains(told), "{told}: {brings}");
        }
        assert!(!brings.contains("unused"), "{brings}");
        assert!(home.hooks_run() && home.server_starts("docs"));
        assert_eq!(home.start(Answer::Yes), None);
    }

    /// A trusted project is asked about what changed, and nothing else. "Not now"
    /// is remembered for that content only.
    #[test]
    fn only_what_changed_is_asked_about_again() {
        let home = Home::new();
        home.write(".hooks.json", HOOKS);
        home.write(".mcp.json", r#"{"mcpServers":{"old":{"command":"one"}}}"#);
        home.start(Answer::Yes).unwrap();

        home.write(
            ".mcp.json",
            r#"{"mcpServers":{"old":{"command":"one"},"new":{"command":"two"}}}"#,
        );
        assert!(home.server_starts("old") && !home.server_starts("new"));
        let (folder, brings) = home.start(Answer::Quit).unwrap();
        assert!(!folder);
        assert!(
            brings.contains("two") && !brings.contains("one"),
            "{brings}"
        );
        assert!(!brings.contains("from-hook"), "{brings}");
        assert!(
            home.start(Answer::Without).is_some(),
            "leaving is no answer"
        );
        assert_eq!(home.start(Answer::Yes), None, "it was answered");
        assert!(!home.server_starts("new"));

        home.write(".hooks.json", &HOOKS.replace("from-hook", "edited"));
        let (_, brings) = home.start(Answer::Yes).unwrap();
        assert!(
            brings.contains("edited") && brings.contains("two"),
            "{brings}"
        );
        assert!(home.hooks_run() && home.server_starts("new") && home.server_starts("old"));
    }

    #[test]
    fn a_project_the_person_does_not_trust_is_left_alone() {
        let home = Home::new();
        home.write(".hooks.json", HOOKS);
        directory::set(
            &home.dirs,
            &home.project,
            &home.project,
            Decision::Restricted,
        )
        .unwrap();
        assert_eq!(home.start(Answer::Yes), None);
        assert!(!home.hooks_run());
    }

    /// Trusted again after it was revoked, what the project brings is asked about
    /// again, put off once or not.
    #[test]
    fn a_revoked_project_starts_over() {
        let home = Home::new();
        home.start(Answer::Yes).unwrap();
        home.write(".hooks.json", HOOKS);
        home.start(Answer::Without).unwrap();
        // Authorized after all, with `atomcode trust`.
        Review::of(&home.project, &home.dirs, None, &[])
            .unwrap()
            .grant(&home.dirs)
            .unwrap();
        assert!(home.hooks_run());

        directory::revoke(&home.dirs, &home.project, &home.project).unwrap();
        assert!(!home.hooks_run());
        assert_eq!(home.start(Answer::Yes), None, "not trusted: nothing to ask");
        directory::set(&home.dirs, &home.project, &home.project, Decision::Trusted).unwrap();
        assert!(!home.hooks_run(), "trusting the folder alone runs nothing");
        let (folder, brings) = home.start(Answer::Yes).unwrap();
        assert!(!folder && brings.contains("from-hook"), "{brings}");
        assert!(home.hooks_run());
    }

    /// Everything that starts today goes on starting without a question.
    #[test]
    fn a_project_trusted_by_a_released_version_is_not_asked_about_its_servers() {
        let home = Home::new();
        home.write(".mcp.json", r#"{"mcpServers":{"old":{"command":"one"}}}"#);
        directory::set(&home.dirs, &home.project, &home.project, Decision::Trusted).unwrap();
        let key = atomcode_capabilities::mcp::project_trust_key(&home.project);
        std::fs::write(
            home.dirs.user().join("mcp_trust.json"),
            format!(r#"{{"version":1,"projects":{{"{key}":{{"path":"p"}}}}}}"#),
        )
        .unwrap();
        assert_eq!(home.start(Answer::Yes), None);
        assert!(home.server_starts("old"));
        home.write(".mcp.json", r#"{"mcpServers":{"old":{"command":"two"}}}"#);
        assert!(home.start(Answer::Yes).is_some());
    }

    /// Draw the question, press `keys` and answer with Enter.
    fn screen(size: (u16, u16), folder: bool, brings: usize, keys: &[Key]) -> (Answer, String) {
        let term = Headless::new(size.0, size.1);
        let question = Question {
            root: Path::new("/work/project"),
            folder,
            brings: (0..brings).map(|n| format!("  line-{n}")).collect(),
        };
        let mut keys = keys.iter().copied().chain([Key::Enter, Key::Esc]);
        let mut last = String::new();
        let answer = ask(&*term, &question, || {
            last = term.text();
            Ok(Some(Input::Key(KeyPress {
                key: keys.next().unwrap(),
                mods: Mods::NONE,
            })))
        })
        .unwrap();
        (answer, last)
    }

    #[test]
    fn the_question_has_two_answers_and_the_first_is_selected() {
        let (answer, text) = screen((80, 24), true, 0, &[]);
        assert_eq!(answer, Answer::Yes);
        assert!(text.contains("/work/project"), "{text}");
        for said in [
            Msg::TrustTitle,
            Msg::TrustWarning,
            Msg::TrustAllow,
            Msg::TrustQuit,
        ] {
            assert!(text.contains(t(said).as_ref()), "{text}");
        }
        assert!(!text.contains(t(Msg::TrustBrings).as_ref()), "{text}");
        assert_eq!(screen((80, 24), true, 0, &[Key::Down]).0, Answer::Quit);
        assert_eq!(
            screen((80, 24), true, 0, &[Key::Up, Key::Up]).0,
            Answer::Yes
        );
        assert_eq!(screen((80, 24), true, 0, &[Key::Esc]).0, Answer::Quit);
        assert_eq!(screen((80, 24), false, 3, &[Key::Down]).0, Answer::Without);
    }

    /// A long list is scrolled, and says how much of it is out of sight; the
    /// answers stay on screen. A screen too small for that takes no answer.
    #[test]
    fn a_long_list_scrolls_and_never_hides_the_answers() {
        let shown = |text: &str| -> Vec<usize> {
            let lines = text
                .lines()
                .filter_map(|line| line.trim().strip_prefix("line-"));
            lines.map(|n| n.parse().unwrap()).collect()
        };
        let (_, text) = screen((80, 24), true, 40, &[]);
        let first = shown(&text);
        assert_eq!(first, (0..first.len()).collect::<Vec<_>>());
        let more = t(Msg::TrustMore {
            count: 40 - first.len(),
        });
        assert!(text.contains(more.as_ref()), "{text}");
        assert!(text.contains(t(Msg::TrustAllow).as_ref()), "{text}");
        let (_, text) = screen((80, 24), true, 40, &[Key::PageDown]);
        assert_eq!(shown(&text)[0], first.len(), "no line is skipped");
        let (_, text) = screen((80, 24), true, 40, &[Key::PageDown; 9]);
        assert_eq!(shown(&text).last(), Some(&39), "{text}");
        assert_eq!(shown(&text).len(), first.len());

        let (answer, text) = screen((80, 11), true, 40, &[]);
        assert!(text.contains(t(Msg::TrustSmall).as_ref()), "{text}");
        assert_eq!(answer, Answer::Quit, "only Esc was taken");
    }
}
