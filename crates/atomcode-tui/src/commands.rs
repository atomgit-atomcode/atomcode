//! The commands this build ships, grouped by what they are about.
//!
//! Split into sets on purpose: the screen's own verbs, the session's, and
//! `/help`. Removing a set removes its commands, and a capability that wants a
//! command of its own contributes a set rather than editing anything here.
//!
//! There are no commands that read or rewrite the agent's config tree: the
//! agent is in the host's App, and what a person may change about it is what
//! host control offers (`docs/adr/0022` §7).

use crate::i18n::{t, t_verbatim, Msg};
use atomcode_i18n::product::{t as pt, Msg as PMsg};
use std::borrow::Cow;
use std::sync::Arc;

use async_trait::async_trait;
use atomcode_host_api::{HostCommand, HostError, HostReply};
use atomcode_kernel::message::Role;
use atomcode_kernel::provider::ReasoningEffort;
use atomcode_kernel::session::{derive_messages, SessionEvent};
use atomcode_plexus::Context;

use crate::command::{Category, Command, CommandOption, CommandSet, Commands, Outcome};
use crate::host::ToolOutput;
use crate::keymap::Action;

/// Quit, clear, fold — things the screen itself owns.
pub struct ScreenCommands;

/// Built per call rather than held in a `const`, because what each line says
/// depends on the language in force and `/language` changes that mid-session.
fn screen_catalogue() -> Vec<Command> {
    vec![
        // `/exit` keeps working as an alias — one row, not two.
        Command::said("quit", t(Msg::CmdAboutQuit))
            .with_aliases(&["exit"])
            .with_category(Category::Screen),
        Command::said("reasoning", t(Msg::CmdAboutReasoning)).with_category(Category::Screen),
        Command::said_taking(
            "tools",
            "[full|head|each|group]".into(),
            t(Msg::CmdAboutTools),
        )
        .with_category(Category::Screen),
        Command::said_taking(
            "errors",
            "[show|hide|toggle]".into(),
            t(Msg::CmdAboutErrors),
        )
        .with_category(Category::Screen),
        Command::said("showinject", t(Msg::CmdAboutShowInject)).with_category(Category::Screen),
        Command::said("mouse", t(Msg::CmdAboutMouse)).with_category(Category::Screen),
        Command::said("raw", t(Msg::CmdAboutRaw)).with_category(Category::Screen),
        Command::said("read", t(Msg::CmdAboutRead)).with_category(Category::Screen),
        Command::said("keys", t(Msg::CmdAboutKeys)).with_category(Category::Screen),
        // Taking its row stops on the line (`/todo `) for `add <task>` and the
        // rest to be typed; enter on the bare name still prints the plan. Run
        // bare from the menu, `add` could never be reached from it.
        Command::said_taking(
            "todo",
            "[add <task>|clear|show|hide]".into(),
            t(Msg::CmdAboutTodo),
        )
        .requiring()
        .with_category(Category::Task),
        Command::said("team", t(Msg::CmdAboutTeam)).with_category(Category::Task),
        Command::said("recap", t(Msg::CmdAboutRecap)).with_category(Category::Session),
        Command::said_taking("paste", t(Msg::CmdTakesPath), t(Msg::CmdAboutPaste))
            .with_category(Category::Screen),
        Command::said("config", t(Msg::CmdAboutConfig)).with_category(Category::Config),
        Command::said("theme", t(Msg::CmdAboutTheme)).with_category(Category::Screen),
        Command::said("provider", t(Msg::CmdAboutProviderPanel)).with_category(Category::Config),
    ]
}

#[async_trait]
impl CommandSet for ScreenCommands {
    fn id(&self) -> &'static str {
        "cmd-screen"
    }
    fn commands(&self) -> Vec<Command> {
        screen_catalogue()
    }
    async fn run(&self, name: &str, args: &str, ctx: &Context) -> Outcome {
        match name {
            "quit" | "exit" => Outcome::Do(Action::Quit),
            "reasoning" => Outcome::Do(Action::ToggleFold("reasoning")),
            "errors" => match args.trim().to_ascii_lowercase().as_str() {
                "" | "toggle" => Outcome::Do(Action::ToggleFold("provider_diagnostic")),
                "show" | "open" => Outcome::Do(Action::SetFold(
                    "provider_diagnostic",
                    crate::host::Showing::Open,
                )),
                "hide" | "fold" | "close" => Outcome::Do(Action::SetFold(
                    "provider_diagnostic",
                    crate::host::Showing::Folded,
                )),
                other => Outcome::Refused(
                    t(Msg::FoldUsage {
                        name: "errors",
                        other,
                    })
                    .into_owned(),
                ),
            },
            "tools" => match tool_output(&args.to_ascii_lowercase()) {
                Ok(action) => Outcome::Do(action),
                Err(why) => Outcome::Refused(why),
            },
            "showinject" => match showinject(&args.to_ascii_lowercase()) {
                Ok(action) => Outcome::Do(action),
                Err(why) => Outcome::Refused(why),
            },
            "mouse" => Outcome::Do(Action::ToggleMouse),
            "raw" => Outcome::Do(Action::ShowTranscript),
            "read" => Outcome::Do(Action::ReadTranscript),
            // The two panels a person toggles by name. Same gesture the fold
            // keys are, so a command and a key share one implementation — and
            // with a state named, the flat setter, because a toggle means the
            // opposite of itself every other time.
            //
            // The bare form stays a toggle: that is the gesture, and it is what
            // a person who can see the panel means. `show`/`hide` are for
            // everyone who cannot — a script, a keybinding, a session just
            // resumed onto a second screen.
            // `/todo` prints the plan, as `atomcode-tuix`'s does: the panel
            // leaves once every item is done, and this is how the finished list
            // is still read. The panel itself is the named states (and the fold
            // key), not the bare command.
            "todo" => {
                let args = args.trim();
                let verb = args
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let client = ctx.service::<crate::plugin::AgentClientSvc>();
                match verb.as_str() {
                    "" | "list" => match client {
                        Some(client) => {
                            Outcome::Said(client.with_events(crate::modules::todo::plan_text))
                        }
                        None => Outcome::Refused(t(Msg::NoAgent).into_owned()),
                    },
                    // The edits are the session's own `todo` command (`tool-todo`
                    // in the harness), which writes them into the log between
                    // turns; the screen only passes the words on, as they were
                    // typed — the task keeps its case.
                    "add" | "clear" | "source" => match client {
                        Some(client) => {
                            client.invoke("todo", args);
                            Outcome::Quiet
                        }
                        None => Outcome::Refused(t(Msg::NoAgent).into_owned()),
                    },
                    "toggle" | "show" | "open" | "hide" | "fold" | "close" => {
                        fold_command("todo", &verb)
                    }
                    other => Outcome::Refused(t(Msg::TodoUsage { other }).into_owned()),
                }
            }
            "team" => fold_command("team", args),
            // A typed way in to the thing ctrl-v does, because ctrl-v does not
            // always arrive: Windows terminals hand the paste to the key layer
            // as a keystroke, and some platforms have no clipboard this process
            // can read at all. With a path it does not need one.
            // Resolved by the handler rather than here, so the clipboard is
            // read once: `clipboard_image` decodes bytes, and asking it "is
            // there one?" here and "give it to me" there would decode twice —
            // and could get two different answers if the clipboard changed in
            // between. A path, though, is placed here: which directory a
            // relative one is in is the host's answer, and the handler cannot
            // wait for it.
            "recap" => Outcome::Do(Action::Recap),
            "paste" => match args.trim() {
                "" => Outcome::Do(Action::PasteFrom(None)),
                path => {
                    let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
                        return Outcome::Refused(t(Msg::NoAgent).into_owned());
                    };
                    match session_path(&client, path).await {
                        Ok(full) => {
                            Outcome::Do(Action::PasteFrom(Some(full.display().to_string())))
                        }
                        Err(refused) => refused,
                    }
                }
            },
            "config" => Outcome::Do(Action::ToggleSettings),
            "theme" => Outcome::Do(Action::OpenSetting("ui.theme")),
            "provider" => Outcome::Do(Action::ToggleProviders),
            "keys" => Outcome::Said(keys_help(ctx)),
            _ => Outcome::Quiet,
        }
    }
}

/// The word `/mode` takes for one of the four.
///
/// Beside the arm that reads them, and paired with [`mode_named`] by a
/// round-trip test: the cycle key asks for "the next one" and has to say it in
/// the same vocabulary a person types, so a second table here would be the
/// second place for the two to disagree.
pub fn mode_word(mode: atomcode_host_api::Mode) -> &'static str {
    use atomcode_host_api::Mode;
    match mode {
        Mode::Plan => "plan",
        Mode::Ask => "ask",
        Mode::AcceptEdits => "edits",
        Mode::Auto => "auto",
    }
}

/// The mode a word names, or `None` for a word that names none.
///
/// `accept-edits` is accepted as well as `edits`: the contract calls the mode
/// `AcceptEdits` and the shorter word is what the badge and the help text use,
/// so both spellings are the one mode rather than two.
pub fn mode_named(word: &str) -> Option<atomcode_host_api::Mode> {
    use atomcode_host_api::Mode;
    match word {
        "plan" => Some(Mode::Plan),
        "ask" => Some(Mode::Ask),
        "edits" | "accept-edits" => Some(Mode::AcceptEdits),
        "auto" => Some(Mode::Auto),
        _ => None,
    }
}

/// Turn `/showinject <what>` into the one action it means.
///
/// Split out from the dispatch because the interesting part is the refusal, and
/// a refusal that has to be written to be tested is a refusal that says what the
/// alternatives were. `/showinject` with nothing after it is the group — every
/// environmental injection at once — since that is the thing a person forms an
/// opinion about, not any one of them.
///
/// A named one is the same `Hidden → Folded → Open → Hidden` cycle `/reasoning`
/// is, with `Folded` standing in the label `[reminder]` alone: the useful middle
/// state for something that is off the screen because it is noise but is not
/// hidden from anybody who goes looking.
fn tool_output(what: &str) -> Result<Action, String> {
    // Bare: the cycle, which is what the key does too. One gesture, one
    // implementation — a press of ctrl-t and a bare `/tools` are the same act.
    if what.is_empty() {
        return Ok(Action::ToggleFold("tool_call"));
    }
    match what {
        "full" | "all" => Ok(Action::SetToolOutput(ToolOutput::Full)),
        "head" | "preview" => Ok(Action::SetToolOutput(ToolOutput::Head)),
        "each" | "one" => Ok(Action::SetToolOutput(ToolOutput::Each)),
        "group" | "run" => Ok(Action::SetToolOutput(ToolOutput::Group)),
        _ => Err(t(Msg::ToolOutputUnknown { what }).into_owned()),
    }
}

fn showinject(what: &str) -> Result<Action, String> {
    if what.is_empty() {
        return Ok(Action::ToggleFolds(
            crate::content::ENVIRONMENTAL_INJECTIONS.to_vec(),
        ));
    }
    // `all` rather than a fourth name: every kind in the table, peers included,
    // because "show me the injections" is a question about the screen and a
    // teammate's report is an injection flatly.
    if what == "all" {
        return Ok(Action::ToggleFolds(
            crate::content::INJECTIONS
                .iter()
                .map(|(_, kind)| *kind)
                .collect(),
        ));
    }
    match crate::content::injected_kind(what) {
        Some(kind) => Ok(Action::ToggleFold(kind)),
        None => Err(t(Msg::InjectionUnknown {
            what,
            names: &crate::content::INJECTIONS
                .iter()
                .map(|(name, _)| *name)
                .collect::<Vec<_>>()
                .join(" / "),
        })
        .into_owned()),
    }
}

/// Taking the conversation out of the terminal: onto the clipboard, onto disk.
///
/// Its own set rather than two more arms in [`SessionCommands`], because it is
/// the one part of the command surface a downstream build is most likely to
/// have an opinion about — a house that saves to its own wiki drops this row
/// and mounts its own, or keeps it and overrides `save` alone
/// ([`CommandSet::overrides`]).
pub struct TakeAwayCommands;

/// The most of a file `/view` will read into memory.
///
/// A cap and not a preference: without one, `/view` on a multi-gigabyte log
/// reads the whole thing into a `String` before anyone can press anything.
/// The three caps below are the ones `atomcode-tuix` settled on, kept because
/// their job is to be large enough that nobody meets them by accident.
const VIEW_MAX_BYTES: u64 = 8 * 1024 * 1024;
/// The most lines it will show. Past this the file is a haystack, not a read.
const VIEW_MAX_LINES: usize = 1000;
/// The most characters kept from one line. A minified bundle is one line of
/// two million; wrapping it fills the screen with a single row of the file.
const VIEW_MAX_LINE: usize = 2000;

/// `/team` and `/todo`: the bare toggle, or a named state.
///
/// **An argument nobody recognises is refused, not ignored.** Both commands
/// used to drop `args` on the floor, so `/team stauts` toggled the panel — a
/// typo that did something, which is the one thing a typo must never do. That
/// is the bug this shape fixes; the named states are what it fixes it with.
///
/// `hide` is [`Showing::Folded`] rather than gone: neither panel is hideable
/// ([`crate::host::Showing`] — only reasoning and the environment's injections
/// are), so one row is as far away as they go. Named `hide` anyway, because
/// that is the word people reach for and the panel does go away as a thing you
/// read.
fn fold_command(kind: &'static str, args: &str) -> Outcome {
    use crate::host::Showing;
    match args.trim().to_ascii_lowercase().as_str() {
        "" | "toggle" => Outcome::Do(Action::ToggleFold(kind)),
        "show" | "open" => Outcome::Do(Action::SetFold(kind, Showing::Open)),
        "hide" | "fold" | "close" => Outcome::Do(Action::SetFold(kind, Showing::Folded)),
        other => Outcome::Refused(t(Msg::FoldUsage { name: kind, other }).into_owned()),
    }
}

/// Which file a typed path means — for `/view`, and for `/paste <path>`.
///
/// Its own function because it is a decision with three inputs and one right
/// answer, and the alternative is judging it through a command dispatch that
/// would have to own the machine's home directory to say anything. Shared by
/// the two commands that take a path rather than copied, so `~/shot.png` and
/// `~/notes.md` cannot come to mean files in two different places.
///
/// `~/…` is expanded **before** the absolute test, not after: an unexpanded
/// `~/notes.md` is a relative path, so it would be joined onto the working
/// directory and the refusal would name a file nobody meant.
pub(crate) fn view_path(
    typed: &str,
    root: &str,
    home: Option<&std::path::Path>,
) -> std::path::PathBuf {
    let expanded = crate::text::expand_home_with(typed, home);
    let path = std::path::Path::new(&expanded);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::path::Path::new(root).join(path)
    }
}

/// A file as `/view` will show it, and what had to be left out to show it.
struct Viewed {
    body: String,
    /// The file was longer than [`VIEW_MAX_BYTES`], so this is its opening.
    at_byte_cap: bool,
    /// Lines past [`VIEW_MAX_LINES`] were dropped.
    at_line_cap: bool,
    /// How many lines were cut at [`VIEW_MAX_LINE`].
    long_lines: usize,
}

/// Read a file for `/view`, bounded on all three axes.
///
/// Returns `Ok(None)` for a file that is not text. A binary opened in a text
/// viewer is not a degraded read — it is a screenful of garbage plus whatever
/// escape sequences happened to be in it, so it is refused by name instead.
/// (`crate::text::for_screen` would strip those on the way out; this refuses
/// earlier because "here are 8MB of nothing" is not worth drawing.)
///
/// **NUL first, then lossy.** The byte cap can land mid-character, and a file
/// that is merely not-UTF-8 (a latin-1 README) still reads fine with
/// replacement characters — so invalid UTF-8 alone is not the test. An embedded
/// NUL is: no text file has one, every binary does.
fn view_file(path: &std::path::Path) -> std::io::Result<Option<Viewed>> {
    view_file_within(path, VIEW_MAX_BYTES, VIEW_MAX_LINES, VIEW_MAX_LINE)
}

/// [`view_file`] with the three caps passed in, so each one can be judged
/// against a file of a few bytes instead of one of eight megabytes.
fn view_file_within(
    path: &std::path::Path,
    max_bytes: u64,
    max_lines: usize,
    max_line: usize,
) -> std::io::Result<Option<Viewed>> {
    use std::io::Read as _;
    let file = std::fs::File::open(path)?;
    let mut bytes = Vec::new();
    // One past the cap, so "exactly at the cap" and "longer than the cap" are
    // distinguishable without a second trip to the filesystem.
    std::io::Read::take(file, max_bytes + 1).read_to_end(&mut bytes)?;
    let at_byte_cap = bytes.len() as u64 > max_bytes;
    if at_byte_cap {
        bytes.truncate(max_bytes as usize);
    }
    if bytes.contains(&0) {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut body = String::new();
    let mut long_lines = 0;
    let mut lines = text.lines();
    for line in lines.by_ref().take(max_lines) {
        if line.chars().count() > max_line {
            long_lines += 1;
            let keep: String = line.chars().take(max_line).collect();
            body.push_str(&keep);
        } else {
            body.push_str(line);
        }
        body.push('\n');
    }
    Ok(Some(Viewed {
        body,
        at_byte_cap,
        at_line_cap: lines.next().is_some(),
        long_lines,
    }))
}

fn take_away_catalogue() -> Vec<Command> {
    vec![
        Command::said_taking("copy", "[msg|code|quote]".into(), t(Msg::CmdAboutCopy))
            .with_category(Category::Content),
        Command::said_taking("save", t(Msg::CmdTakesFilename), t(Msg::CmdAboutSave))
            .with_category(Category::Content),
        // Not `requiring`: a bare `/view` is the list of files to pick one from.
        Command::said_taking("view", t(Msg::CmdTakesPath), t(Msg::CmdAboutView))
            .with_category(Category::Content),
    ]
}

#[async_trait]
impl CommandSet for TakeAwayCommands {
    fn id(&self) -> &'static str {
        "cmd-take-away"
    }
    fn commands(&self) -> Vec<Command> {
        take_away_catalogue()
    }
    async fn run(&self, name: &str, args: &str, ctx: &Context) -> Outcome {
        let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
            return Outcome::Refused(t(Msg::NoAgent).into_owned());
        };
        match name {
            // What a person reaches for first is the answer itself — pasting it
            // into an issue, a review, a message — or the one part of it that
            // was written to be used: the block to run, the draft to send.
            // Dragging across a wrapped terminal is how that picks up gutters
            // and fold marks, which is why the command exists.
            //
            // So a bare `/copy` puts up the list of what there is to take, the
            // whole reply first and under the cursor; a reply with no parts has
            // nothing to choose and is copied at once. `/copy msg` is the whole
            // reply without asking, and the list's last row makes that what the
            // bare form does.
            "copy" => {
                // Whether there is a clipboard at all is asked **first**: it is
                // the more fundamental refusal, and a terminal without one
                // (no `SurfaceSvc` mounted) would otherwise answer "there is
                // nothing to copy yet" — pointing the person at the wrong thing.
                let Some(surface) = ctx.service::<crate::plugin::SurfaceSvc>() else {
                    return Outcome::Refused(t(Msg::NoClipboard).into_owned());
                };
                let Some((mut what, as_of)) = CopyWhat::of(args) else {
                    return Outcome::Refused(t(Msg::CopyUsage).into_owned());
                };
                let settings = ctx.service::<crate::plugin::SettingsSvc>();
                match (&what, &settings) {
                    (CopyWhat::Ask, Some(settings)) if !copy_picker_on(&settings.rows()) => {
                        what = CopyWhat::Reply;
                    }
                    (CopyWhat::AlwaysReply, Some(settings)) => {
                        if let Err(why) = settings.set(crate::settings::COPY_PICKER, "false") {
                            return Outcome::Refused(why);
                        }
                    }
                    (CopyWhat::AlwaysReply, None) => {
                        return Outcome::Refused(t(Msg::NoSettingsPort).into_owned());
                    }
                    _ => {}
                }
                // The text is read under the client's lock (so the copy is of
                // one consistent conversation), but the clipboard write is not:
                // it is terminal I/O, and holding the lock across it would
                // block every other reader of the conversation for as long as
                // the terminal takes to answer.
                let can_skip = settings.is_some();
                let copied = client.with_events(|events| copy_text(events, what, as_of, can_skip));
                match copied {
                    CopyOutcome::Refused(reason) => Outcome::Refused(reason),
                    CopyOutcome::Pick(sheet) => Outcome::Do(Action::OpenSheet(sheet)),
                    CopyOutcome::Ready { text, said } => {
                        Outcome::Said(surface.copy(&text).words(said))
                    }
                }
            }
            // Markdown rather than the screen's own rendering: what is saved is
            // read elsewhere — in an editor, in a review, in an issue — and the
            // gutters and the fold marks belong to this screen.
            "save" => {
                let text = client.with_events(as_markdown);
                if text.trim().is_empty() {
                    return Outcome::Refused(t(Msg::SaveNothingYet).into_owned());
                }
                let name = match args.trim() {
                    "" => format!("atomcode-{}.md", client.session().replace('/', "-")),
                    given => given.to_string(),
                };
                // Relative to where the session is working, not to wherever the
                // process happened to be started: a person saying `/save` means
                // "beside the code I am looking at".
                let path = match session_path(&client, &name).await {
                    Ok(path) => path,
                    Err(refused) => return refused,
                };
                // **An existing file that this command did not write is not
                // overwritten.** `/save` produces markdown; a `.md` target is
                // therefore a previous save being replaced, which is what a
                // person means by saving again. Any other extension is a file
                // that came from somewhere else — `/save Cargo.toml` would
                // destroy it, silently, with a transcript. Refusing costs one
                // retype; the other way round costs the file.
                let markdown = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"));
                if path.exists() && !markdown {
                    return Outcome::Refused(
                        t(Msg::SaveWouldOverwrite {
                            path: &crate::text::collapse_home(&path.display().to_string()),
                        })
                        .into_owned(),
                    );
                }
                match std::fs::write(&path, text) {
                    Ok(()) => Outcome::Said(
                        t(Msg::SavedTo {
                            path: &path.display().to_string(),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(
                        t(Msg::SaveFailed {
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    ),
                }
            }
            // Looking at a file costs a turn otherwise — and puts the whole
            // file in the conversation for good. This sends nothing and logs
            // nothing.
            "view" => {
                let path = args.trim();
                // Nothing named: every file here, to pick one from — filtered as
                // it is typed, the way the classic screen's file picker does it.
                // The pick is `/view <path>`, so the file opens where a typed
                // path would, and Esc comes back to this list.
                if path.is_empty() {
                    let here = match working_dir(client.control(), client.root()).await {
                        Ok(here) => here,
                        Err(why) => return Outcome::Refused(why),
                    };
                    let root = std::path::PathBuf::from(&here);
                    let own = ctx
                        .service::<crate::plugin::ProductDirsSvc>()
                        .map(|dirs| dirs.project_dir_name().to_string())
                        .unwrap_or_default();
                    let files = tokio::task::spawn_blocking(move || {
                        atomcode_capabilities::file_index::FileIndex::files_blocking(&root, &own)
                    })
                    .await
                    .unwrap_or_default();
                    let rows = files
                        .into_iter()
                        .map(|file| crate::sheet::Row::new(format!("/view {file}"), file))
                        .collect();
                    return Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                        crate::sheet::List::new("view", t(Msg::ViewPickerTitle), rows)
                            .empty(t(Msg::ViewPickerEmpty)),
                    )));
                }
                let full = match session_path(&client, path).await {
                    Ok(full) => full,
                    Err(refused) => return refused,
                };
                let shown = crate::text::collapse_home(&full.display().to_string());
                match view_file(&full) {
                    // Read here rather than in the overlay: an overlay draws
                    // under the same rule a view module does — pure, no IO.
                    Ok(Some(seen)) => {
                        // What was left out rides in the title, not on the last
                        // line: the reader who needs to know is the one who
                        // never reaches the end.
                        let mut notes = Vec::new();
                        if seen.at_byte_cap {
                            notes.push(
                                t(Msg::ViewTooBig {
                                    mb: VIEW_MAX_BYTES / (1024 * 1024),
                                })
                                .into_owned(),
                            );
                        } else if seen.at_line_cap {
                            notes.push(
                                t(Msg::ViewOnlyFirstLines {
                                    lines: VIEW_MAX_LINES,
                                })
                                .into_owned(),
                            );
                        }
                        if seen.long_lines > 0 {
                            notes.push(
                                t(Msg::ViewLongLinesCut {
                                    lines: seen.long_lines,
                                })
                                .into_owned(),
                            );
                        }
                        let mut title =
                            vec![crate::sheet::Piece::new(shown, crate::sheet::Tone::Plain)];
                        if !notes.is_empty() {
                            title.push(crate::sheet::Piece::new(
                                format!("  ({})", notes.join(" · ")),
                                crate::sheet::Tone::Warning,
                            ));
                        }
                        Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::read(
                            crate::sheet::Read::file("view", title, &seen.body)
                                .empty(t(Msg::OverlayEmptyFile).trim()),
                        )))
                    }
                    Ok(None) => Outcome::Refused(t(Msg::ViewNotText { path: &shown }).into_owned()),
                    Err(error) => Outcome::Refused(
                        t(Msg::FileUnreadable {
                            path,
                            error: &error.to_string(),
                        })
                        .into_owned(),
                    ),
                }
            }
            _ => Outcome::Quiet,
        }
    }
}

/// The conversation: what is in it, what to do with it, and which one it is.
pub struct SessionCommands;

/// The UI languages `/language` offers inline in the slash menu. A picked row
/// dispatches the same `/language <value>` form as hand-written input, so the
/// host remains the only owner of persistence and immediate locale application.
fn language_options() -> Vec<CommandOption> {
    [
        (
            "auto",
            crate::i18n::product::Msg::OnboardingLanguageOptionAuto,
        ),
        ("en", crate::i18n::product::Msg::OnboardingLanguageOptionEn),
        (
            "zh_CN",
            crate::i18n::product::Msg::OnboardingLanguageOptionZhCn,
        ),
    ]
    .into_iter()
    .map(|(value, message)| CommandOption::new(value, crate::i18n::product::t(message)))
    .collect()
}

/// The reasoning-effort levels the slash menu offers inline, in place of a
/// modal: the closed set from the one place that defines it, plus `default`
/// (leave it to the endpoint). A pick dispatches `/effort <value>`, so this and
/// a typed `/effort high` reach one implementation.
fn effort_options() -> Vec<CommandOption> {
    let mut out: Vec<CommandOption> = atomcode_harness::REASONING_EFFORT_LEVELS
        .iter()
        .map(|level| CommandOption::new(*level, t(Msg::EffortAbout)))
        .collect();
    out.push(CommandOption::new("default", t(Msg::EffortDefaultAbout)));
    out
}

/// The background sessions, in slot order, as the host answers them now.
async fn background_list(
    control: &Arc<dyn atomcode_host_api::HostControl>,
) -> Result<Vec<atomcode_host_api::BackgroundSession>, String> {
    match control.call(HostCommand::BackgroundSessions).await {
        Ok(HostReply::BackgroundSessions { sessions }) => Ok(sessions),
        Ok(other) => Err(format!("{other:?}")),
        Err(error) => Err(refusal(error)),
    }
}

/// `/background` (`/bg`): bare, `<task>`, `list`, `<N>`, `drop <N|id>` — and
/// `tell <id> <text>`, which is what the panel's reply sends (not listed: a
/// person replies from the panel, where the id is the row they are on).
async fn background_command(
    control: &Arc<dyn atomcode_host_api::HostControl>,
    root: &str,
    args: &str,
) -> Outcome {
    let mut words = args.splitn(2, char::is_whitespace);
    let first = words.next().unwrap_or("").trim();
    let rest = words.next().unwrap_or("").trim();
    // A slot number as `/bg list` numbers it, or a session id as the panel
    // names it — both land on the same id.
    let resolve = |sessions: &[atomcode_host_api::BackgroundSession], which: &str| match which
        .parse::<usize>()
    {
        Ok(slot) => sessions
            .get(slot.wrapping_sub(1))
            .map(|s| (slot, s.clone()))
            .ok_or_else(|| {
                t(Msg::BgNoSuchSlot {
                    slot,
                    count: sessions.len(),
                })
                .into_owned()
            }),
        Err(_) => sessions
            .iter()
            .position(|s| s.session == which)
            .map(|at| (at + 1, sessions[at].clone()))
            .ok_or_else(|| t(Msg::BgUsage).into_owned()),
    };
    // A word is a subcommand only where it cannot be a task: `list` alone,
    // `drop 2`, a bare slot number. Anything else is words for a new background
    // session to work on — "tell me why the build is slow" is a task, not
    // `tell` addressed to a session called "me".
    //
    // A target is a slot number, or a session id as the panel sends it
    // (`/bg drop <id>` for ctrl+d) — an id is a UUID, which no task reads as.
    let is_target = |word: &str| {
        let word = word.split_whitespace().next().unwrap_or("");
        word.parse::<usize>().is_ok()
            || (word.len() == 36
                && word.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
                && word.matches('-').count() == 4)
    };
    let is_slot = |word: &str| word.parse::<usize>().is_ok();
    let first = match first {
        "list" | "ls" | "help" if rest.is_empty() => first,
        "drop" if is_target(rest) && rest.split_whitespace().count() == 1 => first,
        "tell" if is_target(rest) => first,
        "" => first,
        which if is_slot(which) && rest.is_empty() => which,
        _ => return start_background(control, None, args).await,
    };
    match first {
        "" => match control
            .call(HostCommand::Background {
                session: root.to_string(),
            })
            .await
        {
            Ok(HostReply::Backgrounded { session, .. }) => {
                let view = background_list(control).await.unwrap_or_default();
                Outcome::Do(Action::OpenBg {
                    moved: Some(session),
                    view: crate::bg::BgView::from_host(view),
                })
            }
            Ok(other) => Outcome::Refused(format!("{other:?}")),
            Err(error) => Outcome::Refused(refusal(error)),
        },
        "list" | "ls" => match background_list(control).await {
            Ok(sessions) => Outcome::Do(Action::OpenBg {
                moved: None,
                view: crate::bg::BgView::from_host(sessions),
            }),
            Err(why) => Outcome::Refused(why),
        },
        "help" => Outcome::Said(t(Msg::BgUsage).into_owned()),
        "drop" | "tell" => {
            let sessions = match background_list(control).await {
                Ok(sessions) => sessions,
                Err(why) => return Outcome::Refused(why),
            };
            let (which, text) = match first {
                "tell" => {
                    let mut parts = rest.splitn(2, char::is_whitespace);
                    (
                        parts.next().unwrap_or("").trim(),
                        parts.next().unwrap_or("").trim(),
                    )
                }
                _ => (rest, ""),
            };
            if which.is_empty() || (first == "tell" && text.is_empty()) {
                return Outcome::Refused(t(Msg::BgUsage).into_owned());
            }
            let (slot, session) = match resolve(&sessions, which) {
                Ok(found) => found,
                Err(why) => return Outcome::Refused(why),
            };
            let command = if first == "tell" {
                HostCommand::TellBackground {
                    target: session.session.clone(),
                    text: text.to_string(),
                }
            } else {
                HostCommand::DropBackground {
                    target: session.session.clone(),
                }
            };
            match control.call(command).await {
                Ok(_) if first == "tell" => {
                    let title = session.title.unwrap_or(session.session);
                    // The title is text the person wrote, so its braces are
                    // theirs — the same fence `/work` puts its ids through.
                    Outcome::Said(t_verbatim(Msg::BgTold { title: &title }).into_owned())
                }
                Ok(_) => Outcome::Said(t(Msg::BgDropped { slot }).into_owned()),
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
        which => {
            if which.parse::<usize>().is_err() || !rest.is_empty() {
                return Outcome::Refused(t(Msg::BgUsage).into_owned());
            }
            let sessions = match background_list(control).await {
                Ok(sessions) => sessions,
                Err(why) => return Outcome::Refused(why),
            };
            let (_, session) = match resolve(&sessions, which) {
                Ok(found) => found,
                Err(why) => return Outcome::Refused(why),
            };
            match control
                .call(HostCommand::Foreground {
                    session: root.to_string(),
                    target: session.session,
                })
                .await
            {
                Ok(_) => Outcome::Quiet,
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
    }
}

/// `/work`: the shell commands still running — bare (the list), `see <job>`,
/// `drop <job>`.
///
/// **Not `/bg`.** A background *session* is a conversation out of view; a
/// background *job* is a command still going. They are different things, so
/// they get different names and different commands: `/bg list` and
/// `/work` must never be mistaken for one another.
///
/// The host owns the table — which jobs exist, what each wrote — so every
/// question here goes through the host contract.
async fn work_command(control: &Arc<dyn atomcode_host_api::HostControl>, args: &str) -> Outcome {
    let mut words = args.splitn(2, char::is_whitespace);
    let first = words.next().unwrap_or("").trim();
    let rest = words.next().unwrap_or("").trim();
    match first {
        // The list takes no argument. `/work list bg-7` is a mistake, and
        // silently ignoring the extra word would show the whole table as if
        // that were what was asked for — the same reason `see` and `drop`
        // insist on one word.
        "" | "list" | "ls" if rest.is_empty() => match work_list(control).await {
            Ok(jobs) => {
                let rows = jobs
                    .into_iter()
                    .map(|job| {
                        let label = crate::text::one_line(&crate::text::for_buffer(&job.job_id));
                        let command = crate::text::for_buffer(&job.command);
                        let summary = crate::text::one_line(&command);
                        let state = work_state_words(&job);
                        crate::sheet::Row::new(format!("/work see {}", job.job_id), label)
                            .about(format!("{state} · {summary}"))
                    })
                    .collect();
                let list = crate::sheet::List::new("work", t(Msg::CmdAboutWork), rows)
                    .empty(t(Msg::WorkEmpty));
                Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(list)))
            }
            Err(why) => Outcome::Refused(why),
        },
        // `see` is the word a person types to read one; `show` is the other
        // word for the same gesture, and both land on it.
        "see" | "show" => {
            // `rest` was trimmed when it was taken; trimming it again is a
            // no-op that only makes the reader wonder what it was for.
            let job_id = rest;
            // **One word, or it is not an id.** An id is `bg-7` — one word.
            // A parameter with a space in it is a mistyped command, and
            // sending it on would answer "there is no background job 'bg-7
            // please'" instead of saying what was wrong with the input.
            if job_id.is_empty() || job_id.split_whitespace().count() != 1 {
                return Outcome::Refused(t(Msg::WorkUsage).into_owned());
            }
            match control
                .call(HostCommand::BackgroundJob {
                    job_id: job_id.to_string(),
                })
                .await
            {
                Ok(HostReply::BackgroundJobDetail { job }) => {
                    let state = work_state_words(&job);
                    // The command as it was given, cleaned the way foreign text
                    // is cleaned: terminal escapes eaten, stray control
                    // characters dropped, the line structure kept — the detail
                    // is where the whole command belongs, so unlike the list
                    // row it is not squeezed onto one line.
                    let command = crate::text::for_buffer(&job.command);
                    // The id goes through the same fence as the command: it is
                    // foreign text like any other, and the list row already
                    // refuses to let it escape onto the screen.
                    //
                    // **And onto one line, like the list row's id.** The id
                    // shares the first line with the state and the time, so
                    // a newline in it would break that row — the command is
                    // the part that keeps its line structure here, and it is
                    // the part that gets its own line below.
                    let job_id = crate::text::one_line(&crate::text::for_buffer(&job.job_id));
                    let mut said = match crate::content::clock_of_with_date(job.started_at) {
                        Some(started) => t_verbatim(Msg::WorkDetail {
                            job_id: &job_id,
                            command: &command,
                            state: &state,
                            started: &started,
                        })
                        .into_owned(),
                        // No clock reading to show: leave the "started" half
                        // out entirely rather than print a bare dash after a
                        // word that promises a time.
                        None => t_verbatim(Msg::WorkDetailUntimed {
                            job_id: &job_id,
                            command: &command,
                            state: &state,
                        })
                        .into_owned(),
                    };
                    // The same fence the command went through: a job's
                    // output is foreign text like any other, and the
                    // screen's last line of defence is here rather than
                    // in whoever produced it.
                    //
                    // **The emptiness is judged after the cleaning.** A tail
                    // that was nothing but escapes cleans to nothing, and
                    // adding a blank line for it would leave the detail with
                    // a gap where its output should be.
                    let tail = crate::text::for_buffer(&job.output_tail);
                    if !tail.is_empty() {
                        said.push_str("\n\n");
                        said.push_str(&tail);
                    }
                    let doc = crate::sheet::Doc::new(
                        "work",
                        Vec::new(),
                        vec![crate::sheet::DocTab::plain(said)],
                    );
                    Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::doc(doc)))
                }
                Ok(other) => Outcome::Refused(
                    t(Msg::HostSaidSomethingElse {
                        reply: &format!("{other:?}"),
                    })
                    .into_owned(),
                ),
                // The list is a snapshot: the model's `bash_poll` or another
                // `/work drop` may have taken this one since. Say that the
                // job is gone — the session has nothing to do with it.
                Err(HostError::NotFound) => Outcome::Refused(
                    t_verbatim(Msg::WorkNoSuchJob {
                        // Both layers, like every other id on this screen: an
                        // id cannot carry a line break into a row of its own.
                        job_id: &crate::text::one_line(&crate::text::for_buffer(job_id)),
                    })
                    .into_owned(),
                ),
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
        "drop" => {
            // Already trimmed when it was taken.
            let job_id = rest;
            // One word, or it is not an id — the same rule as `see`.
            if job_id.is_empty() || job_id.split_whitespace().count() != 1 {
                return Outcome::Refused(t(Msg::WorkUsage).into_owned());
            }
            match control
                .call(HostCommand::DropBackgroundJob {
                    job_id: job_id.to_string(),
                })
                .await
            {
                Ok(HostReply::BackgroundJobDropped { job_id, signalled }) => {
                    // The same fence the list row and the detail put it
                    // through: an id is foreign text like any other, and it
                    // shares its row with the rest of the sentence.
                    let job_id = crate::text::one_line(&crate::text::for_buffer(&job_id));
                    Outcome::Said(if signalled {
                        t_verbatim(Msg::WorkDropped { job_id: &job_id }).into_owned()
                    } else {
                        t_verbatim(Msg::WorkDroppedAlreadyFinished { job_id: &job_id }).into_owned()
                    })
                }
                Ok(other) => Outcome::Refused(
                    t(Msg::HostSaidSomethingElse {
                        reply: &format!("{other:?}"),
                    })
                    .into_owned(),
                ),
                Err(HostError::NotFound) => Outcome::Refused(
                    t_verbatim(Msg::WorkNoSuchJob {
                        // Both layers, like every other id on this screen: an
                        // id cannot carry a line break into a row of its own.
                        job_id: &crate::text::one_line(&crate::text::for_buffer(job_id)),
                    })
                    .into_owned(),
                ),
                // A job the host could not safely signal is **kept**: it is
                // still on the list and can still be looked at. That has its
                // own sentence, and `refusal` is where it lives — one place
                // for it, so the two callers cannot drift apart.
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
        _ => Outcome::Refused(t(Msg::WorkUsage).into_owned()),
    }
}

/// The background jobs, as the host holds them now.
async fn work_list(
    control: &Arc<dyn atomcode_host_api::HostControl>,
) -> Result<Vec<atomcode_host_api::BackgroundJob>, String> {
    match control.call(HostCommand::BackgroundJobs).await {
        Ok(HostReply::BackgroundJobs { jobs, .. }) => Ok(jobs),
        Ok(other) => Err(t(Msg::HostSaidSomethingElse {
            reply: &format!("{other:?}"),
        })
        .into_owned()),
        Err(error) => Err(refusal(error)),
    }
}

/// How a job stands, in the words the screen shows.
///
/// A shell that has exited while something it started still holds the output
/// is **not** done: that child may well be the one holding the port. Saying
/// only "exited (0)" would read as "nothing is running any more", which is the
/// exact blind spot `/work` exists to close.
fn work_state_words(job: &atomcode_host_api::BackgroundJob) -> String {
    use atomcode_host_api::BackgroundJobState as S;
    let state = match &job.state {
        S::Running => t(Msg::WorkStateRunning).into_owned(),
        S::Exited { code } => t(Msg::WorkStateExited { code: *code }).into_owned(),
        S::Killed => t(Msg::WorkStateKilled).into_owned(),
        // The state enum is `#[non_exhaustive]`: a new state may be added
        // without breaking this file. Say what is known rather than
        // pretending to know the state.
        _ => t(Msg::WorkStateUnknown).into_owned(),
    };
    if job.left_running {
        format!("{state} {}", t(Msg::WorkLeftRunning))
    } else {
        state
    }
}

/// Start a new session in the background on `task`; the one on screen stays.
///
/// `reviewed` is what the session is about and the scope to measure, for the
/// callers that know it (`/review`): the line that says it started then names the
/// work and how many files it touches. `None` for a plain `/background <task>`.
async fn start_background(
    control: &Arc<dyn atomcode_host_api::HostControl>,
    reviewed: Option<(&str, &str)>,
    task: &str,
) -> Outcome {
    match control
        .call(HostCommand::StartBackground {
            text: task.to_string(),
            scope: reviewed.map(|(_, scope)| scope.to_string()),
        })
        .await
    {
        Ok(HostReply::Backgrounded { slot, files, .. }) => Outcome::Said(match reviewed {
            Some((what, _)) => t(Msg::ReviewStarted { what, files }).into_owned(),
            None => t(Msg::BgStarted { slot }).into_owned(),
        }),
        Ok(other) => Outcome::Refused(format!("{other:?}")),
        Err(error) => Outcome::Refused(refusal(error)),
    }
}

/// `/review`: what the session it starts is asked to do.
///
/// The compact syntax becomes the explicit schema the `code_review` tool takes —
/// `[deep|deep+verify] [staged|<base>]` — and stays pure so the command's meaning
/// is judged without a session. `<base>` means the committed `base..HEAD` range,
/// not the legacy top-level `base` field whose diff quietly included the working
/// tree as a side effect.
/// `/review` 的简写拆成 *(深度, 范围, 关注点)*:
/// `[deep|deep+verify] [staged|<base>] [关注点…]`。
///
/// 一处解析、两处用:[`review_prompt`] 把它翻成工具要的 schema,[`review_what`] 把它
/// 说成人要读的那句话 —— 两个口径不会各拆一半而对不上。
///
/// **只有像 ref 的第一个词才是范围。** 人会顺着说一句 `/review 下代码改动`,
/// 原来那整句被当成 base,屏上说「审查 下代码改动 之后的提交」,后台那段对话
/// 拿着一个不存在的 ref 去跑。git 的 ref 是 ASCII 写的、也不以 `-` 开头(那是
/// 选项),所以不是这样的词、以及范围后面剩下的话,都是关注点:范围照旧按默认
/// (未提交的改动),那句话交给评审去看重。
fn review_scope(arg: &str) -> (Option<&str>, &str, &str) {
    let arg = arg.trim();
    // A leading `deep+verify` or `deep` keyword — alone or before a scope — sets
    // the depth; what follows is the scope and the focus.
    let (depth, rest) = if let Some(rest) = arg
        .strip_prefix("deep+verify")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        (Some("deep+verify"), rest.trim())
    } else if let Some(rest) = arg
        .strip_prefix("deep")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    {
        (Some("deep"), rest.trim())
    } else {
        (None, arg)
    };
    let (word, after) = match rest.split_once(char::is_whitespace) {
        Some((word, after)) => (word, after.trim()),
        None => (rest, ""),
    };
    if word.is_ascii() && !word.starts_with('-') {
        (depth, word, after)
    } else {
        (depth, "", rest)
    }
}

/// `/review` 那一行说它要干什么:范围,说得出深度时连深度一起,有关注点再跟上它。
fn review_what(arg: &str) -> String {
    let (depth, scope, focus) = review_scope(arg);
    let mut what = if scope.is_empty() {
        t(Msg::ReviewWhatUncommitted).into_owned()
    } else if scope.eq_ignore_ascii_case("staged") {
        t(Msg::ReviewWhatStaged).into_owned()
    } else {
        t(Msg::ReviewWhatRange { base: scope }).into_owned()
    };
    if let Some(depth) = depth {
        what = format!("{what}  {depth}");
    }
    if !focus.is_empty() {
        what = format!("{what} · {focus}");
    }
    what
}

fn review_prompt(arg: &str) -> String {
    let (depth, scope, focus) = review_scope(arg);
    let scope_json = if scope.is_empty() {
        r#"{"kind":"working_tree"}"#.to_string()
    } else if scope.eq_ignore_ascii_case("staged") {
        r#"{"kind":"staged"}"#.to_string()
    } else {
        format!(
            r#"{{"kind":"range","base":{base},"head":"HEAD"}}"#,
            base = serde_json::to_string(scope).expect("serializing a string cannot fail")
        )
    };
    let args = match depth {
        Some(depth) => format!(r#"{{"scope":{scope_json},"depth":"{depth}"}}"#),
        None => format!(r#"{{"scope":{scope_json}}}"#),
    };
    let args = if focus.is_empty() {
        args
    } else {
        let mut value: serde_json::Value =
            serde_json::from_str(&args).expect("valid review arguments");
        value["instructions"] = serde_json::Value::String(focus.to_owned());
        value.to_string()
    };
    let ask = format!(
        "/review {arg}\nReview the requested changes: call the `code_review` tool with {args}, then give me a \
         concise summary of its findings. Preserve the user's instructions in the tool call and \
         summary. If they requested conclusions only or no edits, stop after reporting without \
         applying fixes. Otherwise, follow their authorized task; findings are not new authorization \
         to modify files."
    );
    // 保留原话给外层汇总,同时通过 instructions 传到后台和内层 reviewer。
    match focus {
        "" => ask,
        focus => format!("{ask} The person also said: {focus}"),
    }
}

fn session_catalogue() -> Vec<Command> {
    vec![
        Command::said_taking(
            "hooks",
            "[list|paths|show <id>|test <id>]".into(),
            t(Msg::HooksTitle),
        )
        .with_category(Category::Extension),
        Command::said_taking(
            "followup",
            "[set <prompt>|show|clear]".into(),
            t(Msg::FollowUpAbout),
        )
        .with_category(Category::Task),
        Command::said_taking("queue", "<message>".into(), t(Msg::CmdAboutQueue))
            .with_category(Category::Task),
        Command::said_taking("spec", "[list|pin|unpin]".into(), t(Msg::SpecTitle))
            .with_category(Category::Task),
        Command::said_taking("patch", t(Msg::CmdTakesPath), t(Msg::CmdAboutPatch))
            .with_category(Category::Code),
        Command::said("compact", t(Msg::CmdAboutCompact)).with_category(Category::Session),
        Command::said("cancel-all", t(Msg::CmdAboutCancelAll)).with_category(Category::Session),
        Command::said_taking(
            "context",
            "[prompt|persona]".into(),
            t(Msg::CmdAboutContext),
        )
        .with_category(Category::Session),
        Command::said("agents", t(Msg::CmdAboutAgents))
            .with_aliases(&["subagents"])
            .with_category(Category::Session),
        Command::said("transcript", t(Msg::CmdAboutTranscript)).with_category(Category::Session),
        Command::said("clear", t(Msg::CmdAboutClear)).with_category(Category::Session),
        // `/session` is the same fresh start, named the way the reference does,
        // with `/new` as its memorable alias — one row, not two.
        Command::said_taking("btw", t(Msg::CmdTakesBtw), t(Msg::CmdAboutBtw))
            .with_aliases(&["side"])
            .with_category(Category::Session),
        Command::said("fork", t(Msg::CmdAboutFork)).with_category(Category::Session),
        Command::said("session", t(Msg::CmdAboutSession))
            .with_aliases(&["new"])
            .with_category(Category::Session),
        Command::said_taking("resume", t(Msg::CmdTakesSessionId), t(Msg::CmdAboutResume))
            .with_category(Category::Session),
        // One command for everything about background sessions: bare, it moves
        // this one there; with words, those words are a task for a new one; and
        // `list` / `<N>` / `drop <N>` look at, switch to and drop them. `/bg` is
        // the short name people type.
        Command::said_taking("background", t(Msg::CmdTakesBg), t(Msg::CmdAboutBg))
            .with_aliases(&["bg"])
            .with_category(Category::Session),
        // The shell commands still running — NOT the sessions above. `/bg` is a
        // conversation out of view; `/work` is a command still going, and the
        // two are different enough that one name would hide the other.
        Command::said_taking("work", t(Msg::CmdTakesWork), t(Msg::CmdAboutWork))
            .with_category(Category::Task),
        // A review runs in a session of its own by default — the reviewer is a
        // whole runtime, and a review takes minutes the person's conversation is
        // not a place to wait them out in. Same road as `/background`, with the
        // task filled in.
        //
        // `requiring`: taking the row stops on the line so the scope can be
        // typed. The bare form is worth having — it means the working tree — but
        // it is not worth *firing on the pick*: somebody who opened the menu and
        // took this row is about to say which changes. Enter without an argument
        // runs the default, which is what the row would have started anyway.
        Command::said_taking("review", t(Msg::CmdTakesReview), t(Msg::CmdAboutReview))
            .requiring()
            .with_category(Category::Code),
        // A closed set of levels, so the menu offers them inline (one row each,
        // marked with the one in force) rather than a modal — the same way `/`
        // shows the commands themselves.
        Command::said("effort", t(Msg::CmdAboutEffort))
            .selecting(effort_options())
            .with_category(Category::Config),
        Command::said_taking("undo", t(Msg::CmdTakesTurn), t(Msg::CmdAboutUndo))
            .with_category(Category::Session),
        Command::said_taking("rewind", t(Msg::CmdTakesTurnScope), t(Msg::CmdAboutRewind))
            .with_category(Category::Session),
        Command::said_taking("model", t(Msg::CmdTakesModelId), t(Msg::CmdAboutModel))
            .with_category(Category::Config),
        Command::said("autonomy", t(Msg::CmdAboutAutonomy)).with_category(Category::Task),
        Command::said_taking("rename", t(Msg::CmdTakesName), t(Msg::CmdAboutRename))
            .requiring()
            .with_category(Category::Session),
        Command::said("retitle", t(Msg::CmdAboutRetitle)).with_category(Category::Session),
        Command::said_taking("diff", t(Msg::CmdTakesFile), t(Msg::CmdAboutDiff))
            .with_category(Category::Code),
        Command::said_taking("mode", "[plan|ask|edits|auto]".into(), t(Msg::CmdAboutMode))
            .with_category(Category::Mode),
        Command::said_taking("cd", t(Msg::CmdTakesDirectory), t(Msg::CmdAboutCd))
            .with_category(Category::Session),
        // The three modes people reach for by name. `/mode` is the one
        // implementation; these are the words tuix taught everyone to type.
        Command::said("plan", t(Msg::CmdAboutPlan)).with_category(Category::Mode),
        Command::said("build", t(Msg::CmdAboutBuild)).with_category(Category::Mode),
        Command::said("auto", t(Msg::CmdAboutAuto)).with_category(Category::Mode),
        Command::said("status", t(Msg::CmdAboutStatus)).with_category(Category::Info),
        Command::said("cost", t(Msg::CmdAboutCost)).with_category(Category::Info),
        Command::said("usage", t(Msg::CmdAboutUsage)).with_category(Category::Info),
        Command::said_taking("mcp", t(Msg::CmdTakesMcp), t(Msg::CmdAboutMcp))
            .with_category(Category::Extension),
        Command::said_taking("browser", t(Msg::CmdTakesBrowser), t(Msg::CmdAboutBrowser))
            .with_category(Category::Extension)
            .selecting(
                [
                    ("status", Msg::BrowserStatusAbout),
                    ("doctor", Msg::BrowserDoctorAbout),
                    ("enable", Msg::BrowserEnableAbout),
                    ("disable", Msg::BrowserDisableAbout),
                    ("reload", Msg::BrowserReloadAbout),
                    ("help", Msg::BrowserHelpAbout),
                ]
                .into_iter()
                .map(|(value, about)| CommandOption::new(value, t(about)))
                .collect(),
            ),
        Command::said("language", t(Msg::CmdAboutLanguage))
            .selecting(language_options())
            .with_category(Category::Config),
        Command::said("reload", t(Msg::CmdAboutReload)).with_category(Category::Config),
        Command::said("logout", t(Msg::CmdAboutLogout)).with_category(Category::Config),
        Command::said("login", t(Msg::CmdAboutLogin)).with_category(Category::Config),
        Command::said("whoami", t(Msg::CmdAboutWhoami)).with_category(Category::Info),
        Command::said_taking("think", "[on|off]".into(), t(Msg::CmdAboutThink))
            .with_category(Category::Config),
    ]
}

/// A host's refusal, in words a person can act on.
///
/// `pub(crate)` because a host command is not only a command's business: the
/// settings seam hands one to the runtime after writing a file, and its failure
/// has to read the same as every other host failure. One renderer, so one error
/// does not get two wordings depending on which path it came back along.
/// The word for what happened to a file, and whether it is staged.
///
/// A pure function so the listing's wording can be judged without a host, a
/// repository or a session — and so the two facts are joined in exactly one
/// place. Staged **and** modified since is its own word, because a commit made
/// from that state takes something other than what is on screen, and that is
/// the single most expensive thing this listing can fail to say.
/// The one letter `git status` would put in front of the file — the classic
/// screen's `/diff` list leads each row with it.
fn change_letter(change: atomcode_host_api::FileChange) -> &'static str {
    use atomcode_host_api::FileChange as C;
    match change {
        C::Added => "A",
        C::Deleted => "D",
        C::Renamed => "R",
        C::Copied => "C",
        C::Untracked => "?",
        C::Conflicted => "U",
        C::Modified | C::Other => "M",
    }
}

fn change_word(change: atomcode_host_api::FileChange, staged: bool) -> Msg<'static> {
    use atomcode_host_api::FileChange as C;
    match (change, staged) {
        (C::Untracked, _) => Msg::DiffUntracked,
        (C::Conflicted, _) => Msg::DiffConflicted,
        (C::Added, true) => Msg::DiffAddedStaged,
        (C::Added, false) => Msg::DiffAdded,
        (C::Deleted, true) => Msg::DiffDeletedStaged,
        (C::Deleted, false) => Msg::DiffDeleted,
        (C::Renamed, _) | (C::Copied, _) => Msg::DiffRenamed,
        (C::Modified, true) => Msg::DiffModifiedStaged,
        (C::Modified, false) | (C::Other, _) => Msg::DiffModified,
    }
}

/// 一份按模型分开的 token 账单。
///
/// 每个模型一段,归不了属的单列在最后 —— 推给任一个模型都是编的。
/// 命中缓存那一项是 `prompt` 的子集而不是另一笔,所以它后面跟一个比例
/// —— 一个裸数字读起来像“又花了这么多”。
fn cost_report(models: &[atomcode_host_api::ModelCost], unattributed: u64) -> String {
    if models.is_empty() && unattributed == 0 {
        return t(Msg::CostNothingYet).into_owned();
    }
    let mut out: Vec<String> = models
        .iter()
        .map(|m| {
            let rate = match m.prompt {
                0 => 0,
                prompt => m.cached.saturating_mul(100) / prompt,
            };
            format!(
                "{} · {}
{}",
                m.account,
                m.model,
                t(Msg::CostTokens {
                    prompt: m.prompt,
                    completion: m.completion,
                    cached: m.cached,
                    rate,
                    total: m.prompt.saturating_add(m.completion),
                })
            )
        })
        .collect();
    if unattributed > 0 {
        out.push(
            t(Msg::CostUnattributed {
                tokens: unattributed,
            })
            .into_owned(),
        );
    }
    out.join(
        "

",
    )
}

pub fn refusal_words(error: &atomcode_kernel::event::CommandError) -> String {
    use atomcode_kernel::event::CommandError as E;
    match error {
        E::StaleQuestion => t(Msg::RefusedStaleQuestion).into_owned(),
        E::NotRunning => t(Msg::RefusedNotRunning).into_owned(),
        E::Unavailable => t(Msg::RefusedUnavailable).into_owned(),
        E::Busy { reason } => t(Msg::HostBusy { reason }).into_owned(),
        E::NotFound => t(Msg::HostNotFound).into_owned(),
        _ => t(Msg::RefusedUnsupported).into_owned(),
    }
}

/// A refusal, in the words of this screen.
///
/// This used to be `format!("{error:?}")`, so the row read
/// `没有送达:Unavailable` — an enum's Debug form, an English word on a Chinese
/// screen, and nothing about what to do next. `Busy` was worse: it printed the
/// whole struct.
///
/// The host's own words (say, 「登录过期了」) take another event — they are more
/// specific than this classification, which folds several reasons into
/// `Unavailable`.
///
/// **Which of `t` and `t_verbatim` a branch uses depends on the value, not
/// on the branch.** `t` fills the build's own placeholders — `{user_dir}`
/// and the like — so it is right for a sentence the build wrote and for
/// values the build made up (`Busy`'s reason is this build's own wording).
/// A Debug form the build derives itself counts as the build's own too
/// (`{reason:?}`, `{other:?}`): it is our rendering of a value, not
/// somebody's text, so the placeholders in it are ours to fill.
/// `t_verbatim` leaves them alone, so it is right for text that came from
/// outside: a job id, a session id, a command, a title somebody typed. An id
/// that came back with `{user_dir}` filled in would be one the screen had
/// renamed.
pub(crate) fn refusal(error: HostError) -> String {
    match error {
        HostError::Busy { reason } => t(Msg::HostBusy { reason: &reason }).into_owned(),
        HostError::NotFound => t(Msg::HostNotFound).into_owned(),
        HostError::SessionInUse { id } => t_verbatim(Msg::HostSessionInUse {
            // **The same fence the branch below uses.** A session id is
            // foreign text too: both layers, so it cannot carry a line
            // break into a row of its own.
            id: &crate::text::one_line(&crate::text::for_buffer(&id)),
        })
        .into_owned(),
        HostError::Unavailable => t(Msg::HostUnavailable).into_owned(),
        HostError::Stale { .. } => t(Msg::HostStale).into_owned(),
        HostError::RewindConfirmationExpired => t(Msg::RewindConfirmationExpired).into_owned(),
        HostError::UndoOutOfRange { .. } | HostError::RewindPointNotFound { .. } => {
            t(Msg::HostNoTurnToGoBackTo).into_owned()
        }
        HostError::ProviderUnavailable { reason } => no_model(reason),
        HostError::Failed { message }
        | HostError::InvalidWorkingDirectory { message }
        | HostError::CodeRewindUnavailable { message } => message,
        HostError::BackgroundJobKept { job_id } => t_verbatim(Msg::WorkKept {
            // **The same fence the success branch uses.** An id is foreign
            // text like any other: it goes through both layers, so a job id
            // cannot carry a line break into a row of its own.
            job_id: &crate::text::one_line(&crate::text::for_buffer(&job_id)),
        })
        .into_owned(),
        other => {
            tracing::warn!(?other, "the host refused without words for it");
            t(Msg::HostUnavailable).into_owned()
        }
    }
}

/// Why there is no model to talk to, and how to get one.
pub fn no_model(reason: atomcode_host_api::ProviderUnavailableReason) -> String {
    use atomcode_host_api::ProviderUnavailableReason as Reason;
    t(match reason {
        Reason::NotConfigured => Msg::NoProviderConfigured,
        Reason::AuthenticationRequired => Msg::LoginExpired,
        Reason::UnsupportedBuild => Msg::ProviderUnsupportedByBuild,
        _ => Msg::NoProviderConfigured,
    })
    .into_owned()
}

#[async_trait]
impl CommandSet for SessionCommands {
    fn id(&self) -> &'static str {
        "cmd-session"
    }
    fn commands(&self) -> Vec<Command> {
        session_catalogue()
    }
    /// `/review` is claimed from the agent's own catalog, which defines the same
    /// name for its inline reviewer (`atomcode-harness`'s `ReviewCommand`,
    /// `CommandTarget::Session`). This screen's `/review` is the one that runs
    /// the review in a session of its own, and two sets defining one name is an
    /// error rather than a silent winner — so the claim is written down, the way
    /// `SetupCommands` claims `/setup`.
    fn overrides(&self) -> Vec<&'static str> {
        vec!["review", "spec"]
    }
    /// What `/agents` dispatches when a row is picked. Not listed: nobody types
    /// it, and a session id in the menu would be noise (`CommandSet::hidden`).
    fn hidden(&self) -> Vec<Command> {
        vec![Command::said_taking(
            "look",
            t(Msg::CmdTakesSessionIdRequired),
            t(Msg::CmdAboutLook),
        )]
    }
    async fn run(&self, name: &str, args: &str, ctx: &Context) -> Outcome {
        let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
            return Outcome::Refused(t(Msg::NoAgent).into_owned());
        };
        // Asking is all a command may do here: which session is on screen is
        // screen state, and the loop writes it (`Action::LookAt`).
        if name == "look" {
            let session = args.trim();
            if session.is_empty() {
                return Outcome::Refused(t(Msg::LookWhichSession).into_owned());
            }
            return Outcome::Do(Action::LookAt(session.to_string()));
        }
        let control = client.control();
        // What host control acts on is the session this screen follows, whoever
        // is on screen.
        let root = client.root();
        let host = |control: Option<std::sync::Arc<dyn atomcode_host_api::HostControl>>| {
            control.ok_or_else(|| Outcome::Refused(t(Msg::NoHost).into_owned()))
        };
        // A command that replaces the conversation (a new session, another
        // directory, a reload) or rewinds it, typed while the lead's turn runs.
        // The runtime refuses it until the turn is over, and its own word for
        // that is "busy" — which says neither why nor what to
        // do. Said here instead, before anything is asked: wait for the turn, or
        // stop it with Esc.
        let waits_for_the_turn = |command: &str| {
            (!client.root_settled())
                .then(|| Outcome::Refused(t(Msg::WaitsForTheTurn { command }).into_owned()))
        };
        match name {
            "hooks" => {
                if client.session() != root {
                    return Outcome::Refused(t(Msg::FollowUpLeadOnly).into_owned());
                }
                let control = match host(control) {
                    Ok(c) => c,
                    Err(e) => return e,
                };
                let value = match control
                    .call(HostCommand::Hooks {
                        session: root.clone(),
                        args: args.into(),
                    })
                    .await
                {
                    Ok(HostReply::Hooks { value }) => value,
                    Ok(other) => {
                        return Outcome::Refused(
                            pt(PMsg::TuiUnexpectedHostReply {
                                value: &format!("{:?}", other),
                            })
                            .into_owned(),
                        )
                    }
                    Err(e) => return Outcome::Refused(refusal(e)),
                };
                if client.root() != root || client.session() != root {
                    return Outcome::Refused(t(Msg::HooksChanged).into_owned());
                }
                if args.trim() == "paths" || value.get("result").is_some() {
                    let text = if let Some(result) = value.get("result") {
                        let status = if result["completed"].as_bool() == Some(true) {
                            format!("{} {}", t(Msg::HooksExit), result["exit_code"])
                        } else {
                            t(Msg::HooksIncomplete).into_owned()
                        };
                        format!(
                            "{status}\n\nstdout\n{}\n\nstderr\n{}",
                            result["stdout"].as_str().unwrap_or(""),
                            result["stderr"].as_str().unwrap_or("")
                        )
                    } else {
                        serde_json::to_string_pretty(&serde_json::json!({"cwd":value["cwd"],"files":value["files"],"plugins":value["plugins"]})).unwrap_or_default()
                    };
                    return Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::read(
                        crate::sheet::Read::file(
                            "hooks",
                            vec![crate::sheet::Piece::new(
                                t(Msg::HooksTitle),
                                crate::sheet::Tone::Plain,
                            )],
                            &text,
                        ),
                    )));
                }
                let preview = |value: &serde_json::Value| -> Vec<String> {
                    serde_json::to_string_pretty(value)
                        .unwrap_or_default()
                        .lines()
                        .map(str::to_owned)
                        .collect()
                };
                let mut rows = Vec::new();
                if let Some(item) = value.get("item") {
                    if item["testable"].as_bool() == Some(true) {
                        rows.push(
                            crate::sheet::Row::new(
                                format!("/hooks test {}", item["id"].as_str().unwrap_or("")),
                                t(Msg::HooksTest),
                            )
                            .preview(
                                std::iter::once(t(Msg::HooksNote).into_owned())
                                    .chain(preview(item))
                                    .collect(),
                            ),
                        );
                    }
                    rows.push(
                        crate::sheet::Row::new("/hooks", t(Msg::HooksBack)).preview(preview(item)),
                    );
                } else {
                    rows.push(
                        crate::sheet::Row::new("/hooks paths", t(Msg::HooksPaths)).preview(preview(&serde_json::json!({"files":value["files"],"plugins":value["plugins"]}))),
                    );
                    if let Some(items) = value["items"].as_array() {
                        for item in items {
                            rows.push(
                                crate::sheet::Row::new(
                                    format!("/hooks show {}", item["id"].as_str().unwrap_or("")),
                                    format!(
                                        "{} · {}",
                                        item["event"].as_str().unwrap_or(""),
                                        item["name"].as_str().unwrap_or("")
                                    ),
                                )
                                .about(format!(
                                    "{} · {}",
                                    item["scope"].as_str().unwrap_or(""),
                                    item["command"].as_str().unwrap_or("")
                                ))
                                .preview(preview(item)),
                            );
                        }
                    }
                }
                Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                    crate::sheet::List::new("hooks", t(Msg::HooksTitle), rows).summary(vec![
                        crate::sheet::Piece::new(t(Msg::HooksNote), crate::sheet::Tone::Plain),
                    ]),
                )))
            }
            "queue" => Outcome::Do(Action::QueueAfterTurn(args.to_string())),
            "followup" => {
                if client.session() != root {
                    return Outcome::Refused(t(Msg::FollowUpLeadOnly).into_owned());
                }
                let control = match host(control) {
                    Ok(c) => c,
                    Err(e) => return e,
                };
                match control
                    .call(HostCommand::FollowUp {
                        session: root,
                        args: args.into(),
                    })
                    .await
                {
                    Ok(HostReply::FollowUp { value }) => {
                        if args.trim().starts_with("history") {
                            return Outcome::Said(
                                value
                                    .get("prompt")
                                    .and_then(serde_json::Value::as_str)
                                    .unwrap_or("")
                                    .into(),
                            );
                        }
                        if let Some(id) = value
                            .get("execution_id")
                            .and_then(serde_json::Value::as_str)
                        {
                            let spec = serde_json::to_string_pretty(&value["new_session"])
                                .unwrap_or_default();
                            return Outcome::Said(
                                t(Msg::FollowUpNew { id, spec: &spec }).into_owned(),
                            );
                        }
                        if let Some(prompt) =
                            value.get("prompt").and_then(serde_json::Value::as_str)
                        {
                            Outcome::Said(t(Msg::FollowUpPending { prompt }).into_owned())
                        } else {
                            Outcome::Said(
                                t(if args.trim() == "clear" {
                                    Msg::FollowUpCleared
                                } else {
                                    Msg::FollowUpNone
                                })
                                .into_owned(),
                            )
                        }
                    }
                    Ok(other) => Outcome::Refused(
                        pt(PMsg::TuiUnexpectedHostReply {
                            value: &format!("{:?}", other),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "spec" => {
                if client.session() != root {
                    return Outcome::Refused(t(Msg::SpecLeadOnly).into_owned());
                }
                let control = match host(control) {
                    Ok(c) => c,
                    Err(e) => return e,
                };
                let args = args.trim();
                let (verb, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
                let pick_mode = matches!(verb, "pin" | "unpin") && rest.trim().is_empty();
                let request = if args.is_empty() || pick_mode {
                    "list"
                } else {
                    args
                };
                let value = match control
                    .call(HostCommand::TaskSpecs {
                        session: root.clone(),
                        args: request.into(),
                    })
                    .await
                {
                    Ok(HostReply::TaskSpecs { value }) => value,
                    Ok(_) => return Outcome::Refused(t(Msg::RefusedUnsupported).into_owned()),
                    Err(e) => return Outcome::Refused(refusal(e)),
                };
                if client.root() != root || client.session() != root {
                    return Outcome::Refused(t(Msg::SpecChanged).into_owned());
                }
                if let Some(items) = value["items"].as_array() {
                    let mut rows = Vec::new();
                    for item in items {
                        let Some(seq) = item["seq"].as_u64() else {
                            continue;
                        };
                        let pinned = item["pinned"].as_bool().unwrap_or(false);
                        if pick_mode && ((verb == "pin" && pinned) || (verb == "unpin" && !pinned))
                        {
                            continue;
                        }
                        rows.push(
                            crate::sheet::Row::new(
                                format!("/spec show {seq}"),
                                item["preview"].as_str().unwrap_or("").replace('\n', " "),
                            )
                            .marked(pinned)
                            .about(
                                pt(PMsg::TuiSpecLine {
                                    seq: &seq.to_string(),
                                    bytes: &item["bytes"].to_string(),
                                    note: &item["at"]
                                        .as_u64()
                                        .and_then(|at| {
                                            chrono::DateTime::from_timestamp_millis(at as i64)
                                        })
                                        .map(|at| {
                                            at.with_timezone(&chrono::Local)
                                                .format("%m-%d %H:%M")
                                                .to_string()
                                        })
                                        .unwrap_or_default(),
                                })
                                .into_owned(),
                            )
                            .preview(vec![item["preview"].as_str().unwrap_or("").into()]),
                        );
                    }
                    if let Some(before) = value["next_before"]
                        .as_u64()
                        .filter(|_| !(pick_mode && verb == "unpin"))
                    {
                        rows.push(crate::sheet::Row::new(
                            format!("/spec list {before}"),
                            t(Msg::SpecOlder).into_owned(),
                        ));
                    }
                    return Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                        crate::sheet::List::new(
                            "spec",
                            pt(PMsg::TuiSpecBudget {
                                title: &t(Msg::SpecTitle),
                                used: &value["pinned_bytes"].to_string(),
                                budget: &value["budget_bytes"].to_string(),
                            })
                            .into_owned(),
                            rows,
                        ),
                    )));
                }
                if let Some(text) = value["text"].as_str() {
                    let pinned = value["pinned"].as_bool().unwrap_or(false);
                    let seq = value["seq"].as_u64().unwrap_or(0);
                    let mut read = crate::sheet::Read::file(
                        "spec",
                        vec![crate::sheet::Piece::new(
                            pt(PMsg::TuiSpecLine {
                                seq: &seq.to_string(),
                                bytes: &value["bytes"].to_string(),
                                note: &t(Msg::SpecReview),
                            })
                            .into_owned(),
                            crate::sheet::Tone::Plain,
                        )],
                        text,
                    );
                    read.action = Some((
                        t(if pinned { Msg::SpecUnpin } else { Msg::SpecPin }).into_owned(),
                        format!("/spec {} {}", if pinned { "unpin" } else { "pin" }, seq),
                    ));
                    return Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::read(read)));
                }
                self.run("spec", "list", ctx).await
            }
            "patch" => {
                if client.session() != root {
                    return Outcome::Refused(t(Msg::PatchLeadOnly).into_owned());
                }
                if let Some(refusal) = waits_for_the_turn("patch") {
                    return refusal;
                }
                if args.trim().is_empty() {
                    return Outcome::Refused("/patch <file.patch>".into());
                }
                let typed = args.trim();
                let quote = ['"', '\'']
                    .into_iter()
                    .find(|quote| typed.starts_with(*quote));
                let typed = if let Some(quote) = quote {
                    match typed
                        .strip_prefix(quote)
                        .and_then(|rest| rest.strip_suffix(quote))
                    {
                        Some(path) => path,
                        None => return Outcome::Refused("/patch <file.patch>".into()),
                    }
                } else {
                    typed
                };
                let full = match session_path(&client, typed).await {
                    Ok(path) => path,
                    Err(why) => return why,
                };
                if !tokio::fs::metadata(&full)
                    .await
                    .is_ok_and(|info| info.is_file())
                {
                    return Outcome::Refused(
                        pt(PMsg::TuiExpectedReadableRegularFile {
                            full: &full.display().to_string(),
                        })
                        .into_owned(),
                    );
                }
                let bytes = match tokio::fs::File::open(&full).await {
                    Ok(file) => {
                        use tokio::io::AsyncReadExt;
                        let mut bytes = Vec::new();
                        match file.take(8 * 1024 * 1024 + 1).read_to_end(&mut bytes).await {
                            Ok(_) if bytes.len() <= 8 * 1024 * 1024 => bytes,
                            Ok(_) => return Outcome::Refused(t(Msg::PatchTooLarge).into_owned()),
                            Err(error) => return Outcome::Refused(error.to_string()),
                        }
                    }
                    Err(error) => return Outcome::Refused(error.to_string()),
                };
                let control = match host(control) {
                    Ok(control) => control,
                    Err(why) => return why,
                };
                match control
                    .call(HostCommand::ImportPatch {
                        session: root.clone(),
                        bytes,
                    })
                    .await
                {
                    Ok(HostReply::PatchImported { reference }) => {
                        if client.root() != root || client.session() != root {
                            return Outcome::Refused(t(Msg::PatchContextChanged).into_owned());
                        }
                        Outcome::Do(Action::Paste(format!(
                            "{}\n{}",
                            t(Msg::PatchReady),
                            reference
                        )))
                    }
                    Ok(_) => Outcome::Refused(t(Msg::RefusedUnsupported).into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "cancel-all" => {
                let members = client.cancel_all();
                Outcome::Said(
                    if members == 0 {
                        t(Msg::CancelledTurn)
                    } else {
                        t(Msg::CancelledTurnAndMembers { members })
                    }
                    .into_owned(),
                )
            }
            "compact" => {
                if !client.described().is_some_and(|d| d.compaction) {
                    return Outcome::Refused(t(Msg::NoCompaction).into_owned());
                }
                // Over the handle, so it waits behind a running turn like every
                // other driver's `/compact`. The outcome comes back as an event
                // and is said then; saying "done" here would be saying it
                // before it is true.
                let focus = args.trim();
                // Running, it waits for the turn: say so, or the command reads as
                // ignored until the turn ends and the compaction appears. A team
                // member's does not wait: a busy member refuses, in its own words.
                let queued = client.session() == client.root() && !client.root_settled();
                client.compact((!focus.is_empty()).then(|| focus.to_string()));
                if queued {
                    Outcome::Said(t(Msg::CompactAfterTurn).into_owned())
                } else {
                    Outcome::Quiet
                }
            }
            "context" => {
                // `/context prompt`:这个会话到底跑在哪份系统提示词上。人想看
                // 它的那一刻很具体 —— agent 表现得像是被告知了一件谁也不记得
                // 告诉过它的事,而那份提示词是挂着的各行各写一段拼出来的,
                // 没有任何一处能读到全文。
                if matches!(args.trim(), "prompt" | "persona") {
                    let control = match host(control) {
                        Ok(control) => control,
                        Err(refusal) => return refusal,
                    };
                    return match control
                        .call(HostCommand::Context {
                            session: root,
                            prompt: true,
                        })
                        .await
                    {
                        Ok(HostReply::Context {
                            persona: Some(persona),
                            ..
                        }) if args.trim() == "persona" => {
                            let source = match persona.source.as_str() {
                                "builtin" => t(Msg::PersonaBuiltin),
                                "config" => t(Msg::PersonaConfig),
                                "explicit" => t(Msg::PersonaExplicit),
                                _ => t(Msg::PersonaHost),
                            };
                            let appended = match persona.appended {
                                Some(true) => t(Msg::PersonaAppended),
                                Some(false) => t(Msg::PersonaNotAppended),
                                None => t(Msg::PersonaAppendUnknown),
                            };
                            Outcome::Said(format!("{} · {}\n\n{}", source, appended, persona.text))
                        }
                        Ok(HostReply::Context { .. }) if args.trim() == "persona" => {
                            Outcome::Said(t(Msg::PersonaUnavailable).into_owned())
                        }
                        Ok(HostReply::Context {
                            system_prompt: Some(prompt),
                            ..
                        }) if !prompt.trim().is_empty() => Outcome::Said(prompt),
                        // 宿主答了,只是没有提示词可说 —— 不是错误。
                        Ok(HostReply::Context { .. }) => {
                            Outcome::Said(t(Msg::ContextNoPrompt).into_owned())
                        }
                        Ok(other) => Outcome::Refused(
                            t(Msg::HostSaidSomethingElse {
                                reply: &format!("{other:?}"),
                            })
                            .into_owned(),
                        ),
                        Err(error) => Outcome::Refused(refusal(error)),
                    };
                }
                let (turn, messages, facts) = client.with_events(|events| {
                    let turn = events
                        .iter()
                        .filter_map(|logged| match logged.event {
                            SessionEvent::TurnStart { turn } => Some(turn),
                            _ => None,
                        })
                        .max()
                        .unwrap_or(0);
                    (turn, derive_messages(events).len(), events.len())
                });
                let mut said = t(Msg::ContextCounts {
                    turn,
                    messages,
                    facts,
                })
                .into_owned();
                // What the screen counted is not the budget: the host packs a
                // system prompt, instructions and tool definitions nobody here
                // ever saw. Ask it, and say both — the counts answer "what is
                // in this conversation", the budget answers "how much room is
                // left", and a person asking `/context` wants the second.
                if let Some(control) = control {
                    if let Ok(HostReply::Context {
                        window,
                        used,
                        model,
                        ..
                    }) = control
                        .call(HostCommand::Context {
                            session: root,
                            prompt: false,
                        })
                        .await
                    {
                        if window > 0 {
                            said.push_str(&format!(
                                "\n{used} / {window} tokens · {:.0}% · {model}",
                                used as f32 / window as f32 * 100.0
                            ));
                        }
                    }
                }
                Outcome::Said(said)
            }
            "transcript" => {
                let text = client.with_events(|events| {
                    derive_messages(events)
                        .iter()
                        .map(|m| format!("{:?}: {}", m.role, first_line(&m.text)))
                        .collect::<Vec<_>>()
                        .join("\n")
                });
                Outcome::Said(if text.is_empty() {
                    t(Msg::NothingSaidYet).into_owned()
                } else {
                    text
                })
            }
            // The switch itself is not done here: the host announces the new
            // session, and the screen moves to it on that — the same way it
            // moves when something else replaced the session.
            //
            // `/clear` is this and not "empty the composer", which is what it
            // used to say. Emptying the line is a fact about the composer that
            // is already false by the time a command runs — `submit` clears the
            // field before it dispatches, so the old arm cleared nothing. What
            // people expect from the word (`/clear`, `/session` and Claude
            // Code's own) is a conversation that starts over, which is what the
            // host does here; ctrl-u is the gesture for the line.
            "clear" | "session" => {
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                if let Some(refused) = waits_for_the_turn(name) {
                    return refused;
                }
                match control
                    .call(HostCommand::NewSession {
                        session: root.clone(),
                    })
                    .await
                {
                    Ok(_) => Outcome::Quiet,
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // The sessions kept running out of view
            // (`docs/plans/2026-09-25-bg-design.md`). Everything here is a host
            // command; the panel is only how the answer is drawn.
            "background" => {
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                background_command(&control, &root, args.trim()).await
            }
            // The shell commands still running — NOT the sessions above. `/bg`
            // is a conversation out of view; `/work` is a command still going.
            "work" => {
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                work_command(&control, args.trim()).await
            }
            // A review of the current changes, in a session of its own: the
            // reviewer works while this conversation keeps going, and its answer
            // is read in `/bg` (or brought forward with `/bg <N>`). Same call as
            // `/background`, with the task filled in — including the working
            // directory, which the host takes from the foreground session.
            "review" => {
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                // 范围按工具自己的词汇交给宿主 —— 量文件数要用它:`working_tree`
                // 就是"没给参数"的那一个。
                let (_, scope, _) = review_scope(args.trim());
                let scope = if scope.is_empty() {
                    "working_tree"
                } else {
                    scope
                };
                start_background(
                    &control,
                    Some((&review_what(args.trim()), scope)),
                    &review_prompt(args.trim()),
                )
                .await
            }
            // Who has been on this team, and the way to look at any of them.
            //
            // The team strip draws what is running now, so a stopped member has
            // no row there — but its log is kept, and `docs/adr/0023` §5 wants
            // it readable. This is that way in: the lead first, then every
            // member this screen has heard of, stopped ones included. The pick
            // is an [`Action::LookAt`] rather than a switch done here, because
            // which session is on screen is screen state (`docs/adr/0021`).
            "agents" => {
                let Some(roster) = ctx.service::<crate::plugin::TeamRosterSvc>() else {
                    return Outcome::Refused(t(Msg::NoRoster).into_owned());
                };
                let mut rows: Vec<crate::sheet::Row> = Vec::new();
                if !root.is_empty() {
                    rows.push(
                        crate::sheet::Row::new(
                            format!("/look {root}"),
                            t(Msg::AgentsLead).into_owned(),
                        )
                        .about(root.clone()),
                    );
                }
                let members = roster.members();
                for (name, session, gone) in &members {
                    rows.push(
                        crate::sheet::Row::new(
                            format!("/look {session}"),
                            // Where it stands is part of what the row is: a
                            // stopped member's conversation is still there and
                            // is not something to talk to.
                            if *gone {
                                t(Msg::AgentsStopped { name }).into_owned()
                            } else {
                                name.clone()
                            },
                        )
                        .about(session.clone()),
                    );
                }
                // The host owns the retained logs. The picker takes only
                // names and ids, and /look replays the selected session.
                if let Some(control) = control.filter(|_| !root.is_empty()) {
                    let reply = control
                        .call(HostCommand::ListTaskSessions {
                            session: root.clone(),
                        })
                        .await;
                    if client.root() != root {
                        return Outcome::Quiet;
                    }
                    match reply {
                        Ok(HostReply::TaskSessions { sessions }) => {
                            for child in sessions {
                                if members.iter().any(|(_, session, _)| session == &child.id) {
                                    continue;
                                }
                                let label = child.label.as_deref().unwrap_or(&child.id);
                                rows.push(
                                    crate::sheet::Row::new(
                                        format!("/look {}", child.id),
                                        t(Msg::AgentsTaskChild { label }).into_owned(),
                                    )
                                    .about(child.id),
                                );
                            }
                        }
                        Ok(_) => return Outcome::Refused(t(Msg::NoHost).into_owned()),
                        Err(error) => return Outcome::Refused(refusal(error)),
                    }
                }
                if rows.is_empty() {
                    return Outcome::Said(t(Msg::AgentsNoneYet).into_owned());
                }
                Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                    crate::sheet::List::new("agents", t(Msg::AgentsPickerHint), rows),
                )))
            }
            "btw" => {
                if args.trim().is_empty() {
                    return Outcome::Refused(t(Msg::BtwUsage).into_owned());
                }
                if client.session() != root {
                    return Outcome::Refused(t(Msg::BtwLeadOnly).into_owned());
                }
                Outcome::Do(Action::SideQuestion {
                    session: root,
                    question: args.trim().to_owned(),
                })
            }
            "fork" => {
                if !args.trim().is_empty() {
                    return Outcome::Refused("Usage: /fork".into());
                }
                if client.session() != root {
                    return Outcome::Refused(t(Msg::ForkLeadOnly).into_owned());
                }
                if let Some(refused) = waits_for_the_turn(name) {
                    return refused;
                }
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                match control
                    .call(HostCommand::ForkSession {
                        session: root.clone(),
                    })
                    .await
                {
                    Ok(HostReply::DoneWithNote { note }) => Outcome::Said(note),
                    Ok(_) => Outcome::Quiet,
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "resume" => {
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                let target = args.trim();
                if target.is_empty() {
                    // **Where the session works, not where the process was
                    // started.** The list is scoped to a directory, and the
                    // two part company the moment anyone passes `--dir` or
                    // types `/cd` — after which this listed another project's
                    // sessions and called them this one's. Asked of the host,
                    // the way `/cd` asks.
                    let here = match working_dir(Some(control.clone()), client.root()).await {
                        Ok(here) => Some(here),
                        Err(error) => return Outcome::Refused(error),
                    };
                    return match load_resume_list(&*control, here, &client.session()).await {
                        Ok(view) => Outcome::Do(Action::OpenResume(view)),
                        Err(error) => Outcome::Refused(error),
                    };
                }
                // The terminal host can keep the running session in a background
                // slot. It owns admission, preparation and any refusal.
                let command = match target.strip_prefix("--all ") {
                    Some(id) => HostCommand::ResumeAcrossProjects {
                        session: root.clone(),
                        target: id.trim().into(),
                    },
                    None => HostCommand::Resume {
                        session: root.clone(),
                        target: target.into(),
                    },
                };
                match control.call(command).await {
                    Ok(HostReply::DoneWithNote { note }) => Outcome::Said(note),
                    Ok(_) => Outcome::Quiet,
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // A level is the session's, not the model route's, so this survives
            // a model switch. Whether a route can reason at all is the model's.
            "effort" => {
                // `auto` is how people (and the test plans) say "leave it to the
                // endpoint": the same as `default`.
                let wanted = match args.trim() {
                    "auto" => "default",
                    other => other,
                };
                // The levels THIS model takes, when it says: the same answer the
                // `/model` picker offers (`ModelRow::effort_pick`). A model that
                // declares nothing offers no switchable levels.
                // Offering every level regardless sent a `max` to a model that only
                // takes `low`/`medium`, and the endpoint refused the turn.
                let supported: Option<Vec<String>> = ctx
                    .service::<crate::plugin::ProvidersSvc>()
                    .and_then(|port| {
                        // The selection `/model` just chose first: `/model x high`
                        // lands here before the description of the new model has
                        // arrived, and judging `high` by the old model would refuse
                        // what the new one takes.
                        let live = client
                            .selection()
                            .or_else(|| client.described().and_then(|d| d.model));
                        port.rows()
                            .with_current(live.as_deref())
                            .live_row()
                            .map(|row| row.effort_pick().unwrap_or_default())
                    })
                    .map(|levels| levels.into_iter().filter(|l| l != "default").collect());
                // Embedders without a providers catalog may declare levels through
                // the live description; never fall back to the full vocabulary.
                let supported = supported.or_else(|| {
                    if ctx.service::<crate::plugin::ProvidersSvc>().is_some() {
                        None
                    } else {
                        client
                            .described()
                            .map(|description| description.effort_levels)
                    }
                });
                let all: Vec<&str> = atomcode_harness::REASONING_EFFORT_LEVELS.to_vec();
                let levels: Vec<&str> = match &supported {
                    Some(only) => all
                        .iter()
                        .copied()
                        .filter(|level| only.iter().any(|o| o == level))
                        .collect(),
                    None => Vec::new(),
                };
                // With nothing after it, the command reports rather than opens a
                // modal: the levels are offered inline in the slash menu (one row
                // each — see `effort_options`), so a bare `/effort` that reaches
                // here is the menu dismissed, and the honest answer is the level
                // in force and the closed set to type. A pick from the menu
                // arrives as `/effort <level>`, the branch below.
                if wanted.is_empty() {
                    let current = client
                        .described()
                        .and_then(|d| d.reasoning_effort)
                        .map(|level| level.as_str().to_string());
                    let now = current.as_deref().unwrap_or("default");
                    let mut offered = levels.clone();
                    offered.push("default");
                    return Outcome::Said(
                        t(Msg::EffortCurrent {
                            now,
                            levels: &offered.join(", "),
                        })
                        .into_owned(),
                    );
                }
                let level = if wanted == "default" {
                    None
                } else if levels.contains(&wanted) {
                    ReasoningEffort::from_config(Some(wanted))
                } else if all.contains(&wanted) {
                    // A real level, just not this model's.
                    return Outcome::Refused(
                        t(Msg::EffortNotForThisModel {
                            wanted,
                            levels: &levels.join(", "),
                        })
                        .into_owned(),
                    );
                } else {
                    return Outcome::Refused(
                        t(Msg::EffortUnknown {
                            wanted,
                            levels: &levels.join(", "),
                        })
                        .into_owned(),
                    );
                };
                let Some(control) = control else {
                    return Outcome::Refused(t(Msg::NoHost).into_owned());
                };
                match control
                    .call(HostCommand::SetReasoningEffort {
                        session: root.clone(),
                        level,
                    })
                    .await
                {
                    Ok(reply) => {
                        client.chose_effort(level);
                        let mut message = t(Msg::EffortSet { wanted }).into_owned();
                        if let HostReply::DoneWithNote { note } = reply {
                            message.push_str(&format!("\n{note}"));
                        }
                        Outcome::Said(message)
                    }
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // The conversation goes back; the words the person said go back to
            // where they type, to change and send again (`docs/adr/0024` §17).
            "undo" | "rewind" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                // Refused rather than queued: undone after the turn, "the last
                // turn" would be the one running now, not the one meant. And the
                // rewind panel is not put up only to say it cannot list turns.
                if let Some(refused) = waits_for_the_turn(name) {
                    return refused;
                }
                if client.session() != root {
                    return Outcome::Refused(t(Msg::UndoLeadOnly).into_owned());
                }
                let mut words = args.split_whitespace();
                let turn = match words.next().map(str::parse::<u64>) {
                    None => None,
                    Some(Ok(turn)) => Some(turn),
                    Some(Err(_)) => {
                        return Outcome::Refused(
                            t(Msg::NotATurnNumber { what: args.trim() }).into_owned(),
                        )
                    }
                };
                let based_on = client.root_high();
                let reply = if name == "undo" {
                    control
                        .call(HostCommand::Undo {
                            session: root,
                            turn,
                            based_on,
                        })
                        .await
                } else {
                    // With no turn: the panel, which is where choosing one
                    // belongs (`crate::rewind`). It used to be a modal picker
                    // here — a list you picked from once and lost — and the scope
                    // could only be said by typing it. The panel is the same
                    // gesture a double-tap on Esc makes, so there is one rewind
                    // on screen rather than two.
                    let Some(turn) = turn else {
                        return Outcome::Do(Action::ToggleRewind);
                    };
                    let scope_word = words.next();
                    let scope = match scope_word {
                        // Both spellings of each scope are taken, in either
                        // language: what a person typed last month must keep
                        // parsing after `/language`. The panel never dispatches
                        // a command at all — it carries a `Scope` — so this
                        // parser exists for what a person types, and only that.
                        // i18n-exempt: user-typed alias, not shown
                        None | Some("对话") | Some("conversation") => {
                            atomcode_kernel::session::RewindScope::Conversation
                        }
                        // i18n-exempt: user-typed alias, not shown
                        Some("代码") | Some("code") => {
                            atomcode_kernel::session::RewindScope::Code
                        }
                        // i18n-exempt: user-typed alias, not shown
                        Some("全部") | Some("both") => {
                            atomcode_kernel::session::RewindScope::Both
                        }
                        Some(other) => {
                            return Outcome::Refused(
                                t(Msg::RewindScopeUnknown { what: other }).into_owned(),
                            )
                        }
                    };
                    let astray = |what: &str| {
                        Outcome::Refused(
                            crate::i18n::t_verbatim(Msg::RewindTypedAstray { what }).into_owned(),
                        )
                    };
                    let confirming = match words.next() {
                        None => false,
                        // i18n-exempt: user-typed alias, not shown
                        Some("确认" | "confirm") => match words.next() {
                            None => true,
                            // Whatever it is, it may be the person thinking better of it.
                            Some(more) => return astray(more),
                        },
                        Some(other) => return astray(other),
                    };
                    // A typed confirmation without its matching preview must never
                    // turn into an ordinary, potentially immediate, rewind.
                    let listed = client.take_rewind_confirmation(&root, turn, scope);
                    let typed = format!("{turn} {}", scope_word.unwrap_or_default());
                    let typed = typed.trim();
                    // Names the line without the confirmation: typing the same one again
                    // would only be refused again.
                    let nothing_listed =
                        || Outcome::Refused(t(Msg::RewindNothingToConfirm { typed }).into_owned());
                    let agreed = if confirming {
                        let Some(seen) = listed else {
                            return nothing_listed();
                        };
                        Some(seen)
                    } else {
                        None
                    };
                    let reply = control
                        .call(HostCommand::Rewind {
                            session: root.clone(),
                            turn,
                            scope,
                            based_on,
                            agreed,
                        })
                        .await;
                    if let Err(HostError::RewindConfirmationExpired) = reply {
                        return nothing_listed();
                    }
                    if let Err(HostError::RewindTakesOtherEdits { files, seen }) = reply {
                        client.listed_rewind(crate::plugin::ListedRewind {
                            session: root,
                            turn,
                            scope,
                            seen,
                        });
                        return Outcome::Refused(crate::rewind::other_edits_said(
                            &files,
                            &t(Msg::RewindTypedConfirm { typed }),
                            confirming,
                        ));
                    }
                    reply
                };
                match reply {
                    Ok(HostReply::Undone {
                        prompt: Some(prompt),
                        ..
                    }) => Outcome::Do(Action::Paste(prompt)),
                    Ok(HostReply::Undone { restored_files, .. }) => Outcome::Said(
                        t(Msg::RewindRestored {
                            files: restored_files.len(),
                        })
                        .into_owned(),
                    ),
                    Ok(other) => Outcome::Refused(crate::rewind::failure(
                        &pt(PMsg::TuiUnexpectedRewindReply {
                            value: &format!("{:?}", other),
                        })
                        .into_owned(),
                    )),
                    Err(HostError::Failed { message }) => {
                        Outcome::Refused(crate::rewind::failure(&message))
                    }
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "model" => {
                // 尾巴上再跟一档强度,就是「换过去,并且按这一档想」。
                // 两件事必须是一条命令:挑强度那一层的收尾就落在这里,分两条
                // 派发的话第一条(换模型)会再把档位问一遍 —— 面板刚被那一挑
                // 关上就又弹回来,永远收不了尾。
                //
                // 只在尾巴确实是一档时才这么拆:模型 id 本身可以带空格。
                let levels = atomcode_harness::REASONING_EFFORT_LEVELS;
                let (wanted, level) = match args.trim().rsplit_once(char::is_whitespace) {
                    Some((head, tail)) if tail == "default" || levels.contains(&tail) => {
                        (head.trim(), Some(tail))
                    }
                    _ => (args.trim(), None),
                };
                // With no argument: open the providers panel on its model list —
                // one surface for switching and editing models, the same panel
                // `/provider` opens on its 账号 tab. It replaced a models-only
                // popup so switching and editing a model are never two places.
                if wanted.is_empty() {
                    return Outcome::Do(Action::OpenModels {
                        query: String::new(),
                    });
                }
                // 名字不必打全:只有一个对得上就是它;不止一个就把这几个列出来挑。
                // 一个都对不上,照原样交给宿主去说「没有配置」。
                let resolved = ctx
                    .service::<crate::plugin::ProvidersSvc>()
                    .map(|port| match port.rows().named(wanted) {
                        crate::providers::Named::One(row) if row.model != wanted => {
                            Ok(row.id.clone())
                        }
                        crate::providers::Named::Several => Err(()),
                        _ => Ok(wanted.to_string()),
                    });
                let wanted = match resolved {
                    Some(Err(())) => {
                        return Outcome::Do(Action::OpenModels {
                            query: wanted.to_string(),
                        })
                    }
                    Some(Ok(id)) => id,
                    None => wanted.to_string(),
                };
                let wanted = wanted.as_str();
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                let selection = ctx
                    .service::<crate::plugin::ProvidersSvc>()
                    .and_then(|port| {
                        let rows = port.rows();
                        if let Some(row) = rows.model(wanted) {
                            return Some(row.id.clone());
                        }
                        let mut hit = rows.models().iter().filter(|row| row.model == wanted);
                        let first = hit.next()?;
                        hit.next().is_none().then(|| first.id.clone())
                    });
                if let Some(level) = level {
                    let current = client.selection();
                    if current.as_deref() == Some(wanted)
                        || selection
                            .as_ref()
                            .is_some_and(|id| current.as_ref() == Some(id))
                    {
                        return self.run("effort", level, ctx).await;
                    }
                }
                // 换成了说哪个:网关给模型起了显示别名,提示就用别名 ——
                // 和选择器、状态栏同一口径;没别名的仍是原来的名字。
                let display = ctx
                    .service::<crate::plugin::ProvidersSvc>()
                    .and_then(|port| {
                        let rows = port.rows();
                        let row = rows
                            .model(wanted)
                            .or_else(|| rows.models().iter().find(|m| m.model == wanted));
                        row.and_then(|row| row.localized_alias().map(str::to_string))
                    })
                    .unwrap_or_else(|| wanted.to_string());
                let (model_line, note) = match control
                    .call(HostCommand::SwitchModel {
                        session: root,
                        model: wanted.to_string(),
                    })
                    .await
                {
                    // 宿主说换成了,但有话要说 —— 两句都要说:换确实成了,
                    // 而没存下来是重启之后才看得到的那一半。
                    Ok(HostReply::DoneWithNote { note }) => (
                        format!("{}\n{note}", t(Msg::ModelSet { wanted: &display })),
                        Some(note),
                    ),
                    Ok(_) => (t(Msg::ModelSet { wanted: &display }).into_owned(), None),
                    Err(error) => return Outcome::Refused(refusal(error)),
                };
                // An explicit choice: an add still on its way, claimed to take
                // the session to its model, now only saves.
                client.revoke_auto_use();
                client.chose_model(selection);
                client.refresh_model_selection(&client.root());
                // 带了档位:走 `/effort` 那一套设过去(只有一份实现),于是
                // 这一趟不再问第二次。模型此时已经换过去了,所以强度那一步
                // 不管成不成,「换成了」这句都得留在屏上 —— 只报强度的拒绝,
                // 人会以为什么都没变。
                if let Some(level) = level {
                    return match self.run("effort", level, ctx).await {
                        Outcome::Said(said) => Outcome::Said(format!("{model_line}\n{said}")),
                        Outcome::Refused(why) => Outcome::Refused(format!("{model_line}\n{why}")),
                        _ => Outcome::Said(model_line),
                    };
                }
                // 没带档位:新模型声明了思考强度,就把档位递上来让人挑。面板
                // 选择也派发成这条命令,所以一个入口盖住面板和手打两条路;
                // 要不要问由 `ModelRow::effort_pick` 一处判,面板回车也用它。
                let offered = ctx
                    .service::<crate::plugin::ProvidersSvc>()
                    .and_then(|port| {
                        port.rows()
                            .models()
                            .iter()
                            .find(|m| m.id == wanted || m.model == wanted)
                            .and_then(crate::providers::ModelRow::effort_pick)
                    });
                let Some(levels) = offered else {
                    return Outcome::Said(model_line);
                };
                // 交给 providers 面板去画:`Action::PickEffort` 把它切到挑强度
                // 那一层,行由面板自己的列表画出来 —— 和挑模型同一套样式、
                // 同一套按键,不是另开一个弹窗。挑强度那一层顶掉了「换成了」
                // 这一句,宿主的「没存下来」得跟着带过去,不然就丢了。
                Outcome::Do(Action::PickEffort {
                    model: wanted.to_string(),
                    levels,
                    note,
                })
            }
            "mode" => {
                let wanted = match args.trim() {
                    "" => return Outcome::Said(t(Msg::ModeWhatEachDoes).into_owned()),
                    other => match mode_named(other) {
                        Some(mode) => mode,
                        None => {
                            return Outcome::Refused(
                                t(Msg::ModeUnknown { what: other }).into_owned(),
                            )
                        }
                    },
                };
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                let auto = wanted == atomcode_host_api::Mode::Auto;
                let command = if auto {
                    HostCommand::EnableAutoForProject { session: root }
                } else {
                    HostCommand::SetMode {
                        session: root,
                        mode: wanted,
                    }
                };
                match control.call(command).await {
                    Ok(_) if auto => Outcome::Said(t(Msg::AutoEnabled).into_owned()),
                    Ok(_) => Outcome::Said(t(Msg::ModeSet { mode: args.trim() }).into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "cd" => {
                // `~/…` 是人打出来的写法,而展开它的是 shell —— 一条命令的
                // 参数没经过 shell。不展开的话它不是绝对路径,会被拼到当前
                // 目录后面变成 `<wd>/~/x`,然后报一句「进不去」—— `text.rs` 里
                // `expand_home_with` 的说明写的就是这个失败形状,之前只接了
                // `/view` 和 `/paste`。先展开,再看它是不是个子命令。
                let expanded =
                    crate::text::expand_home_with(args.trim(), crate::text::home_dir().as_deref());
                let directory = expanded.trim();
                // `pin` / `unpin`:标一个目录,或取消。带目录就是它,不带就是
                // 现在这个——人多半是干着干着决定「这地方以后还要来」。
                // **整词,不是前缀。** `strip_prefix("pin")` 让 `/cd pinia-app` 变成
                // 「把 ia-app 加书签」—— 目录压根没进去,屏上还说标好了;
                // `/cd unpinned-dir` 更坏,`starts_with("pin")` 是假,于是变成
                // 「取消标记 ned-dir」。一个真的子命令后面要么什么都没有,
                // 要么跟一个空格。
                let word = |head: &str| {
                    directory
                        .strip_prefix(head)
                        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
                };
                if let Some(rest) = word("unpin").or_else(|| word("pin")) {
                    let pinning = word("unpin").is_none();
                    // Placed the way `/view` places a file: a mark stored as
                    // typed only means something from wherever the process was
                    // started, and `unpin` has to name what `pin` stored.
                    let where_ = match rest.trim() {
                        "" => match working_dir(control.clone(), client.root()).await {
                            Ok(here) => here,
                            Err(why) => return Outcome::Refused(why),
                        },
                        named => match session_path(&client, named).await {
                            Ok(place) => place.display().to_string(),
                            Err(refused) => return refused,
                        },
                    };
                    let Some(places) = ctx.service::<crate::plugin::PlacesSvc>() else {
                        return Outcome::Refused(t(Msg::NoPlaces).into_owned());
                    };
                    let done = match pinning {
                        true => places.pin(&where_).await,
                        false => places.unpin(&where_).await,
                    };
                    let shown = crate::text::collapse_home(&where_);
                    return match (done, pinning) {
                        (Ok(()), true) => {
                            Outcome::Said(t(Msg::CdPinned { dir: &shown }).into_owned())
                        }
                        (Ok(()), false) => {
                            Outcome::Said(t(Msg::CdUnpinned { dir: &shown }).into_owned())
                        }
                        (Err(why), _) => Outcome::Refused(why),
                    };
                }
                // Nothing typed, or a directory named but not the last word:
                // browse from there. tuix had a picker for this
                // (`modals/dir_picker.rs`); what a person needs of it is to see
                // what is under here and step into it, which is a list whose
                // picks are this command again.
                if directory.is_empty() || directory.ends_with('/') {
                    // 从哪儿开始浏览。**要问宿主要工作目录**:`client.root()` 是
                    // 这块屏幕跟着的**会话 id**,不是目录——裸 `/cd` 曾经拿它当路径
                    // 去读,于是只会报「读不了」,相对路径也拼在会话 id 上。
                    let from = if std::path::Path::new(directory).is_absolute() {
                        directory.to_string()
                    } else {
                        let here = match working_dir(control.clone(), client.root()).await {
                            Ok(here) => here,
                            Err(why) => return Outcome::Refused(why),
                        };
                        if directory.is_empty() {
                            here
                        } else {
                            std::path::Path::new(&here)
                                .join(directory)
                                .display()
                                .to_string()
                        }
                    };
                    // The trailing slash was the gesture ("browse here"), not
                    // part of the place. Left on, the row that says "stay here"
                    // would read as another "browse here" and the browser could
                    // not be stepped out of. Root keeps its one slash.
                    let from = {
                        let trimmed = from.trim_end_matches('/');
                        if trimmed.is_empty() {
                            "/".to_string()
                        } else {
                            trimmed.to_string()
                        }
                    };
                    let mut rows: Vec<crate::sheet::Row> = Vec::new();
                    // 标下的地方排在最前,其次是最近干活的目录:这两样是「我要去
                    // 哪儿」的答案,而底下那半是「这儿有什么」。只在最外面那一屏
                    // 给——走进子目录之后再列一遍,等于每一层都把同样的东西说一遍。
                    if directory.is_empty() {
                        let pinned = match ctx.service::<crate::plugin::PlacesSvc>() {
                            Some(places) => places.bookmarks().await,
                            None => Vec::new(),
                        };
                        for dir in &pinned {
                            rows.push(
                                crate::sheet::Row::new(
                                    format!("/cd {dir}"),
                                    crate::text::collapse_home(dir),
                                )
                                .about(t(Msg::CdBookmarked)),
                            );
                        }
                        for dir in recent_places(control.clone(), &from, &pinned).await {
                            rows.push(
                                crate::sheet::Row::new(
                                    format!("/cd {dir}"),
                                    crate::text::collapse_home(&dir),
                                )
                                .about(t(Msg::CdRecent)),
                            );
                        }
                    }
                    // Up first: a browser you cannot back out of is a trap.
                    if let Some(up) = std::path::Path::new(&from).parent() {
                        rows.push(
                            crate::sheet::Row::new(
                                format!("/cd {}/", up.display()),
                                "..".to_string(),
                            )
                            .about(t(Msg::CdUpOneLevel)),
                        );
                    }
                    match std::fs::read_dir(&from) {
                        Ok(entries) => {
                            let mut here: Vec<String> = entries
                                .flatten()
                                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                                .map(|e| e.file_name().to_string_lossy().into_owned())
                                .filter(|name| !name.starts_with('.'))
                                .collect();
                            here.sort();
                            for name in here {
                                let at = std::path::Path::new(&from).join(&name);
                                rows.push(
                                    crate::sheet::Row::new(format!("/cd {}/", at.display()), name)
                                        .about(t(Msg::CdStepInto)),
                                );
                            }
                        }
                        Err(error) => {
                            return Outcome::Refused(
                                t(Msg::FileUnreadable {
                                    path: &from,
                                    error: &error.to_string(),
                                })
                                .into_owned(),
                            )
                        }
                    }
                    // Staying is a choice too — and the only way to say "this
                    // one" once you have stepped into it.
                    rows.insert(
                        0,
                        crate::sheet::Row::new(
                            format!("/cd {from}"),
                            t(Msg::CdStayHere).into_owned(),
                        )
                        .about(crate::text::collapse_home(&from)),
                    );
                    return Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                        crate::sheet::List::new(
                            "cd",
                            t(Msg::CdPickerHint {
                                here: &crate::text::collapse_home(&from),
                            }),
                            rows,
                        )
                        // 打出来的那一条也算数。书签、最近、以及这一层底下的
                        // 东西答的是「我要去哪儿」的常见一半;另一半是人本来就
                        // 知道路径 —— 而那时候列表里一条都不会匹配,回车此前是
                        // 个死键,只能关掉列表重打一遍命令。
                        .accepting_typed("/cd {}"),
                    )));
                }
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                // The picker above and the bookmarks are fine mid-turn; moving is
                // a new session, and that waits for the turn.
                if let Some(refused) = waits_for_the_turn(name) {
                    return refused;
                }
                match control
                    .call(HostCommand::ChangeDirectory {
                        session: root,
                        directory: directory.to_string(),
                    })
                    .await
                {
                    // A new session: what was read and written belongs to where
                    // it ran, so the screen follows the new stream.
                    Ok(HostReply::SessionChanged { session }) => Outcome::Said(
                        t(Msg::CdMovedNewSession {
                            directory,
                            session: &session,
                        })
                        .into_owned(),
                    ),
                    Ok(_) => Outcome::Said(t(Msg::CdMoved { directory }).into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // Two levels, one command: the list, then one file's diff. The
            // most-asked question of a coding session is "what did it do to my
            // code", and before this the only way to ask it was to leave for
            // another window or spend a turn asking the model — which answers
            // from what it remembers doing, not from the workspace.
            "diff" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                // `git` is a word, not a path: the two questions `/diff`
                // answers are "what did this agent do" (the default, the more
                // frequently useful one in a coding session) and "how dirty is
                // my tree" — and the second is the one you want before
                // committing. A file called `git` in the working directory is
                // still reachable as `./git`, which is the ordinary way to
                // disambiguate a name from a word.
                let (scope, wanted) = match args.trim() {
                    "git" => (atomcode_host_api::ChangeScope::Workspace, ""),
                    rest => match rest.strip_prefix("git ") {
                        Some(path) => (atomcode_host_api::ChangeScope::Workspace, path.trim()),
                        None => (atomcode_host_api::ChangeScope::Session, rest),
                    },
                };
                let file = (!wanted.is_empty()).then(|| wanted.to_string());
                match control
                    .call(HostCommand::Changes {
                        session: root.clone(),
                        file: file.clone(),
                        scope,
                    })
                    .await
                {
                    // "Cannot tell" and "nothing changed" are different answers
                    // and must read differently: one is a session without
                    // workspace snapshots, the other is a session that has not
                    // touched anything.
                    Ok(HostReply::Changes {
                        unavailable: Some(why),
                        ..
                    }) => Outcome::Refused(why),
                    Ok(HostReply::Changes {
                        diff: Some(text), ..
                    }) => {
                        let what = file.unwrap_or_default();
                        if text.trim().is_empty() {
                            return Outcome::Said(
                                t(Msg::DiffNoChangeIn { what: &what }).into_owned(),
                            );
                        }
                        // Picked out of the list, `esc` comes back to it with
                        // the cursor where it was (the sheet keeps the list
                        // behind this page) — reading one file's diff is how
                        // you decide to read the next one's.
                        Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::read(
                            crate::sheet::Read::diff("diff", &what, &text),
                        )))
                    }
                    Ok(HostReply::Changes { files, .. }) if files.is_empty() => {
                        Outcome::Said(t(Msg::DiffNothingChanged).into_owned())
                    }
                    Ok(HostReply::Changes { files, .. }) => {
                        use crate::sheet::{Piece, Tone};
                        let count = files.len();
                        let (added, removed): (u64, u64) = files
                            .iter()
                            .fold((0, 0), |(a, r), f| (a + f.added, r + f.removed));
                        let rows = files
                            .into_iter()
                            .map(|f| {
                                // The numbers ride on the right, coloured, the way
                                // the classic screen lays a file out: a letter for
                                // what happened, the path, then `+a -r`.
                                let figures = if f.binary {
                                    vec![Piece::new(t(Msg::DiffBinary), Tone::Muted)]
                                } else {
                                    vec![
                                        Piece::new(format!("+{}", f.added), Tone::Added),
                                        Piece::new(format!(" -{}", f.removed), Tone::Removed),
                                    ]
                                };
                                // The value is the command that opens it, and it
                                // carries the scope: a row picked out of a `git`
                                // listing has to open the `git` diff of that file,
                                // not the session's.
                                let open = match scope {
                                    atomcode_host_api::ChangeScope::Workspace => {
                                        format!("/diff git {}", f.path)
                                    }
                                    _ => format!("/diff {}", f.path),
                                };
                                let row =
                                    crate::sheet::Row::new(open, f.path.clone()).figures(figures);
                                // What happened to it, when the scope knows — and
                                // whether it is staged, because "what a commit
                                // would take" and "what it would leave" is the
                                // question this listing is usually read for.
                                match f.change {
                                    None => row,
                                    Some(change) => row
                                        .tag(Piece::new(change_letter(change), Tone::Muted))
                                        .about(t(change_word(change, f.staged))),
                                }
                            })
                            .collect();
                        Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                            crate::sheet::List::new(
                                "diff",
                                t(Msg::DiffListTitle {
                                    workspace: matches!(
                                        scope,
                                        atomcode_host_api::ChangeScope::Workspace
                                    ),
                                }),
                                rows,
                            )
                            .summary(vec![
                                Piece::new(t(Msg::DiffFilesChanged { count }), Tone::Muted),
                                Piece::new(format!("+{added}"), Tone::Added),
                                Piece::new(format!(" -{removed}"), Tone::Removed),
                            ]),
                        )))
                    }
                    Ok(other) => Outcome::Refused(
                        t(Msg::HostSaidSomethingElse {
                            reply: &format!("{other:?}"),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // A named way in to one setting, because it is the one people
            // look for by name. It is `/config language <x>` underneath — one
            // implementation, so the two cannot drift.
            "language" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                let settings = match control
                    .call(HostCommand::Settings {
                        session: root.clone(),
                    })
                    .await
                {
                    Ok(HostReply::Settings { settings }) => settings,
                    Ok(other) => {
                        return Outcome::Refused(
                            t(Msg::HostSaidSomethingElse {
                                reply: &format!("{other:?}"),
                            })
                            .into_owned(),
                        )
                    }
                    Err(error) => return Outcome::Refused(refusal(error)),
                };
                let Some(setting) = settings.into_iter().find(|s| s.id == "language") else {
                    return Outcome::Refused(t(Msg::NoLanguageSetting).into_owned());
                };
                let wanted = args.trim();
                // With nothing after it, say what it is and what it takes.
                // `/config` is the settings panel now — a screen command with
                // its own search and editing — and a session command cannot
                // open it for one row, so this names the row instead.
                if wanted.is_empty() {
                    return Outcome::Said(
                        t(Msg::LanguageNow {
                            value: &setting.value,
                            accepts: &setting.accepts,
                        })
                        .into_owned(),
                    );
                }
                match control
                    .call(HostCommand::SetSetting {
                        session: root.clone(),
                        id: "language".into(),
                        value: wanted.to_string(),
                    })
                    .await
                {
                    Ok(_) => Outcome::Said(
                        t(Msg::LanguageSet {
                            wanted,
                            applies: &setting.applies,
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // Listing only. Adding, editing and removing a provider stays with
            // the configuration file on purpose: a provider entry carries an
            // `api_key`, and a screen that edited those tables would be a screen
            // that handles credentials.
            //
            // Switching is `/model <id>` — a provider and a model are resolved
            // by the same call, so the picked value is that command rather than
            // a second switch that would have to agree with it.
            // The runtime publishes `GoalChanged` every round, but that stream
            // is its own and this screen is not on it — so this asks. An
            // always-on status line would want the push instead; that is the
            // part still owed (B2-13's second half).
            // What `/cost` cannot answer: that one is this conversation's
            // token bill, this is the account's remaining allowance. Answered
            // by the settings panel's Usage page — the allowance, the session's
            // context and the plan together, the page `/config` shows — rather
            // than a second rendering of the same windows printed into the
            // conversation.
            "usage" => Outcome::Do(Action::OpenUsage),
            "autonomy" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                match control
                    .call(HostCommand::Autonomy {
                        session: root.clone(),
                    })
                    .await
                {
                    Ok(HostReply::Autonomy { running: None }) => {
                        Outcome::Said(t(Msg::AutonomyIdle).into_owned())
                    }
                    Ok(HostReply::Autonomy {
                        running: Some(running),
                    }) => {
                        let what = if running.kind == "goal" {
                            t(Msg::AutonomyGoal {
                                what: &running.what,
                            })
                        } else {
                            t(Msg::AutonomyLoop {
                                what: &running.what,
                            })
                        };
                        let rounds = match running.of {
                            Some(of) => t(Msg::AutonomyRoundOf {
                                round: running.round,
                                of,
                            }),
                            None => t(Msg::AutonomyRound {
                                round: running.round,
                            }),
                        };
                        let took = crate::text::spoken_duration(running.elapsed_secs);
                        let line = t(Msg::AutonomyLine {
                            what: &what,
                            rounds: &rounds,
                            took: &took,
                        })
                        .into_owned();
                        Outcome::Said(match running.paused {
                            Some(why) => t(Msg::AutonomyHeld {
                                line: &line,
                                why: &why,
                            })
                            .into_owned(),
                            None => line,
                        })
                    }
                    Ok(other) => Outcome::Refused(
                        t(Msg::HostSaidSomethingElse {
                            reply: &format!("{other:?}"),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // One implementation, three words. A person who types `/plan`
            // means the mode, and a second switch that had to agree with
            // `/mode` is the thing that eventually disagrees.
            "plan" | "build" | "auto" => {
                let wanted = match name {
                    "plan" => "plan",
                    "build" => "ask",
                    _ => "auto",
                };
                return Box::pin(self.run("mode", wanted, ctx)).await;
            }
            // `/cost` is `/context` under the name tuix taught. Same reason.
            // 此前这是 `/context` 的一行别名 —— 而那两条答的不是同一个问题。
            // `/context` 是「现在窗口里装了多少」,这一条是「这段对话一共花了
            // 多少」—— **而且按模型分开**:中途换过模型时,合起来的总数什么也
            // 回答不了。归因那一套有两份设计文档建过
            // (`2026-07-26-model-cost-attribution.md`),数据一直在会话里。
            "cost" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                match control.call(HostCommand::Cost { session: root }).await {
                    Ok(HostReply::Cost {
                        models,
                        unattributed,
                    }) => Outcome::Said(cost_report(&models, unattributed)),
                    Ok(other) => Outcome::Refused(
                        t(Msg::HostSaidSomethingElse {
                            reply: &format!("{other:?}"),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "status" => Outcome::Do(Action::OpenStatus),
            "whoami" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                match control
                    .call(HostCommand::WhoAmI {
                        session: root.clone(),
                    })
                    .await
                {
                    Ok(HostReply::Identity {
                        signed_in: true,
                        who,
                        detail,
                        stored_at,
                    }) => Outcome::Said(whoami_lines(
                        who.unwrap_or_else(|| t(Msg::WhoAmIUnnamed).into_owned()),
                        detail,
                        stored_at,
                    )),
                    Ok(HostReply::Identity { .. }) => {
                        Outcome::Said(t(Msg::WhoAmINobody).into_owned())
                    }
                    Ok(other) => Outcome::Refused(
                        t(Msg::HostSaidSomethingElse {
                            reply: &format!("{other:?}"),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // Two knobs, not one: `/effort` is how hard, this is whether at all.
            "think" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refusal) => return refusal,
                };
                let wanted = args.trim().to_ascii_lowercase();
                let on = match wanted.as_str() {
                    "" => {
                        return match control
                            .call(HostCommand::Thinking {
                                session: root.clone(),
                            })
                            .await
                        {
                            Ok(HostReply::Settings { settings }) => match settings.first() {
                                Some(setting) => Outcome::Said(
                                    t(Msg::ThinkingNow {
                                        value: &setting.value,
                                    })
                                    .into_owned(),
                                ),
                                None => Outcome::Refused(t(Msg::NoThinkingSwitch).into_owned()),
                            },
                            Ok(other) => Outcome::Refused(
                                t(Msg::HostSaidSomethingElse {
                                    reply: &format!("{other:?}"),
                                })
                                .into_owned(),
                            ),
                            Err(error) => Outcome::Refused(refusal(error)),
                        }
                    }
                    "on" | "true" => true,
                    "off" | "false" => false,
                    other => {
                        return Outcome::Refused(t(Msg::NotOnOrOff { what: other }).into_owned());
                    }
                };
                match control
                    .call(HostCommand::SetThinking {
                        session: root.clone(),
                        on,
                    })
                    .await
                {
                    Ok(reply) => {
                        let mut message = t(Msg::ThinkingSet {
                            value: if on { "on" } else { "off" },
                        })
                        .into_owned();
                        if let HostReply::DoneWithNote { note } = reply {
                            message.push_str(&format!("\n{note}"));
                        }
                        Outcome::Said(message)
                    }
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "rename" => {
                let title = args.trim();
                if title.is_empty() {
                    return Outcome::Refused(t(Msg::RenameNeedsName).into_owned());
                }
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                match control
                    .call(HostCommand::Rename {
                        session: root,
                        title: title.to_string(),
                    })
                    .await
                {
                    Ok(_) => Outcome::Said(t(Msg::RenamedTo { title }).into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            // `/retitle` takes no name: it asks the namer again, from the
            // conversation's newest prompt. A failed name (no model mounted,
            // a first ask that timed out) is invisible until someone asks for
            // it — this is the ask.
            "retitle" => {
                // Registered argument-free: a typed name would be silently
                // dropped and the session re-derived anyway — say so instead
                // (same contract as `/fork`).
                if !args.trim().is_empty() {
                    return Outcome::Refused(t(Msg::RetitleTakesNoArgs).into_owned());
                }
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                match control.call(HostCommand::Retitle { session: root }).await {
                    Ok(HostReply::DoneWithNote { note }) => Outcome::Said(note),
                    Ok(_) => Outcome::Refused(t(Msg::HostUnavailable).into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "browser" => {
                use atomcode_host_api::BrowserAction;
                let action = match args.trim().to_ascii_lowercase().as_str() {
                    "help" | "--help" | "-h" => {
                        return Outcome::Said(t(Msg::BrowserHelp).into_owned())
                    }
                    "reload" => {
                        if let Some(why) = waits_for_the_turn(&pt(PMsg::TuiBrowserReload)) {
                            return why;
                        }
                        let control = match host(control) {
                            Ok(c) => c,
                            Err(e) => return e,
                        };
                        return mcp(control, root, "reload", "").await;
                    }
                    "" | "status" => BrowserAction::Status,
                    "doctor" => BrowserAction::Doctor,
                    "enable" => BrowserAction::Enable,
                    "disable" => BrowserAction::Disable,
                    raw if raw.starts_with("enable --origin-policy-file ") => {
                        let path = raw
                            .strip_prefix("enable --origin-policy-file ")
                            .unwrap_or_default()
                            .trim();
                        if path.is_empty() || path.chars().any(char::is_control) {
                            return Outcome::Refused(t(Msg::BrowserHelp).into_owned());
                        }
                        BrowserAction::EnablePolicyFile { path: path.into() }
                    }
                    _ => {
                        let words: Vec<_> = args.split_whitespace().collect();
                        match words.as_slice() {
                            ["enable", "--deny-all-origins"] => BrowserAction::EnableScoped {
                                origins: Vec::new(),
                            },
                            ["enable", "--unrestricted-origins"] => {
                                BrowserAction::EnableUnrestricted
                            }
                            ["enable", rest @ ..]
                                if !rest.is_empty()
                                    && rest.len() % 2 == 0
                                    && rest.chunks_exact(2).all(|pair| {
                                        pair[0] == "--allow-origin" && !pair[1].starts_with('-')
                                    }) =>
                            {
                                BrowserAction::EnableScoped {
                                    origins: rest
                                        .chunks_exact(2)
                                        .map(|pair| pair[1].to_string())
                                        .collect(),
                                }
                            }
                            _ => return Outcome::Refused(t(Msg::BrowserHelp).into_owned()),
                        }
                    }
                };
                let control = match host(control) {
                    Ok(c) => c,
                    Err(e) => return e,
                };
                match control
                    .call(HostCommand::Browser {
                        session: root,
                        action,
                    })
                    .await
                {
                    Ok(HostReply::DoneWithNote { note }) => Outcome::Said(note),
                    Ok(other) => Outcome::Refused(
                        pt(PMsg::TuiUnexpectedHostReply {
                            value: &format!("{:?}", other),
                        })
                        .into_owned(),
                    ),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            "mcp" => {
                // 无参要的是那块面板,不是一列文本(设计 §5.1):它读的端口是面板自己的,
                // 而命令这一层连不上宿主——所以举起动作,由插件那一侧升起它(`/toolbox`
                // 同形)。有参的那几支见 [`mcp`]。
                let rest = args.trim();
                if rest.is_empty() {
                    return Outcome::Do(Action::ToggleMcp);
                }
                // Help and the two that only point somewhere need no host.
                let (sub, arg) = rest
                    .split_once(char::is_whitespace)
                    .map_or((rest, ""), |(sub, arg)| (sub, arg.trim()));
                match sub.to_ascii_lowercase().as_str() {
                    "help" | "--help" | "-h" => {
                        return Outcome::Said(t(Msg::McpHelp).into_owned());
                    }
                    "login" if single_arg(arg).is_none() => {
                        return Outcome::Refused(t(Msg::McpLoginUsage).into_owned());
                    }
                    _ => {}
                }
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                mcp(control, root, sub, arg).await
            }
            "reload" | "logout" | "login" => {
                let control = match host(control) {
                    Ok(control) => control,
                    Err(refused) => return refused,
                };
                if name == "reload" {
                    if let Some(refused) = waits_for_the_turn(name) {
                        return refused;
                    }
                }
                let (command, done) = match name {
                    "reload" => (HostCommand::Reload { session: root }, t(Msg::Reloaded)),
                    "logout" => (HostCommand::SignOut { session: root }, t(Msg::SignedOut)),
                    _ => (HostCommand::SignIn { session: root }, t(Msg::SignedIn)),
                };
                match control.call(command).await {
                    Ok(_) => Outcome::Said(done.into_owned()),
                    Err(error) => Outcome::Refused(refusal(error)),
                }
            }
            _ => Outcome::Quiet,
        }
    }
}

/// `/mcp <sub> [arg]`, the subcommands that ask the host. The same set, and
/// the same answers, as the classic screen's `/mcp` — a person moving between
/// the two front ends types the same words and reads the same replies — plus
/// `withdraw`, which only this one has.
async fn mcp(
    control: std::sync::Arc<dyn atomcode_host_api::HostControl>,
    root: String,
    sub: &str,
    arg: &str,
) -> Outcome {
    use atomcode_host_api::McpAction;
    match sub.to_ascii_lowercase().as_str() {
        "withdraw" => match control
            .call(HostCommand::WithdrawMcpTools { session: root })
            .await
        {
            Ok(_) => Outcome::Said(t(Msg::McpWithdrawn).into_owned()),
            Err(error) => Outcome::Refused(refusal(error)),
        },
        // The classic screen's `/mcp reload`, and the words a person reaches
        // for. It is `/reload` — skills, MCP and the configuration are read
        // again together — and then says where each server stands, the way the
        // classic screen lists what it is connecting to: a reload that answers
        // only "done" leaves "reconnected" and "failed again" looking the same.
        "reload" => match control
            .call(HostCommand::Reload {
                session: root.clone(),
            })
            .await
        {
            Ok(_) => {
                let mut said = t(Msg::Reloaded).into_owned();
                let servers = servers_now(&control, root).await;
                if !servers.is_empty() {
                    said.push('\n');
                    said.push_str(&servers);
                }
                Outcome::Said(said)
            }
            Err(error) => Outcome::Refused(refusal(error)),
        },
        "tools" => {
            let Some(server) = single_arg(arg) else {
                return Outcome::Refused(t(Msg::McpNeedsServerName).into_owned());
            };
            tools_of(&control, root, server).await
        }
        // Signing in is the panel's — the browser flow belongs to its port —
        // so this puts the panel up on that server's page. A name that is no
        // server would open on a page that never loads.
        "login" => {
            let Some(server) = single_arg(arg) else {
                return Outcome::Refused(t(Msg::McpLoginUsage).into_owned());
            };
            match unknown_server(&control, root, server).await {
                Some(refused) => refused,
                None => Outcome::Do(Action::OpenMcpServer(server.to_string())),
            }
        }
        "trust" | "untrust" => {
            let (action, done) = match sub.eq_ignore_ascii_case("trust") {
                true => (McpAction::Trust, Msg::McpProjectTrusted),
                false => (McpAction::Untrust, Msg::McpProjectUntrusted),
            };
            // Trust is the project's, not a server's: no name is needed, and
            // the host reconnects what the change lets in or keeps out.
            match control
                .call(HostCommand::McpAct {
                    session: root,
                    server: String::new(),
                    action,
                })
                .await
            {
                Ok(_) => Outcome::Said(t(done).into_owned()),
                // Untrusting a project that never was is said as such, the way
                // the classic screen says it — not as a failure to reconfigure.
                Err(HostError::Failed { message })
                    if message.contains(atomcode_capabilities::mcp::trust::PROJECT_NOT_TRUSTED) =>
                {
                    Outcome::Said(t(Msg::McpProjectNotTrusted).into_owned())
                }
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
        "logout" => {
            let Some(server) = single_arg(arg) else {
                return Outcome::Refused(t(Msg::McpLogoutUsage).into_owned());
            };
            // Signing out takes every MCP tool off and reconnects: not for a
            // name that is no server.
            if let Some(refused) = unknown_server(&control, root.clone(), server).await {
                return refused;
            }
            match control
                .call(HostCommand::McpAct {
                    session: root,
                    server: server.to_string(),
                    action: McpAction::Logout,
                })
                .await
            {
                Ok(_) => Outcome::Said(t(Msg::McpLoggedOut { server }).into_owned()),
                Err(error) => Outcome::Refused(refusal(error)),
            }
        }
        _ => Outcome::Refused(
            t(Msg::McpUnknownSubcommand {
                what: &format!("{sub} {arg}").trim_end().to_string(),
            })
            .into_owned(),
        ),
    }
}

/// `None` when `server` is a configured one (disabled ones count: they can be
/// signed in to or out of). Otherwise the refusal to give: there are none, or
/// here is which there are. Unanswered, it lets the action go on and the host
/// answer for it.
async fn unknown_server(
    control: &std::sync::Arc<dyn atomcode_host_api::HostControl>,
    root: String,
    server: &str,
) -> Option<Outcome> {
    let rows = match control.call(HostCommand::McpManage { session: root }).await {
        Ok(HostReply::McpRows { rows, .. }) => rows,
        _ => return None,
    };
    if rows.iter().any(|row| row.name == server) {
        return None;
    }
    if rows.is_empty() {
        return Some(Outcome::Refused(t(Msg::McpNoneConfigured).into_owned()));
    }
    Some(Outcome::Refused(
        t(Msg::McpUnknownServer {
            name: server,
            available: &rows
                .iter()
                .map(|row| row.name.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        })
        .into_owned(),
    ))
}

/// Exactly one word, or nothing — `/mcp tools a b` is a slip, not a server
/// called "a b", and the usage says so rather than a "not found" for "a".
fn single_arg(arg: &str) -> Option<&str> {
    let mut words = arg.split_whitespace();
    let first = words.next()?;
    words.next().is_none().then_some(first)
}

/// Every configured server and its state, one line each, with the way out
/// when the project's own servers are held back for want of trust.
async fn servers_now(
    control: &std::sync::Arc<dyn atomcode_host_api::HostControl>,
    root: String,
) -> String {
    use atomcode_host_api::McpServerState;
    // Not read: the reload is still said, just without the list.
    let servers = match control.call(HostCommand::McpStatus { session: root }).await {
        Ok(HostReply::McpServers { servers }) => servers,
        _ => return String::new(),
    };
    if servers.is_empty() {
        return t(Msg::McpNoneConfigured).into_owned();
    }
    let mut out = t(Msg::McpServersHeader).into_owned();
    for server in &servers {
        out.push_str(&format!(
            "\n  {}  {}",
            server.name,
            mcp_state_words(&server.state)
        ));
    }
    let blocked = servers
        .iter()
        .filter(|s| matches!(s.state, McpServerState::Untrusted))
        .count();
    if blocked > 0 {
        out.push('\n');
        out.push_str(&t(Msg::McpBlockedTrustHint { count: blocked }));
    }
    out
}

/// `/mcp tools <server>`: its tools; or, when it has none, why — its state,
/// or that there is no such server and which there are.
async fn tools_of(
    control: &std::sync::Arc<dyn atomcode_host_api::HostControl>,
    root: String,
    server: &str,
) -> Outcome {
    match control
        .call(HostCommand::McpTools {
            session: root.clone(),
            server: server.to_string(),
        })
        .await
    {
        Ok(HostReply::McpTools { tools }) if !tools.is_empty() => {
            let mut said = t(Msg::McpToolsHeader { server }).into_owned();
            for tool in &tools {
                said.push_str(&format!("\n  - {tool}"));
            }
            Outcome::Said(said)
        }
        // None: why, from the server's state — "connected and offers nothing"
        // and "failed" were one sentence — or that it is not a server at all.
        Ok(HostReply::McpTools { .. }) => {
            let servers = match control.call(HostCommand::McpStatus { session: root }).await {
                Ok(HostReply::McpServers { servers }) => Some(servers),
                _ => None,
            };
            let Some(servers) = servers else {
                return Outcome::Said(
                    t(Msg::McpServerHasNoTools {
                        server,
                        state: &t(Msg::McpUnknownState),
                    })
                    .into_owned(),
                );
            };
            match servers.iter().find(|s| s.name == server) {
                Some(found) => Outcome::Said(
                    t(Msg::McpServerHasNoTools {
                        server,
                        state: &mcp_state_words(&found.state),
                    })
                    .into_owned(),
                ),
                None if servers.is_empty() => {
                    Outcome::Refused(t(Msg::McpNoneConfigured).into_owned())
                }
                None => Outcome::Refused(
                    t(Msg::McpUnknownServer {
                        name: server,
                        available: &servers
                            .iter()
                            .map(|s| s.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                    })
                    .into_owned(),
                ),
            }
        }
        Ok(other) => Outcome::Refused(format!("{other:?}")),
        Err(error) => Outcome::Refused(refusal(error)),
    }
}

/// A server's state in the words the MCP panel uses for it.
fn mcp_state_words(state: &atomcode_host_api::McpServerState) -> String {
    use crate::i18n::product::{t as pt, Msg as PMsg};
    use atomcode_host_api::McpServerState as S;
    // 连接态的三个词经典界面已经说过：读 product 的词表，不写第二份。
    match state {
        S::Connecting => pt(PMsg::McpStatusConnecting),
        S::Connected => pt(PMsg::McpStatusConnected),
        S::Untrusted => t(Msg::McpUntrusted),
        S::NeedsAuthentication => t(Msg::McpNeedsAuthentication),
        S::Disabled => t(Msg::McpDisabled),
        S::Failed { message } => t(Msg::McpFailed {
            message: message.as_str(),
        }),
        S::Disconnected => pt(PMsg::McpStatusDisconnected),
        // The contract is `non_exhaustive`: a state this build does not know.
        _ => t(Msg::McpUnknownState),
    }
    .into_owned()
}

/// 这个会话现在在哪个目录里干活。
///
/// 问宿主,不看屏幕自己记的东西:目录是运行中那棵树的事实,`/cd` 改的也是它
/// (`docs/adr/0022` §3)。
///
/// 答不上来时带着理由:没接宿主是一回事,宿主在但这一刻答不了(比如正在重建)
/// 是另一回事,两者说成同一句会让人去查错地方。
async fn working_dir(
    control: Option<std::sync::Arc<dyn atomcode_host_api::HostControl>>,
    session: String,
) -> Result<String, String> {
    let Some(control) = control else {
        return Err(t(Msg::NoHost).into_owned());
    };
    match control
        .call(HostCommand::Context {
            session,
            prompt: false,
        })
        .await
    {
        Ok(HostReply::Context { working_dir, .. }) => Ok(working_dir),
        Ok(other) => Err(t(Msg::HostSaidSomethingElse {
            reply: &format!("{other:?}"),
        })
        .into_owned()),
        Err(error) => Err(refusal(error)),
    }
}

/// A path a person typed, placed where they meant it: `~` is the home directory,
/// an absolute path is itself, and a relative one is beside the code the
/// session works on — which only the host can say. `client.root()` is the
/// session this screen follows, **not a directory**; `/view`, `/save` and
/// `/paste` all once joined onto it and so only ever worked with an absolute
/// path, and `/cd pin` stored the text as typed. With no answer from the host,
/// a relative path is refused — with the host's reason — rather than read or
/// written somewhere guessed.
async fn session_path(
    client: &crate::plugin::AgentClient,
    typed: &str,
) -> Result<std::path::PathBuf, Outcome> {
    let home = crate::text::home_dir();
    let expanded = crate::text::expand_home_with(typed, home.as_deref());
    if std::path::Path::new(&expanded).is_absolute() {
        return Ok(expanded.into());
    }
    match working_dir(client.control(), client.root()).await {
        Ok(here) => Ok(view_path(typed, &here, home.as_deref())),
        Err(why) => Err(Outcome::Refused(why)),
    }
}

pub(crate) async fn load_resume_list(
    control: &dyn atomcode_host_api::HostControl,
    working_dir: Option<String>,
    live: &str,
) -> Result<crate::resume::ResumeView, String> {
    let reply = control
        .call(HostCommand::ListSessions { working_dir })
        .await
        .map_err(refusal)?;
    let HostReply::Sessions { sessions, hints } = reply else {
        return Err(t(Msg::HostSaidSomethingElse {
            reply: &format!("{reply:?}"),
        })
        .into_owned());
    };
    let sessions: Vec<crate::resume::Session> = sessions
        .into_iter()
        .filter(|stored| stored.id != live)
        .map(|stored| crate::resume::Session {
            id: stored.id,
            title: stored.title,
            working_dir: stored.working_dir,
            updated_at: stored.updated_at,
            turns: stored.turns,
            needs_newer_version: stored.needs_newer_version,
            scheduled: stored.scheduled,
            held: stored.held.map(|held| match held {
                atomcode_host_api::HeldActivity::Open => crate::resume::Held::Open,
                atomcode_host_api::HeldActivity::Running => crate::resume::Held::Running,
                atomcode_host_api::HeldActivity::Waiting => crate::resume::Held::Waiting,
            }),
            interrupted: stored.interrupted,
            unread: stored.unread,
        })
        .collect();
    let mut view = crate::resume::ResumeView::new(sessions);
    view.hints = hints;
    Ok(view)
}

/// 最近干活的那几个目录,最新的在前。
///
/// 从宿主的会话目录折出来,不另存一份:会话本来就记着它是在哪儿跑的,而「最近去过
/// 哪儿」正是这句话的另一种读法。现在这个目录和已经标下的目录不再重复出现——
/// 一份清单里同一个地方出现两次,人得先分辨它们是不是同一个。
async fn recent_places(
    control: Option<std::sync::Arc<dyn atomcode_host_api::HostControl>>,
    here: &str,
    pinned: &[String],
) -> Vec<String> {
    /// 列几个。多到要翻页的「最近」就不是最近了。
    const MOST: usize = 5;
    let Some(control) = control else {
        return Vec::new();
    };
    let Ok(HostReply::Sessions { sessions, .. }) = control
        .call(HostCommand::ListSessions { working_dir: None })
        .await
    else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for session in sessions {
        let Some(dir) = session.working_dir else {
            continue;
        };
        if !std::path::Path::new(&dir).is_dir()
            || dir == here
            || pinned.iter().any(|already| already == &dir)
        {
            continue;
        }
        if out.iter().any(|already| already == &dir) {
            continue;
        }
        out.push(dir);
        if out.len() == MOST {
            break;
        }
    }
    out
}

/// `/help`, which has to know about everything, so it holds the registry.
pub struct HelpCommands {
    pub all: Arc<Commands>,
}

fn help_catalogue() -> Vec<Command> {
    // `/guide` is what the classic screen called "how do I use this": there it
    // was a hand-written menu of thirteen lines, plus a skill for a question
    // with an argument. The menu is what `/help` already is, and the question
    // half is the `ask` skill, which is a command of its own wherever it is
    // installed — so the name resolves here rather than growing a second help.
    vec![Command::said("help", t(Msg::CmdAboutHelp))
        .with_aliases(&["guide"])
        .with_category(Category::Info)]
}

#[async_trait]
impl CommandSet for HelpCommands {
    fn id(&self) -> &'static str {
        "cmd-help"
    }
    fn commands(&self) -> Vec<Command> {
        help_catalogue()
    }
    async fn run(&self, _name: &str, args: &str, ctx: &Context) -> Outcome {
        let page = match args.trim() {
            "commands" => HelpPage::Custom,
            "keys" => HelpPage::Keys,
            _ => HelpPage::Commands,
        };
        let sheet = help_sheet(self.all.help_listed(), &keys_help(ctx), page);
        Outcome::Do(Action::OpenSheet(sheet))
    }
}

/// The pages of `/help`, in the order their tabs stand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HelpPage {
    Commands,
    Custom,
    Keys,
}

/// `/help`: what this build offers, what the person installed, and the keys,
/// each on a page of one panel. The shape is the shared sheet's
/// ([`crate::sheet::Catalogue`]); this says only what is on it.
fn help_sheet(mut listed: Vec<Command>, keys: &str, page: HelpPage) -> crate::sheet::Sheet {
    use crate::sheet::{List, Row, Sheet};
    let foot = pt(PMsg::GuideMenuDocUrl).trim().to_string();
    // By group, by name within one: `help_listed` sorts by name and this keeps it.
    listed.sort_by_key(|c| c.category);
    let (own, shipped): (Vec<Command>, Vec<Command>) = listed
        .into_iter()
        .partition(|c| c.category == Category::Custom);
    let row = |c: &Command| {
        let usage = match c.takes.as_deref() {
            Some(takes) => format!("/{} {takes}", c.name),
            None => format!("/{}", c.name),
        };
        // A command file's description may run over several lines.
        let about = crate::text::one_line(&c.about);
        Row::new(format!("/{}", c.name), format!("/{}", c.display_name()))
            .preview(vec![format!("{usage} · {about}")])
            .about(about)
    };
    let commands = shipped
        .iter()
        .map(|c| row(c).group(c.category.title()))
        .collect();
    let list = |rows| List::new("help", "", rows).catalogue(foot.clone());
    Sheet::tabbed(
        t(Msg::HelpTitle),
        vec![
            (
                t(Msg::HelpTabCommands).into_owned(),
                list(commands).legend(t(Msg::HelpLegend { pick: true })),
            ),
            (
                Category::Custom.title().into_owned(),
                list(own.iter().map(row).collect())
                    .legend(t(Msg::HelpLegend {
                        pick: !own.is_empty(),
                    }))
                    .empty(t(Msg::HelpNoCustomCommands)),
            ),
            (
                t(Msg::HelpTabKeys).into_owned(),
                list(key_rows(keys)).legend(t(Msg::HelpLegend { pick: false })),
            ),
        ],
        page as usize,
    )
}

/// The `/keys` table as rows: a section's ruled title becomes a group, a
/// two-column line becomes a row that names no command. The heading above the
/// table and the tip under it are neither, and stay with `/keys`.
fn key_rows(table: &str) -> Vec<crate::sheet::Row> {
    // A title stands between two copies of one mark.
    fn section(line: &str) -> Option<&str> {
        let (mark, rest) = line.trim().split_once(' ')?;
        if mark.contains(char::is_alphanumeric) {
            return None;
        }
        rest.strip_suffix(mark).map(str::trim)
    }
    let mut group = String::new();
    let mut rows = Vec::new();
    for line in table.lines() {
        if let Some(title) = section(line) {
            group = title.to_string();
        } else if let Some((name, about)) =
            crate::content::table_column(line).map(|at| line.split_at(at))
        {
            let name = name.trim();
            rows.push(
                crate::sheet::Row::new("", name)
                    .about(about)
                    .preview(vec![format!("{name} · {about}")])
                    .group(group.clone()),
            );
        }
    }
    rows
}

/// The shortcut table, naming the newline keys this person bound.
fn keys_help(ctx: &Context) -> String {
    let names = ctx
        .service::<crate::plugin::KeysSvc>()
        .map(|keys| keys.newline_names())
        .unwrap_or_else(crate::keymap::default_newline_names);
    let names = if names.is_empty() {
        "∅".into()
    } else {
        names.join(" / ")
    };
    t(Msg::KeysHelpWithNewline { keys: &names }).into_owned()
}

/// Local capability inspection and reviewed setup actions. The automation option
/// retains seed bootstrap → reload → invoke, including seed-only embedders.
pub struct SetupCommands;

/// What to say, and whether running sessions have grants loaded that no longer
/// hold.
fn directory_command(
    dirs: &atomcode_capabilities::ProductDirs,
    cwd: &std::path::Path,
    action: &str,
) -> std::io::Result<(String, bool)> {
    use atomcode_capabilities::project_trust::directory::{self, Decision};
    let describe = |path: &std::path::Path, decision| {
        let status = t(match decision {
            Decision::Trusted => Msg::TrustStatusTrusted,
            Decision::Restricted => Msg::TrustStatusUntrusted,
        });
        format!("{status} · {}", directory::shown(path))
    };
    if action == "list" {
        let choices = directory::list(dirs)?;
        let said = if choices.is_empty() {
            t(Msg::TrustEmpty).into_owned()
        } else {
            choices
                .iter()
                .map(|(root, decision)| describe(root, *decision))
                .collect::<Vec<_>>()
                .join("\n")
        };
        return Ok((said, false));
    }
    let Some(project) = directory::lookup(dirs, cwd)? else {
        return Ok((t(Msg::TrustNoProject).into_owned(), false));
    };
    match action {
        "allow" => {
            directory::set(dirs, cwd, &project.root, Decision::Trusted)?;
            let said = describe(&project.root, Decision::Trusted);
            Ok((format!("{said}\n{}", t(Msg::TrustCovers)), false))
        }
        "revoke" => {
            let taken = directory::revoke(dirs, cwd, &project.root)?;
            let mut said = describe(&project.root, Decision::Restricted);
            if taken {
                said = format!("{said}\n{}", t(Msg::TrustTakenBack));
            }
            Ok((said, taken))
        }
        "" => {
            let decision = match project.decision {
                Some(decision) => decision,
                None if project.needs_no_choice() => Decision::Trusted,
                None => Decision::Restricted,
            };
            let mut said = vec![describe(&project.root, decision)];
            // What is in force here, not what the other choice would do.
            said.extend(
                match decision {
                    Decision::Trusted => &[Msg::TrustStandard, Msg::TrustCovers][..],
                    Decision::Restricted => &[Msg::TrustLimited][..],
                }
                .iter()
                .chain([&Msg::TrustUsage])
                .map(|msg| t(*msg).into_owned()),
            );
            Ok((said.join("\n"), false))
        }
        _ => Ok((t(Msg::TrustUsage).into_owned(), false)),
    }
}

fn setup_catalogue() -> Vec<Command> {
    vec![
        Command::said_taking("setup", t(Msg::CmdTakesSetup), t(Msg::CmdAboutSetup))
            .with_category(Category::Config),
        Command::said_taking("trust", "[allow|revoke|list]".into(), t(Msg::TrustAbout))
            .with_category(Category::Config),
    ]
}

#[async_trait]
impl CommandSet for SetupCommands {
    fn id(&self) -> &'static str {
        "cmd-setup"
    }
    fn commands(&self) -> Vec<Command> {
        setup_catalogue()
    }
    fn overrides(&self) -> Vec<&'static str> {
        vec!["setup", "trust"]
    }
    async fn run(&self, name: &str, args: &str, ctx: &Context) -> Outcome {
        let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
            return Outcome::Refused(t(Msg::NoAgent).into_owned());
        };
        if name == "trust" {
            let Some(dirs) = ctx.service::<crate::plugin::ProductDirsSvc>() else {
                return Outcome::Refused(t(Msg::NoSetupPort).into_owned());
            };
            // Keep the directory lookup and any mode change on the same lead.
            let session = client.root();
            let Some(control) = client.control() else {
                return Outcome::Refused(t(Msg::NoHost).into_owned());
            };
            let cwd = match working_dir(Some(control.clone()), session.clone()).await {
                Ok(dir) => dir,
                Err(reason) => return Outcome::Refused(reason),
            };
            let action = args.trim();
            let mut temporary = false;
            if matches!(action, "" | "revoke") {
                match control
                    .call(HostCommand::Mode {
                        session: session.clone(),
                    })
                    .await
                {
                    Ok(HostReply::Mode {
                        mode: Some(atomcode_host_api::Mode::Auto),
                        temporary_project_access,
                    }) => {
                        temporary = temporary_project_access;
                        // An explicit revocation must take effect even when the
                        // saved choice was already Restricted.
                        if action == "revoke" {
                            if let Err(error) = control
                                .call(HostCommand::SetMode {
                                    session: session.clone(),
                                    mode: atomcode_host_api::Mode::Ask,
                                })
                                .await
                            {
                                return Outcome::Refused(refusal(error));
                            }
                        }
                    }
                    Err(error) if action == "revoke" => return Outcome::Refused(refusal(error)),
                    _ => {}
                }
            }
            if client.root() != session {
                return Outcome::Refused(t(Msg::HostStale).into_owned());
            }
            return match directory_command(&dirs, std::path::Path::new(&cwd), action) {
                Ok((text, _)) if temporary && action.is_empty() => {
                    Outcome::Said(format!("{}\n{text}", t(Msg::AutoEnabled)))
                }
                // What this session loaded stays in it until it is read again.
                Ok((text, true)) if reload(ctx).await.is_err() => {
                    Outcome::Said(format!("{text}\n{}", t(Msg::TrustStillLoaded)))
                }
                Ok((text, _)) => Outcome::Said(text),
                Err(e) => Outcome::Refused(
                    t(Msg::TrustError {
                        error: &e.to_string(),
                    })
                    .into_owned(),
                ),
            };
        }
        let Some(port) = ctx.service::<crate::plugin::SetupSvc>() else {
            return Outcome::Refused(t(Msg::NoSetupPort).into_owned());
        };
        let args = args.trim();
        let words: Vec<_> = args.split_whitespace().collect();
        if port.capability_setup()
            && !matches!(
                words.first(),
                Some(&"automations" | &"hooks" | &"mcp" | &"skills" | &"all")
            )
        {
            if words.as_slice() == ["cancel"] {
                return match port.cancel().await {
                    Ok(text) => Outcome::Said(text),
                    Err(error) => Outcome::Refused(error),
                };
            }
            let root = match working_dir(client.control(), client.root()).await {
                Ok(root) => std::path::PathBuf::from(root),
                Err(error) => return Outcome::Refused(error),
            };
            return match words.as_slice() {
                [] | ["check"] | ["--force"] => match port.check(&root, args == "--force").await {
                    Ok(Some(report)) => {
                        let mut rows: Vec<_> = report
                            .entries
                            .into_iter()
                            .map(|entry| {
                                let verb = if entry.installable { "install" } else { "info" };
                                crate::sheet::Row::new(
                                    format!("/setup {verb} {}", entry.id),
                                    entry.name,
                                )
                                .about(entry.status)
                                .preview(crate::width::wrap(&entry.detail, 56))
                            })
                            .collect();
                        rows.push(crate::sheet::Row::new(
                            "/setup automations",
                            t(Msg::SetupAutomations),
                        ));
                        Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::list(
                            crate::sheet::List::new("setup", t(Msg::SetupCapabilities), rows),
                        )))
                    }
                    Ok(None) => Outcome::Refused(t(Msg::NoSetupPort).into_owned()),
                    Err(error) => Outcome::Refused(error),
                },
                ["info", id] => match port.check(&root, false).await {
                    Ok(Some(report)) => match report.entries.into_iter().find(|e| e.id == *id) {
                        Some(e) => Outcome::Said(format!("{}: {}\n{}", e.name, e.status, e.detail)),
                        None => Outcome::Refused(t(Msg::SetupUsage).into_owned()),
                    },
                    Ok(None) => Outcome::Refused(t(Msg::NoSetupPort).into_owned()),
                    Err(error) => Outcome::Refused(error),
                },
                ["install", id] => match port.plan(&root, id).await {
                    Ok(plan) => {
                        let text = crate::width::wrap(&plan.detail, 56).join("\n");
                        let mut read = crate::sheet::Read::file(
                            "setup",
                            vec![crate::sheet::Piece::new(
                                t(Msg::SetupConfirm),
                                crate::sheet::Tone::Plain,
                            )],
                            &text,
                        );
                        read.action = Some((
                            t(Msg::SetupConfirm).into_owned(),
                            format!("/setup install {} --confirm {}", plan.id, plan.token),
                        ));
                        Outcome::Do(Action::OpenSheet(crate::sheet::Sheet::read(read)))
                    }
                    Err(error) => Outcome::Refused(error),
                },
                ["install", id, "--confirm", token] => {
                    if let Some(ui) = ctx.service::<atomcode_harness::seams::UiSvc>() {
                        ui.say(&t(Msg::SetupWorking));
                    }
                    match port.apply(&root, id, token).await {
                        Ok(text) => Outcome::Said(text),
                        Err(error) => Outcome::Refused(error),
                    }
                }
                _ => Outcome::Refused(t(Msg::SetupUsage).into_owned()),
            };
        }
        let args = args
            .strip_prefix("automations")
            .map(str::trim_start)
            .unwrap_or(args);
        // The common case, and the whole reason this is a question rather than
        // an attempt: on a machine that has run `/setup` once, unfolding the
        // seeds, taking the file lock and rebuilding the graph are all work with
        // nothing behind it.
        if port.installed() {
            return run_setup_skill(client.as_ref(), args);
        }
        // Said before the work, not after: unpacking the embedded seeds is a
        // second of file I/O, and a command that says nothing until it is over
        // reads as one that did nothing.
        let ui = ctx.service::<atomcode_harness::seams::UiSvc>();
        let announce = |line: &str| {
            if let Some(ui) = ui.as_ref() {
                ui.say(line);
            }
        };
        announce(&t(Msg::SetupInstalling));
        let report = match port.install().await {
            Ok(report) => report,
            Err(why) => return Outcome::Refused(why),
        };
        if let Err(why) = reload(ctx).await {
            // The files really are on disk — saying only the failure would have
            // a person run `/setup` twice for nothing.
            return Outcome::Said(
                t(Msg::ReloadFailedAfter {
                    said: report.trim_end(),
                    why: &why,
                })
                .into_owned(),
            );
        }
        announce(report.trim_end());
        run_setup_skill(client.as_ref(), args)
    }
}

/// Hand the name to the agent, which is where the skill actually runs.
///
/// The skill expands into **the person's own message** (`RunSkill` in
/// `harness/plugins/capabilities.rs`): a skill is a prompt somebody wrote to
/// send, so what comes back is an ordinary turn — logged as theirs, answerable,
/// undoable. Asking to send it is all the screen does.
///
/// Not gated on the agent having said it offers `setup`: right after the reload
/// above, what the screen was last *described* as offering is the answer from
/// before it. The agent looks the name up in the catalog it has now and refuses
/// it out loud if it is not there — one honest refusal beats a fresh false one.
fn run_setup_skill(client: &crate::plugin::AgentClient, args: &str) -> Outcome {
    client.invoke("setup", args);
    Outcome::Said(t(Msg::SetupRunningSkill).into_owned())
}

/// The agent's own commands, as its description lists them (`docs/adr/0021`
/// §10): whatever the rows in its tree registered — stopping a team member, say.
/// Run by name through the connection; what one produced comes back on screen.
///
/// Read when asked rather than copied at mount, so what is listed is what the
/// agent on screen was last described as offering.
pub struct AgentCatalogCommands {
    pub client: Arc<crate::plugin::AgentClient>,
}

pub(crate) fn described_command_is_skill(
    command: &atomcode_kernel::agent::CommandDescription,
) -> bool {
    has_usage(command, PMsg::CmdCatalogSkillUsage)
}

/// Whether the agent described `command` with this usage line: skills share one,
/// and so do prompt commands. Checked in both languages, because a description
/// can have arrived just before `/language` changed the screen's locale.
fn has_usage(command: &atomcode_kernel::agent::CommandDescription, usage: PMsg<'static>) -> bool {
    [crate::i18n::Locale::En, crate::i18n::Locale::ZhCn]
        .into_iter()
        .any(|locale| {
            command.usage.as_deref() == Some(crate::i18n::product::t_with(locale, usage).as_ref())
        })
}

/// Where one of the agent's commands belongs in `/help`.
///
/// The agent says what a command does, not how this screen groups it, so the
/// ones this product ships are placed by name. One missing here is listed under
/// [`Category::Other`], and the launcher's test over the whole list fails.
fn agent_category(command: &atomcode_kernel::agent::CommandDescription) -> Category {
    match command.name.as_str() {
        "goal" | "loop" | "policy" | "stop" => Category::Task,
        "init" | "quality" | "worktree" => Category::Code,
        "memory" | "remember" | "forget" => Category::Memory,
        "worklog" => Category::Content,
        "skills" => Category::Extension,
        // What a person installed: a plugin's own, or a command file.
        _ if command.target == atomcode_kernel::agent::CommandTarget::Agent
            || has_usage(command, PMsg::CmdCatalogPromptCommandUsage) =>
        {
            Category::Custom
        }
        _ => Category::Other,
    }
}

pub(crate) fn skill_spelling_notice(
    commands: &[atomcode_kernel::agent::CommandDescription],
    line: &str,
) -> Option<String> {
    let (command, args) = line.trim_start().split_once(char::is_whitespace)?;
    if !command.eq_ignore_ascii_case("/skills") {
        return None;
    }
    let names: Vec<_> = commands
        .iter()
        .filter(|command| described_command_is_skill(command))
        .map(|command| command.name.as_str())
        .collect();
    // Match registry resolution, rather than the menu's case-insensitive search.
    let boundary = atomcode_capabilities::skills::spelling::invocation_boundary(args, |name| {
        names.contains(&name)
            || name
                .strip_prefix("skills:")
                .is_some_and(|bare| names.contains(&bare))
            || (!name.contains(':')
                && names
                    .iter()
                    .filter(|candidate| {
                        candidate.ends_with(&format!(":{}", name.to_ascii_lowercase()))
                    })
                    .count()
                    == 1)
    })?;
    let suggestions =
        atomcode_capabilities::skills::spelling::task_candidates(&boundary, names.iter().copied());
    if suggestions.is_empty() {
        return None;
    }
    let candidates = suggestions
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(
        crate::i18n::product::t(crate::i18n::product::Msg::CmdSkillTaskSpelling {
            word: boundary.word,
            candidates: &candidates,
        })
        .into_owned(),
    )
}

pub(crate) fn catalog_command_starts_turn(
    commands: &[atomcode_kernel::agent::CommandDescription],
    name: &str,
    args: &str,
) -> bool {
    let is_skill = |candidate: &str| {
        let skills = commands
            .iter()
            .filter(|command| described_command_is_skill(command));
        if skills
            .clone()
            .any(|command| command.name.eq_ignore_ascii_case(candidate))
        {
            return true;
        }
        // A colliding skill retains its qualified identity in the catalog,
        // while /skills accepts its unambiguous bare name just like use_skill.
        !candidate.contains(':')
            && skills
                .filter(|command| {
                    command
                        .name
                        .rsplit(':')
                        .next()
                        .is_some_and(|name| name.eq_ignore_ascii_case(candidate))
                })
                .count()
                == 1
    };
    if name.eq_ignore_ascii_case("init") || name.eq_ignore_ascii_case("worklog") {
        commands
            .iter()
            .any(|command| command.name.eq_ignore_ascii_case(name))
    } else if name.eq_ignore_ascii_case("skills") {
        args.split_whitespace().next().is_some_and(is_skill)
    } else {
        is_skill(name)
            || commands.iter().any(|command| {
                command.name.eq_ignore_ascii_case(name)
                    && has_usage(command, PMsg::CmdCatalogPromptCommandUsage)
            })
    }
}

#[async_trait]
impl CommandSet for AgentCatalogCommands {
    fn id(&self) -> &'static str {
        "cmd-agent-catalog"
    }
    /// Commands are visible in help; individual skills remain behind `/skills`.
    fn in_help(&self) -> bool {
        true
    }
    fn commands(&self) -> Vec<Command> {
        let described = self
            .client
            .described()
            .map(|d| d.commands)
            .unwrap_or_default();
        let mut skill_options: Vec<crate::command::CommandOption> = described
            .iter()
            .filter(|c| described_command_is_skill(c))
            .map(|c| crate::command::CommandOption::new(c.name.clone(), c.summary.clone()))
            .collect();
        if !skill_options.is_empty() {
            skill_options.push(crate::command::CommandOption::new(
                "--list",
                crate::i18n::product::t(crate::i18n::product::Msg::CmdSkillsListOption)
                    .into_owned(),
            ));
        }
        described
            .into_iter()
            .filter(|c| !described_command_is_skill(c))
            .map(|c| {
                let is_skills = c.name == "skills";
                // Picking /goal prepares its condition for editing. Its bare
                // status/help behavior remains available on explicit submit.
                let edit_goal = c.name == "goal";
                let category = agent_category(&c);
                Command {
                    name: c.name.into(),
                    about: c.summary.into(),
                    takes: c.usage.map(Into::into),
                    // The agent's own commands carry no aliases.
                    aliases: &[],
                    // `/skills` owns the skill rows as its closed second level;
                    // other agent commands keep their ordinary free-text shape.
                    options: if is_skills {
                        skill_options.clone()
                    } else {
                        Vec::new()
                    },
                    // Picking `/skills` enters that second level. With no skills
                    // installed it remains a bare command and can say so itself.
                    // `require_arg` here stays about the front end's own
                    // judgement (goal, skills with a populated sub-menu). A
                    // command's disk `args: required` declaration is a
                    // separate signal — it decides whether the *dispatch*
                    // refuses a bare run (see `dispatch`), not whether the
                    // *pick* stops on the line. Folding it in would take two
                    // Enters to refuse, which is not what the person meant
                    // by pressing one.
                    require_arg: edit_goal || (is_skills && !skill_options.is_empty()),
                    // The agent's commands are described, not typed with keys.
                    secret_args: false,
                    args_requirement: c.args_requirement,
                    category,
                }
            })
            .collect()
    }
    fn hidden(&self) -> Vec<Command> {
        self.client
            .described()
            .map(|d| d.commands)
            .unwrap_or_default()
            .into_iter()
            .filter(|c| described_command_is_skill(c))
            .map(|c| Command {
                name: c.name.into(),
                about: c.summary.into(),
                takes: c.usage.map(Into::into),
                aliases: &[],
                options: Vec::new(),
                require_arg: false,
                secret_args: false,
                args_requirement: c.args_requirement,
                category: Category::Extension,
            })
            .collect()
    }
    fn starts_turn(&self, name: &str, args: &str) -> bool {
        catalog_command_starts_turn(
            &self
                .client
                .described()
                .map(|d| d.commands)
                .unwrap_or_default(),
            name,
            args,
        )
    }

    async fn run(&self, name: &str, args: &str, _ctx: &Context) -> Outcome {
        self.client.invoke(name, args);
        Outcome::Quiet
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// What `/copy` was asked for.
#[derive(Debug, PartialEq, Eq)]
enum CopyWhat {
    /// Nothing named: the list of the reply's parts, or the whole of a reply
    /// that has none.
    Ask,
    /// The whole reply.
    Reply,
    /// The whole reply, and from now on that without asking.
    AlwaysReply,
    /// Parts of the reply, of this kind.
    Parts(PartKind, Which),
}

/// Which of the parts of one kind.
#[derive(Debug, PartialEq, Eq)]
enum Which {
    Last,
    All,
    /// Part N (1-based), as typed.
    Nth(String),
}

impl CopyWhat {
    /// `None` for a form the command does not take. Case does not matter:
    /// `/copy ALL` and `/copy Code 2` are the same asks.
    ///
    /// Beside it, the last fact the reply is to be read up to — `@N`, which only
    /// the list's own rows write ([`copy_sheet`]).
    fn of(args: &str) -> Option<(Self, Option<u64>)> {
        let words: Vec<String> = args.split_whitespace().map(str::to_lowercase).collect();
        let mut words: Vec<&str> = words.iter().map(String::as_str).collect();
        let as_of = words
            .last()
            .and_then(|word| word.strip_prefix('@'))
            .and_then(|seq| seq.parse().ok());
        if as_of.is_some() {
            words.pop();
        }
        let numbered = |n: &str| n.parse::<usize>().is_ok();
        let what = match words.as_slice() {
            [] => Self::Ask,
            ["msg"] => Self::Reply,
            ["always"] => Self::AlwaysReply,
            ["code"] => Self::Parts(PartKind::Code, Which::Last),
            ["quote"] => Self::Parts(PartKind::Quote, Which::Last),
            // `/copy all` and `/copy N` are the old spellings of the code forms.
            ["code", "all"] | ["all"] => Self::Parts(PartKind::Code, Which::All),
            ["quote", "all"] => Self::Parts(PartKind::Quote, Which::All),
            ["code", n] | [n] if numbered(n) => {
                Self::Parts(PartKind::Code, Which::Nth((*n).to_string()))
            }
            ["quote", n] if numbered(n) => {
                Self::Parts(PartKind::Quote, Which::Nth((*n).to_string()))
            }
            _ => return None,
        };
        Some((what, as_of))
    }
}

/// Whether a bare `/copy` puts up its list. On unless the settings say off.
fn copy_picker_on(settings: &crate::settings::SettingsView) -> bool {
    !settings
        .rows()
        .iter()
        .any(|row| row.id == crate::settings::COPY_PICKER && row.value == "false")
}

/// What a `/copy` decided, before anything is handed to the clipboard.
enum CopyOutcome {
    /// The command cannot be answered: the words say why.
    Refused(String),
    /// The text to copy and the words to say about it.
    Ready { text: String, said: String },
    /// There is more than one thing to take: the list to pick from.
    Pick(crate::sheet::Sheet),
}

/// The text a `/copy` asks for, read from the conversation — as it stood at
/// `as_of`, when a row of the list is what asks. `can_skip`: there is a setting
/// to turn the list off with.
///
/// Deliberately does NOT touch the clipboard: this runs while the client's lock
/// is held, and the clipboard write is terminal I/O. The caller does that part
/// after the lock is released.
fn copy_text(
    events: &[atomcode_kernel::session::LoggedEvent],
    what: CopyWhat,
    as_of: Option<u64>,
    can_skip: bool,
) -> CopyOutcome {
    let events = match as_of {
        Some(seq) => {
            let upto = events.iter().rposition(|e| e.seq <= seq);
            events.get(..upto.map_or(0, |at| at + 1)).unwrap_or(events)
        }
        None => events,
    };
    let reply = last_reply(events);
    let (kind, which) = match what {
        CopyWhat::Parts(kind, which) => (kind, which),
        whole => {
            if reply.is_empty() {
                return CopyOutcome::Refused(t(Msg::CopyNothingYet).into_owned());
            }
            if whole == CopyWhat::Ask {
                let parts = reply_parts(&reply);
                if let (false, Some(last)) = (parts.is_empty(), events.last()) {
                    return CopyOutcome::Pick(copy_sheet(&reply, &parts, last.seq, can_skip));
                }
            }
            let (lines, chars) = (reply.lines().count(), reply.chars().count());
            let said = match whole {
                CopyWhat::AlwaysReply => t(Msg::CopiedReplyAlways { lines, chars }),
                _ => t(Msg::CopiedReply { lines, chars }),
            }
            .into_owned();
            return CopyOutcome::Ready { text: reply, said };
        }
    };
    let quote = kind == PartKind::Quote;
    let parts: Vec<String> = reply_parts(&reply)
        .into_iter()
        .filter(|part| part.kind == kind)
        .map(|part| part.text)
        .collect();
    let count = parts.len();
    if count == 0 {
        return CopyOutcome::Refused(t(Msg::CopyNoBlocks { quote }).into_owned());
    }
    let one = |n: usize| parts.get(n.wrapping_sub(1)).map(|part| (part.clone(), n));
    let (text, n) = match which {
        Which::All => (parts.join("\n\n"), None),
        // The last one, as the classic screen does: in an answer that builds up
        // to it, the last block is the one to run.
        Which::Last => (parts[count - 1].clone(), Some(count)),
        Which::Nth(asked) => match asked.parse().ok().and_then(one) {
            Some((part, n)) => (part, Some(n)),
            None => {
                return CopyOutcome::Refused(
                    t(Msg::CopyNoSuchBlock {
                        quote,
                        count,
                        asked: &asked,
                    })
                    .into_owned(),
                )
            }
        },
    };
    let (lines, chars) = (text.lines().count(), text.chars().count());
    let said = match n {
        Some(n) => t(Msg::CopiedBlock {
            quote,
            n,
            lines,
            chars,
        }),
        None => t(Msg::CopiedBlocks {
            quote,
            count,
            lines,
            chars,
        }),
    }
    .into_owned();
    CopyOutcome::Ready { text, said }
}

/// The list a bare `/copy` puts up: the whole reply, then each part in the order
/// it appears, each row the command that copies it.
///
/// Every row carries `@seq`, the last fact the list was made from: the model can
/// answer again while the list is up, and "code block 2" has to stay the one on
/// the row rather than become the new reply's second.
fn copy_sheet(reply: &str, parts: &[ReplyPart], seq: u64, can_skip: bool) -> crate::sheet::Sheet {
    use crate::sheet::{List, Piece, Row, Sheet, Tone};
    let row = |ask: String, label: String, size: Cow<'static, str>, text: &str| {
        Row::new(format!("/copy {ask} @{seq}"), label)
            .figures(vec![Piece::new(size, Tone::Muted)])
            .preview(
                text.lines()
                    .filter(|line| !line.trim().is_empty())
                    .take(COPY_PREVIEW_LINES)
                    .map(str::to_string)
                    .collect(),
            )
    };
    let mut rows = vec![row(
        "msg".into(),
        t(Msg::CopyPickReply).into_owned(),
        t(Msg::CopyPickReplySize {
            lines: reply.lines().count(),
            chars: reply.chars().count(),
        }),
        reply,
    )];
    let (mut codes, mut quotes) = (0, 0);
    for part in parts {
        let lines = part.text.lines().count();
        let (ask, size) = match part.kind {
            PartKind::Code => {
                codes += 1;
                let lang = crate::text::for_screen(&part.lang);
                let size = t(Msg::CopyPickCode { lang: &lang, lines }).into_owned();
                (format!("code {codes}"), size.into())
            }
            PartKind::Quote => {
                quotes += 1;
                (format!("quote {quotes}"), t(Msg::CopyPickQuote { lines }))
            }
        };
        let first = part.text.lines().find(|line| !line.trim().is_empty());
        let label = crate::text::for_screen(first.unwrap_or_default().trim()).into_owned();
        rows.push(row(ask, label, size, &part.text));
    }
    if can_skip {
        rows.push(
            Row::new(
                format!("/copy always @{seq}"),
                t(Msg::CopyPickAlways).into_owned(),
            )
            .about(t(Msg::CopyPickAlwaysAbout)),
        );
    }
    Sheet::list(List::new("copy", t(Msg::CopyPickTitle), rows).legend(t(Msg::CopyPickLegend)))
}

/// How many lines of the row under the cursor the `/copy` list shows below it.
const COPY_PREVIEW_LINES: usize = 4;

/// What the model said in the last turn: every assistant message after the
/// last thing the person said, in order, blank-line separated and trimmed.
/// Not just the final message — an answer that wrote its code, ran a tool and
/// then summed up would otherwise lose the code — and not the tool output,
/// which is the tools' words, not the reply. Empty before anything was said.
///
/// "The last thing the person said" is a user message the person wrote: the
/// projection also puts user-role messages *inside* a turn — a todo reminder,
/// a nudge, a peer's note, the carrier of a tool's images (all `synthetic`),
/// and the marker a cancel leaves after the partial reply. Counting those as
/// the turn's start cut the reply short, or left nothing to copy right after
/// an Esc with the partial answer on screen.
fn last_reply(events: &[atomcode_kernel::session::LoggedEvent]) -> String {
    let messages = derive_messages(events);
    let from = messages
        .iter()
        .rposition(|m| m.role == Role::User && !m.synthetic && !m.is_user_interruption())
        .map_or(0, |at| at + 1);
    messages[from..]
        .iter()
        .filter(|m| m.role == Role::Assistant)
        .map(|m| m.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The parts of a reply that were written to be taken out of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartKind {
    Code,
    Quote,
}

/// One of them, as it is copied: without its fences, or without its `>`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReplyPart {
    kind: PartKind,
    /// What the fence names, for a code block that names one.
    lang: String,
    text: String,
}

/// The fenced code blocks and the quotes in `text`, in the order they appear.
///
/// A line is one or the other by the renderer's own reading
/// ([`crate::markdown::CodeFence`], [`crate::markdown::quoted`]), so what is
/// offered is what is on screen as a block. An unclosed fence still counts: a
/// model that stopped mid-block wrote the part a person wants to run, and
/// refusing to copy it because the closing line never arrived is the wrong
/// answer. A quote is a run of `>` lines; a fence inside one is part of it.
/// Blank parts are left out; there is nothing to copy.
fn reply_parts(text: &str) -> Vec<ReplyPart> {
    use crate::markdown::{quoted, CodeFence};
    let mut parts = Vec::new();
    let mut keep = |kind, lang: String, lines: Vec<String>| {
        let text = lines.join("\n");
        // A quote's empty `>` lines at either end are its padding. Code keeps
        // its own: they are the file's.
        let text = match kind {
            PartKind::Quote => text.trim_matches('\n').to_string(),
            PartKind::Code => text,
        };
        if !text.trim().is_empty() {
            parts.push(ReplyPart { kind, lang, text });
        }
    };
    let mut code: Option<(CodeFence, usize, String, Vec<String>)> = None;
    let mut quote: Vec<String> = Vec::new();
    for line in text.lines() {
        let body = line.trim();
        if let Some((opener, indent, _, lines)) = &mut code {
            if !opener.closes(body) {
                lines.push(outdented(line, *indent));
            } else if let Some((_, _, lang, lines)) = code.take() {
                keep(PartKind::Code, lang, lines);
            }
            continue;
        }
        if let Some(said) = quoted(body) {
            quote.push(said.to_string());
            continue;
        }
        keep(PartKind::Quote, String::new(), std::mem::take(&mut quote));
        if let Some((opener, rest)) = CodeFence::opens(body) {
            let indent = line.chars().take_while(|c| c.is_whitespace()).count();
            let lang = rest.split_whitespace().next().unwrap_or("").to_string();
            code = Some((opener, indent, lang, Vec::new()));
        }
    }
    keep(PartKind::Quote, String::new(), quote);
    if let Some((_, _, lang, lines)) = code {
        keep(PartKind::Code, lang, lines);
    }
    parts
}

/// A code line without the indent its fence stands at: a block inside a list
/// item is written that much further in, and those columns are the list's, not
/// the code's.
fn outdented(line: &str, indent: usize) -> String {
    let extra = line
        .chars()
        .take(indent)
        .take_while(|c| c.is_whitespace())
        .count();
    line.chars().skip(extra).collect()
}

/// The conversation as markdown: who said what, in order, with tool traffic
/// left out. What is saved is read somewhere else — an editor, a review, an
/// issue — so it is the conversation, not this screen's rendering of it.
/// What `/whoami` says: the name, then what is worth showing beside it, then
/// where the thing that says so is kept.
///
/// The path is its own line and the last one. The question it answers comes
/// **after** the answer above reads wrong — which file do I delete, which one
/// did I copy to the other machine — so it must not push the name off the
/// first line. A host that signs in some other way sends nothing and this says
/// nothing; the path is folded to `~` like every other path on this screen.
fn whoami_lines(who: String, detail: Option<String>, stored_at: Option<String>) -> String {
    let mut said = match detail {
        Some(detail) => format!("{who} · {detail}"),
        None => who,
    };
    if let Some(path) = stored_at.filter(|path| !path.trim().is_empty()) {
        said.push('\n');
        said.push_str(&t(Msg::WhoAmIStoredAt {
            path: &crate::text::collapse_home(&path),
        }));
    }
    said
}

fn as_markdown(events: &[atomcode_kernel::session::LoggedEvent]) -> String {
    let mut out = String::new();
    for message in derive_messages(events) {
        let who = match message.role {
            Role::User => t(Msg::MarkdownUser),
            Role::Assistant => t(Msg::MarkdownAssistant),
            Role::System | Role::Tool => continue,
        };
        if message.text.trim().is_empty() {
            continue;
        }
        out.push_str(&who);
        out.push_str("\n\n");
        out.push_str(message.text.trim_end());
        out.push_str("\n\n");
    }
    out
}

// `builtin()` used to live here and mount all five sets at once. It is gone on
// purpose: with each set a row, a function that mounted "the usual five" would
// be a second answer to "what commands does a screen have", and the second
// answer is the one that goes stale. See `crate::rows::SCREEN`.

/// The `/import` command set: another agent's assets, and where each stands.
pub struct ImportCommands;

fn import_catalogue() -> Vec<Command> {
    vec![Command::said("import", t(Msg::CmdAboutImport)).with_category(Category::Content)]
}

/// `CommandSet` is an `#[async_trait]` trait (`command.rs:296`), so the impl
/// needs the attribute too — without it the `async fn` in the trait does not
/// match the desugared signature. `async_trait` is already imported in this
/// file (`commands.rs:14`), so nothing else is needed.
#[async_trait]
impl CommandSet for ImportCommands {
    fn id(&self) -> &'static str {
        "cmd-import"
    }
    fn commands(&self) -> Vec<Command> {
        import_catalogue()
    }
    async fn run(&self, _name: &str, args: &str, ctx: &Context) -> Outcome {
        let Some(port) = ctx.service::<crate::plugin::MigrationSvc>() else {
            return Outcome::Refused(t(Msg::NoMigrationPort).into_owned());
        };
        let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
            return Outcome::Refused(t(Msg::NoHost).into_owned());
        };
        let project = match working_dir(client.control(), client.root()).await {
            Ok(project) => project,
            Err(reason) => return Outcome::Refused(reason),
        };
        let report = match port.report(std::path::Path::new(&project)).await {
            Ok(report) => report,
            Err(error) => return Outcome::Refused(error),
        };

        // **多源才问**（Codex 的做法，`codex-rs/tui/src/external_agent_config_
        // migration/flow.rs:300`）：先检测**全部**来源，只把**检测到东西的**
        // 来源放进选择屏；只有一个来源时**不打扰**用户，直接进面板。
        //
        // 问「你要导入 Claude Code 还是 Codex」而用户只装了一个，是白问一遍
        // —— Codex 的 `detected_sources.len() == 1` 分支正是为此。
        let found: Vec<_> = report
            .sources
            .iter()
            .filter(|source| !source.assets.is_empty())
            .collect();
        let requested = args.trim();
        if !requested.is_empty() {
            return match found.iter().find(|source| source.source_id == requested) {
                Some(source) => Outcome::Do(crate::keymap::Action::OpenSheet(
                    crate::sheet::Sheet::list(import_list(source)),
                )),
                None => Outcome::Refused(t(Msg::MigrationSourceUnavailable).into_owned()),
            };
        }
        if found.is_empty() {
            // The **product** table: the CLI says the same sentence, and one
            // thing must not be said two ways.
            use crate::i18n::product::{t as pt, Msg as PMsg};
            return Outcome::Said(pt(PMsg::MigrationReportEmpty).into_owned());
        }
        if found.len() > 1 {
            let rows: Vec<crate::sheet::Row> = found
                .iter()
                .map(|source| {
                    crate::sheet::Row::new(
                        format!("/import {}", source.source_id),
                        source.display_name.clone(),
                    )
                    .about(format!(
                        "{} {}",
                        source.assets.len(),
                        t(Msg::MigrationAssetsCount)
                    ))
                })
                .collect();
            return Outcome::Do(crate::keymap::Action::OpenSheet(crate::sheet::Sheet::list(
                crate::sheet::List::new("import-source", t(Msg::MigrationPickSource), rows),
            )));
        }

        // One source: its assets are the list.
        Outcome::Do(crate::keymap::Action::OpenSheet(crate::sheet::Sheet::list(
            import_list(&found[0]),
        )))
    }
}

/// The assets of one source, as a list the person can walk.
///
/// **This is a bottom sheet (`crate::sheet`), not an overlay.** `overlay.rs`'s
/// own module note says it: a modal is "a flow rather than a list", and a
/// list to pick from is the bottom sheet, which rises from the foot of the
/// screen like every other working panel instead of covering the
/// conversation.
///
/// The sheet gives us, for free: a cursor (↑/↓/PgUp/PgDn/Home/End), a filter
/// box, and — the reason we want a sheet rather than a text dump —
/// **`Row::preview`**: the lines shown under the list when the cursor rests on
/// a row (`sheet.rs:127`). So "expand one item to read what it says" is the
/// existing shape, not something to invent.
fn import_list(source: &crate::migration::MigrationSourceView) -> crate::sheet::List {
    let mut rows: Vec<crate::sheet::Row> = Vec::new();
    for asset in &source.assets {
        let status = crate::migration::status_word(asset.status);
        rows.push(
            crate::sheet::Row::new("", asset.name.clone())
                .about(format!("[{status}] {}", asset.detail))
                // The preview is what the row's own sentence says, in full —
                // the `about` is the short form.
                .preview(vec![asset.detail.clone()]),
        );
    }
    crate::sheet::List::new("import", t(Msg::MigrationReportTitle), rows)
        .summary(vec![crate::sheet::Piece::new(
            t(Msg::MigrationSummaryLine {
                source: &source.display_name,
                count: source.assets.len(),
            }),
            crate::sheet::Tone::Plain,
        )])
        .empty(t(Msg::MigrationNoAssets))
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn import_source_selection_uses_the_current_project() {
        use crate::migration::{
            AssetStatusView, Migration, MigrationAssetView, MigrationReportView,
            MigrationSourceView,
        };
        #[derive(Default)]
        struct Port(std::sync::Mutex<Vec<std::path::PathBuf>>);
        #[async_trait]
        impl Migration for Port {
            async fn report(
                &self,
                project: &std::path::Path,
            ) -> Result<MigrationReportView, String> {
                self.0.lock().unwrap().push(project.to_owned());
                Ok(MigrationReportView {
                    sources: ["codex", "opencode"]
                        .into_iter()
                        .map(|id| MigrationSourceView {
                            source_id: id.into(),
                            display_name: id.into(),
                            assets: vec![MigrationAssetView {
                                name: format!("{id}-asset"),
                                status: AssetStatusView::Actionable,
                                detail: "details".into(),
                            }],
                        })
                        .collect(),
                })
            }
        }
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .extend(["/first", "/after-cd"].map(|dir| {
                Ok(HostReply::Context {
                    window: 0,
                    used: 0,
                    model: String::new(),
                    working_dir: dir.into(),
                    persona: None,
                    system_prompt: None,
                })
            }));
        let (app, _, commands) = following(&host);
        let port = Arc::new(Port::default());
        let _ = app
            .context()
            .provide::<crate::plugin::MigrationSvc>(port.clone());
        let _ = commands.add(Arc::new(ImportCommands));

        let picker = sheet_of(commands.dispatch("/import", &app.context()).await);
        let crate::sheet::Page::List(list) = picker.page else {
            panic!("expected source picker");
        };
        assert_eq!(list.rows.len(), 2);

        let report = sheet_of(commands.dispatch(&list.rows[1].value, &app.context()).await);
        let crate::sheet::Page::List(list) = report.page else {
            panic!("expected asset list");
        };
        assert_eq!(list.id, "import");
        assert_eq!(list.rows[0].label, "opencode-asset");
        assert_eq!(
            *port.0.lock().unwrap(),
            ["/first", "/after-cd"].map(std::path::PathBuf::from)
        );
    }

    #[test]
    fn the_import_list_carries_each_asset_of_the_source() {
        let source = crate::migration::MigrationSourceView {
            source_id: "claude-code".into(),
            display_name: "Claude Code".into(),
            assets: vec![crate::migration::MigrationAssetView {
                name: "web-access".into(),
                status: crate::migration::AssetStatusView::Active,
                detail: "Read directly".into(),
            }],
        };
        let list = super::import_list(&source);
        let rows = list.rows;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "web-access");
        // The status word is part of what the row means.
        // The status word comes from the message table, so the criterion
        // compares against the table — not against a literal that would
        // only hold in one locale.
        let active = crate::migration::status_word(crate::migration::AssetStatusView::Active);
        assert!(
            rows[0].about.contains(&active),
            "{:?} should mention {active:?}",
            rows[0].about
        );
        // The preview is the row's own sentence, in full — that is what
        // "expand one item to read it" shows.
        assert_eq!(rows[0].preview, vec!["Read directly".to_string()]);
    }

    #[test]
    fn an_import_list_with_no_assets_says_so() {
        let source = crate::migration::MigrationSourceView {
            source_id: "codex".into(),
            display_name: "Codex".into(),
            assets: vec![],
        };
        let list = super::import_list(&source);
        assert!(!list.empty.trim().is_empty());
    }

    use super::*;
    #[tokio::test]
    async fn spec_picker_reviews_original_text_before_offering_a_mutation() {
        let host = Arc::new(Recording::default());
        let (app, _, all) = following(&host);
        host.replies.lock().unwrap().extend([
            Ok(HostReply::TaskSpecs{value:serde_json::json!({"items":[{"seq":12,"at":1700000000000u64,"bytes":24,"preview":"MUST NOT change API","pinned":false}],"pinned_bytes":0,"budget_bytes":8192})}),
            Ok(HostReply::TaskSpecs{value:serde_json::json!({"seq":12,"text":"MUST NOT change API\nlet exact = 42;","pinned":false,"bytes":35,"pinned_bytes":0,"budget_bytes":8192})}),
        ]);
        let listed = sheet_of(all.dispatch("/spec", &app.context()).await);
        let crate::sheet::Page::List(list) = listed.page else {
            panic!("message list")
        };
        assert_eq!(list.rows[0].value, "/spec show 12");
        let reviewed = sheet_of(all.dispatch(&list.rows[0].value, &app.context()).await);
        let crate::sheet::Page::Read(read) = reviewed.page else {
            panic!("original review")
        };
        assert_eq!(
            read.lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>(),
            vec!["MUST NOT change API", "let exact = 42;"]
        );
        assert_eq!(read.action.as_ref().unwrap().1, "/spec pin 12");
        assert_eq!(
            host.asked.lock().unwrap().len(),
            2,
            "review does not automatically pin"
        );
    }

    #[tokio::test]
    async fn patch_command_preserves_file_bytes_and_only_pastes_a_reference() {
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        client.status("lead", atomcode_kernel::agent::AgentStatus::Idle);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("补丁 with spaces.patch");
        let bytes = b"--- a/f\r\n+++ b/f\r\n@@ -1 +1 @@\r\n-old\r\n+new\r\n";
        std::fs::write(&path, bytes).unwrap();
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::PatchImported {
                reference: "short-reference".into(),
            }));
        let result = all
            .dispatch(&format!("/patch \"{}\"", path.display()), &app.context())
            .await;
        match result {
            Outcome::Do(Action::Paste(text)) => {
                assert!(text.contains("short-reference"));
                assert!(!text.contains("--- a/f"));
            }
            other => panic!("expected reference draft: {other:?}"),
        }
        assert!(
            matches!(host.asked.lock().unwrap().last(), Some(HostCommand::ImportPatch { session, bytes: actual }) if session == "lead" && actual == bytes)
        );
    }

    /// The sheet a command put up at the foot of the screen.
    fn sheet_of(outcome: Outcome) -> crate::sheet::Sheet {
        match outcome {
            Outcome::Do(Action::OpenSheet(sheet)) => sheet,
            other => panic!("a sheet: {other:?}"),
        }
    }

    /// What that sheet shows, drawn by the module that draws it.
    fn sheet_text(sheet: &crate::sheet::Sheet) -> String {
        use crate::module::View;
        let moment = crate::moment::Moment {
            sheet: Some(sheet.clone()),
            ..Default::default()
        };
        let vp = crate::moment::Viewport::new(crate::frame::Rect::sized(100, 40), &moment);
        crate::modules::sheet::SheetView::render(&crate::modules::sheet::State, &vp)
            .iter()
            .map(|line| line.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn press(sheet: &mut crate::sheet::Sheet, key: crate::surface::Key) -> crate::sheet::Step {
        crate::sheet::key(
            sheet,
            crate::surface::KeyPress::plain(key),
            crate::sheet::READ_ROWS,
        )
    }

    /// A host that answers from a script and keeps what it was asked.
    #[derive(Default)]
    struct Recording {
        asked: std::sync::Mutex<Vec<HostCommand>>,
        replies: std::sync::Mutex<std::collections::VecDeque<Result<HostReply, HostError>>>,
    }

    #[async_trait]
    impl atomcode_host_api::HostControl for Recording {
        async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
            self.asked.lock().unwrap().push(command);
            self.replies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(Ok(HostReply::Done))
        }
        fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<atomcode_host_api::HostEvent> {
            tokio::sync::mpsc::unbounded_channel().1
        }
    }

    /// A stale undo is said in words, not as the contract's Debug text: the
    /// person was shown `Stale { current: 94956 }` and could do nothing with it.
    #[test]
    fn a_stale_refusal_is_a_sentence() {
        let said = refusal(HostError::Stale { current: 94956 });
        assert_eq!(said, t(Msg::HostStale));
        assert!(!said.contains("Stale") && !said.contains("94956"), "{said}");
    }

    /// A kept job's id goes through the same fence as every other id.
    ///
    /// **One place, not two.** The sentence that says a job was kept is
    /// `refusal`'s, and `/work drop` falls through to it — so there is one
    /// fence to agree on, and no second copy of it that can drift.
    ///
    /// **The whole id, not just a part of it.** Cleaning strips the escape
    /// sequence; it must not strip the id along with it — a job the person
    /// cannot name is a job they cannot look up again.
    #[test]
    fn a_kept_job_is_said_with_its_id_cleaned() {
        let said = refusal(HostError::BackgroundJobKept {
            job_id: "bg-\u{1b}[31m4".into(),
        });
        assert!(
            !said.contains('\u{1b}'),
            "the escape sequence does not reach the screen: {said:?}"
        );
        assert!(
            said.contains("bg-4"),
            "and the id is still whole — the escape was stripped, not the id: {said}"
        );
    }

    /// A session id is foreign text too, so it gets the same two layers.
    ///
    /// **`t_verbatim` first.** The braces must survive: an id that came back
    /// with `{user_dir}` filled in would be a session the screen had renamed,
    /// and the person would look for a conversation that never existed. This
    /// is the difference `t` and `t_verbatim` exist to keep.
    ///
    /// **Then the fence.** An escape sequence in an id is foreign text like
    /// any other and must not reach the screen — while the id around it stays
    /// whole, because a session nobody can name is one they cannot go back to.
    #[test]
    fn a_session_in_use_is_said_with_its_id_as_it_came() {
        let said = refusal(HostError::SessionInUse {
            id: "s-{user_dir}-\u{1b}[31m5".into(),
        });
        assert!(
            !said.contains('\u{1b}'),
            "the escape sequence does not reach the screen: {said:?}"
        );
        assert!(
            said.contains("s-{user_dir}-5"),
            "the braces are left alone and the id is still whole: {said}"
        );
    }

    /// What `/help` put up, and the list on the page it is showing.
    async fn help_opened(all: &Commands, line: &str) -> (crate::sheet::Sheet, crate::sheet::List) {
        let sheet = sheet_of(all.dispatch(line, &bare().context()).await);
        let crate::sheet::Page::List(list) = sheet.page.clone() else {
            panic!("a list");
        };
        (sheet, list)
    }

    /// `/help` is a panel: every command under its own group, name first and
    /// what it does beside it. What a command takes is written out for the row
    /// under the cursor only; hidden commands stay out.
    #[tokio::test]
    async fn help_lists_every_command_under_its_group() {
        let all = builtin_for_test();
        let (sheet, list) = help_opened(&all, "/help").await;
        let mut listed = all.all();
        listed.sort_by_key(|c| c.category);
        let expected: Vec<(Option<String>, String, String)> = listed
            .iter()
            .map(|c| {
                (
                    Some(c.category.title().into_owned()),
                    format!("/{}", c.display_name()),
                    c.about.to_string(),
                )
            })
            .collect();
        let shown: Vec<(Option<String>, String, String)> = list
            .rows
            .iter()
            .map(|r| (r.group.clone(), r.label.clone(), r.about.clone()))
            .collect();
        assert_eq!(shown, expected);
        assert!(shown.iter().any(|(_, label, _)| label.starts_with("/help")));
        assert!(
            shown.iter().all(|(_, label, _)| label != "/look"),
            "hidden commands are not listed"
        );
        let groups = list
            .entries()
            .iter()
            .filter(|e| matches!(e, crate::sheet::Entry::Group(_)))
            .count();
        assert_eq!(
            groups,
            listed.chunk_by(|a, b| a.category == b.category).count(),
            "each group once"
        );
        let resume = list.rows.iter().find(|r| r.value == "/resume").unwrap();
        assert!(
            resume.preview[0].starts_with("/resume ["),
            "what it takes: {:?}",
            resume.preview
        );
        assert!(
            sheet_text(&sheet).contains("https://"),
            "where the docs are"
        );
    }

    /// The commands a person installed are on a page of their own, which says
    /// how to make one while there are none. `/help commands` opens it.
    #[tokio::test]
    async fn help_keeps_a_persons_own_commands_on_their_own_page() {
        struct Own;
        #[async_trait]
        impl CommandSet for Own {
            fn id(&self) -> &'static str {
                "cmd-own"
            }
            fn commands(&self) -> Vec<Command> {
                vec![Command::said("ship-check", "before\n  a release".into())
                    .with_category(Category::Custom)]
            }
            async fn run(&self, _name: &str, _args: &str, _ctx: &Context) -> Outcome {
                Outcome::Quiet
            }
        }
        let all = builtin_for_test();
        let (_, none) = help_opened(&all, "/help commands").await;
        assert!(none.rows.is_empty());
        assert!(none.empty.contains("commands/"), "{}", none.empty);

        all.add(Arc::new(Own)).unwrap();
        let (_, own) = help_opened(&all, "/help commands").await;
        let names: Vec<&str> = own.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(names, ["/ship-check"]);
        assert_eq!(own.rows[0].about, "before a release", "one row, one line");
        let (_, shipped) = help_opened(&all, "/help").await;
        assert!(shipped.rows.iter().all(|r| r.label != "/ship-check"));
    }

    /// The shortcuts page is the `/keys` table, all of it, in both languages:
    /// a line the page could not read would be a key nobody is told about.
    #[tokio::test]
    async fn help_lists_every_shortcut_the_keys_table_has() {
        let (_, page) = help_opened(&builtin_for_test(), "/help keys").await;
        assert!(page.rows.len() > 30);
        assert!(
            page.rows.iter().all(|r| r.value.is_empty()),
            "a key is not a command to put on the line"
        );
        for locale in [crate::i18n::Locale::En, crate::i18n::Locale::ZhCn] {
            let table = crate::i18n::t_with(locale, Msg::KeysHelp);
            let rows = key_rows(&table);
            let lines = table.lines().filter(|l| l.starts_with("    ")).count();
            assert_eq!(rows.len(), lines);
            assert!(rows.iter().all(|r| {
                !r.about.is_empty() && r.group.as_deref().is_some_and(|g| !g.contains('─'))
            }));
            let quit = rows.iter().find(|r| r.label == "Ctrl+Z").unwrap();
            assert!(quit.about.contains("fg"), "{quit:?}");
        }
    }

    /// `/keys` speaks the classic two-column table — tuix's layout, with THIS
    /// screen's real keys. The per-locale wording is pinned in the i18n crate's
    /// own tests: flipping the locale here would race every other test in this
    /// binary, because `set_locale` is process-global.
    #[test]
    fn keys_help_is_the_classic_two_column_table() {
        let body = t(Msg::KeysHelp).into_owned();
        let first = body
            .lines()
            .find(|l| !l.trim().is_empty())
            .expect("a header line");
        assert!(
            first.starts_with("  ") && !first.trim().is_empty(),
            "header: {body}"
        );
        let sections = body
            .lines()
            .filter(|l| l.starts_with("  ── ") && l.ends_with(" ──"))
            .count();
        assert!(
            sections >= 5,
            "five sections expected, got {sections}:\n{body}"
        );
        for key in [
            "Ctrl+O / Alt+R",
            "Ctrl+T",
            "Ctrl+L",
            "Ctrl+G / /mouse",
            "Ctrl+P / Ctrl+N",
            "Ctrl+R",
            "Shift+Tab",
            "Esc Esc",
        ] {
            assert!(body.contains(key), "missing {key}:\n{body}");
        }
        assert!(
            body.contains("HiShell"),
            "HiShell's history-key exception must be discoverable in /keys"
        );
        assert!(body.contains("browser terminals") || body.contains("网页终端"));
        // 旧散文形态的行内分隔（` · `）不再出现：现在是逐行两列。
        assert!(
            !body.contains(" · "),
            "the prose form is gone, rows are two-column:\n{body}"
        );
    }

    /// Dynamic commands may enter help while individual skills stay out.
    #[tokio::test]
    async fn help_leaves_the_agents_catalog_to_the_menu() {
        // The real catalog now opts dynamic commands into help.
        let real = AgentCatalogCommands {
            client: Arc::new(crate::plugin::AgentClient::default()),
        };
        assert!(real.in_help(), "动态 command 进入 /help");

        // ……/help 端到端不列技能,菜单照旧给得出。
        struct Catalog;
        #[async_trait]
        impl CommandSet for Catalog {
            fn id(&self) -> &'static str {
                "cmd-agent-catalog"
            }
            fn in_help(&self) -> bool {
                false
            }
            fn commands(&self) -> Vec<Command> {
                vec![Command::said("playwright-best-practices", "a skill".into())]
            }
            async fn run(&self, _name: &str, _args: &str, _ctx: &Context) -> Outcome {
                Outcome::Quiet
            }
        }
        let c = Arc::new(Commands::new());
        c.add(Arc::new(ScreenCommands)).unwrap();
        c.add(Arc::new(Catalog)).unwrap();
        c.add(Arc::new(HelpCommands { all: c.clone() })).unwrap();
        for line in ["/help", "/help commands"] {
            let (_, list) = help_opened(&c, line).await;
            assert!(
                list.rows
                    .iter()
                    .all(|r| !r.label.contains("playwright-best-practices")),
                "{line}: {:?}",
                list.rows
            );
        }
        assert!(
            c.matching("play")
                .iter()
                .any(|x| x.name == "playwright-best-practices"),
            "菜单仍然给得出技能"
        );
    }

    #[test]
    fn a_standalone_plugin_command_is_in_the_menu_and_help() {
        let _locale = crate::i18n::test_lock();
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead".into(),
            commands: vec![atomcode_kernel::agent::CommandDescription {
                name: "tidy".into(),
                summary: "plugin tidy command".into(),
                usage: Some(
                    crate::i18n::product::t(
                        crate::i18n::product::Msg::CmdCatalogPromptCommandUsage,
                    )
                    .into_owned(),
                ),
                target: atomcode_kernel::agent::CommandTarget::Session,
                ..Default::default()
            }],
            ..Default::default()
        });
        let set = Arc::new(AgentCatalogCommands { client });
        assert!(set.starts_turn("tidy", "task"));
        assert!(!set.starts_turn("skills", "tidy task"));
        assert!(set.hidden().is_empty());
        let commands = Commands::new();
        commands.add(set).unwrap();
        assert!(commands.matching("tidy").iter().any(|c| c.name == "tidy"));
        assert!(commands
            .help_listed()
            .iter()
            .any(|c| c.name == "tidy" && c.about == "plugin tidy command"));
    }

    #[test]
    fn a_colliding_command_and_skill_have_separate_menu_entries() {
        let _locale = crate::i18n::test_lock();
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        let described =
            |name: &str, summary: &str, usage| atomcode_kernel::agent::CommandDescription {
                name: name.into(),
                summary: summary.into(),
                usage: Some(crate::i18n::product::t(usage).into_owned()),
                target: atomcode_kernel::agent::CommandTarget::Session,
                ..Default::default()
            };
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead".into(),
            commands: vec![
                described(
                    "skills",
                    "skill gateway",
                    crate::i18n::product::Msg::CmdCatalogSkillsUsage,
                ),
                described(
                    "plugin:changelog",
                    "SKILL",
                    crate::i18n::product::Msg::CmdCatalogSkillUsage,
                ),
                described(
                    "changelog",
                    "COMMAND",
                    crate::i18n::product::Msg::CmdCatalogPromptCommandUsage,
                ),
            ],
            ..Default::default()
        });
        let set = AgentCatalogCommands { client };
        let shown = set.commands();
        assert_eq!(
            shown.iter().find(|c| c.name == "changelog").unwrap().about,
            "COMMAND"
        );
        let skills = shown.iter().find(|c| c.name == "skills").unwrap();
        assert_eq!(skills.options.len(), 2);
        assert_eq!(skills.options[0].value, "plugin:changelog");
        assert!(set.starts_turn("skills", "changelog task"));
        assert!(set.starts_turn("skills", "plugin:changelog task"));
        assert!(set.starts_turn("changelog", "task"));
        assert!(!set.starts_turn("skills", "unknown task"));
    }

    #[test]
    fn picking_goal_leaves_room_for_its_condition() {
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead".into(),
            commands: vec![atomcode_kernel::agent::CommandDescription {
                name: "goal".into(),
                usage: Some("[condition]".into()),
                summary: "Work toward a goal".into(),
                target: atomcode_kernel::agent::CommandTarget::Session,
                ..Default::default()
            }],
            ..Default::default()
        });
        let set = AgentCatalogCommands { client };
        let goal = set
            .commands()
            .into_iter()
            .find(|c| c.name == "goal")
            .unwrap();
        assert!(
            goal.require_arg,
            "a menu pick must complete instead of dispatching"
        );
        assert!(
            goal.takes.is_some(),
            "completion leaves a space for the condition"
        );
        assert!(goal.options.is_empty(), "the condition is free text");
    }

    #[test]
    fn skills_are_a_second_level_menu_and_stay_dispatchable() {
        let _locale = crate::i18n::test_lock();
        crate::i18n::set_locale(crate::i18n::Locale::ZhCn);
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        let skill_usage =
            crate::i18n::product::t(crate::i18n::product::Msg::CmdCatalogSkillUsage).into_owned();
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead".into(),
            commands: vec![
                atomcode_kernel::agent::CommandDescription {
                    name: "skills".into(),
                    usage: Some("[名字… [给它们的话]]".into()),
                    summary: "浏览技能".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "brainstorming".into(),
                    usage: Some(skill_usage.clone()),
                    summary: "先梳理需求".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "code".into(),
                    usage: Some(skill_usage),
                    summary: "实现代码".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
                atomcode_kernel::agent::CommandDescription {
                    name: "stop-member".into(),
                    usage: Some("<name>".into()),
                    summary: "停止成员".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                },
            ],
            ..Default::default()
        });

        let set = AgentCatalogCommands { client };
        let shown = set.commands();
        assert!(shown.iter().any(|c| c.name == "stop-member"));
        assert!(!shown.iter().any(|c| c.name == "brainstorming"));
        let skills = shown
            .iter()
            .find(|c| c.name == "skills")
            .expect("the gateway stays visible");
        assert!(skills.require_arg, "a pick completes instead of sending");
        assert_eq!(
            skills
                .options
                .iter()
                .map(|o| o.value.as_ref())
                .collect::<Vec<_>>(),
            ["brainstorming", "code", "--list"]
        );
        assert_eq!(
            set.hidden()
                .iter()
                .map(|c| c.name.as_ref())
                .collect::<Vec<_>>(),
            ["brainstorming", "code"],
            "direct /skill dispatch remains compatible even though the top menu is clean"
        );

        set.client
            .describe(&atomcode_kernel::agent::AgentDescription {
                session: "lead".into(),
                commands: vec![atomcode_kernel::agent::CommandDescription {
                    name: "skills".into(),
                    usage: Some("[名字… [给它们的话]]".into()),
                    summary: "浏览技能".into(),
                    target: atomcode_kernel::agent::CommandTarget::Session,
                    ..Default::default()
                }],
                ..Default::default()
            });
        let empty = set.commands();
        let skills = empty.iter().find(|c| c.name == "skills").unwrap();
        assert!(skills.options.is_empty());
        assert!(
            !skills.require_arg,
            "with nothing to pick, bare /skills must still report the empty catalog"
        );
    }

    /// A screen following session `lead`, whose last fact it saw is number 7.
    fn following(host: &Arc<Recording>) -> (App, Arc<crate::plugin::AgentClient>, Arc<Commands>) {
        let app = bare();
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, _agent) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, host.clone());
        client.follow("lead");
        client.keep(&atomcode_kernel::session::Committed {
            session: "lead".into(),
            seq: 7,
            at: 0,
            event: SessionEvent::TurnStart { turn: 1 },
        });
        let _ = app
            .context()
            .provide::<crate::plugin::AgentClientSvc>(client.clone());
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(SessionCommands));
        (app, client, all)
    }

    /// The lead's turn is running: what replaces or rewinds the conversation
    /// says, in the person's words, that it waits for the turn and that Esc stops
    /// it — and asks the host nothing, so no "busy" comes back from below.
    #[tokio::test]
    async fn a_command_that_replaces_the_conversation_waits_for_the_turn_and_says_so() {
        let _locale = crate::i18n::test_lock();
        crate::i18n::set_locale(crate::i18n::Locale::ZhCn);
        for line in [
            "/clear",
            "/session",
            "/cd /tmp",
            "/undo",
            "/rewind",
            "/rewind 1",
            "/reload",
            "/browser reload",
        ] {
            let host = Arc::new(Recording::default());
            let (app, client, all) = following(&host);
            client.status("lead", atomcode_kernel::agent::AgentStatus::Working);
            match all.dispatch(line, &app.context()).await {
                Outcome::Refused(why) => {
                    assert!(why.contains("要等这一轮结束"), "{line}: {why}");
                    assert!(why.contains("Esc"), "{line}: {why}");
                }
                other => panic!("{line}: {other:?}"),
            }
            assert!(
                host.asked.lock().unwrap().is_empty(),
                "{line} asked the host"
            );
        }
    }

    /// The same commands between turns go to the host as before.
    #[tokio::test]
    async fn between_turns_they_are_asked_of_the_host() {
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        client.status("lead", atomcode_kernel::agent::AgentStatus::Idle);
        let _ = all.dispatch("/clear", &app.context()).await;
        assert!(
            matches!(
                host.asked.lock().unwrap().first(),
                Some(HostCommand::NewSession { .. })
            ),
            "asked: {:?}",
            host.asked.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn fork_is_discoverable_and_dispatched_as_an_explicit_host_operation() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::DoneWithNote {
                note: "forked; original retained".into(),
            }));
        assert!(matches!(
            all.dispatch("/fork", &app.context()).await,
            Outcome::Said(_)
        ));
        assert!(host
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|command| matches!(command, HostCommand::ForkSession { .. })));
        assert!(matches!(
            all.dispatch("/fork unexpected", &app.context()).await,
            Outcome::Refused(_)
        ));
    }

    /// `/retitle` dispatches the explicit host operation and says the note the
    /// host returned; a typed name is refused, not silently dropped (the
    /// command is registered argument-free, so a name would otherwise vanish
    /// while the screen implied it was used).
    #[tokio::test]
    async fn retitle_is_dispatched_as_an_explicit_host_operation() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::DoneWithNote {
                note: "named this session from what it turned out to be about".into(),
            }));
        assert!(matches!(
            all.dispatch("/retitle", &app.context()).await,
            Outcome::Said(_)
        ));
        assert!(host
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|command| matches!(command, HostCommand::Retitle { .. })));
        // A host with no confirmation must not leave the user guessing.
        assert!(matches!(
            all.dispatch("/retitle", &app.context()).await,
            Outcome::Refused(_)
        ));
        // A typed name is refused, and asks nothing of the host.
        host.asked.lock().unwrap().clear();
        assert!(matches!(
            all.dispatch("/retitle 我的名字", &app.context()).await,
            Outcome::Refused(_)
        ));
        assert!(host.asked.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn empty_resume_reports_scan_issues_and_history_in_other_projects() {
        let host = Arc::new(Recording::default());
        let (app, _, commands) = following(&host);
        let path = "/store/broken.index";
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Context {
                window: 0,
                used: 0,
                model: String::new(),
                working_dir: "/here".into(),
                persona: None,
                system_prompt: None,
            }),
            Ok(HostReply::Sessions {
                sessions: vec![atomcode_host_api::StoredSession {
                    id: "lead".into(),
                    ..Default::default()
                }],
                hints: atomcode_host_api::SessionListHints {
                    other_projects_have_history: true,
                    scan_issue_path: Some(path.into()),
                },
            }),
        ]);
        let Outcome::Do(Action::OpenResume(view)) =
            commands.dispatch("/resume", &app.context()).await
        else {
            panic!("expected the empty-project explanation");
        };
        assert!(view.is_empty());
        assert_eq!(view.hints.scan_issue_path.as_deref(), Some(path));
        assert!(view.hints.other_projects_have_history);
    }

    /// A successful busy resume carries the source/fork notice. It belongs on
    /// screen rather than being swallowed with ordinary silent successes.
    #[tokio::test]
    async fn a_busy_resume_fork_is_said() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::DoneWithNote {
                note: "source 正在运行，已创建 forked".into(),
            }));

        match all.dispatch("/resume source", &app.context()).await {
            Outcome::Said(said) => assert_eq!(said, "source 正在运行，已创建 forked"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn btw_and_its_alias_dispatch_during_a_turn_without_submitting_a_message() {
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        client.status("lead", atomcode_kernel::agent::AgentStatus::Working);
        for name in ["/btw", "/side"] {
            assert!(matches!(
                all.dispatch(name, &app.context()).await,
                Outcome::Refused(_)
            ));
            assert_eq!(
                all.dispatch(&format!("{name} why now?"), &app.context())
                    .await,
                Outcome::Do(Action::SideQuestion {
                    session: "lead".into(),
                    question: "why now?".into()
                })
            );
        }
    }

    /// `/compact` during a turn waits behind it — and says so, instead of
    /// nothing until the turn ends.
    #[tokio::test]
    async fn compact_during_a_turn_says_it_comes_after() {
        let _locale = crate::i18n::test_lock();
        crate::i18n::set_locale(crate::i18n::Locale::ZhCn);
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead".into(),
            compaction: true,
            ..Default::default()
        });
        client.status("lead", atomcode_kernel::agent::AgentStatus::Working);
        assert_eq!(
            all.dispatch("/compact", &app.context()).await,
            Outcome::Said("这一轮结束后就压缩".into())
        );
        // A member's does not wait for the lead's turn, so it must not say so.
        let _ = client.look_at("lead/scout");
        client.describe(&atomcode_kernel::agent::AgentDescription {
            session: "lead/scout".into(),
            parent: Some("lead".into()),
            compaction: true,
            ..Default::default()
        });
        assert_eq!(
            all.dispatch("/compact", &app.context()).await,
            Outcome::Quiet
        );
        let _ = client.look_at("lead");
        client.status("lead", atomcode_kernel::agent::AgentStatus::Idle);
        assert_eq!(
            all.dispatch("/compact", &app.context()).await,
            Outcome::Quiet
        );
    }

    /// A host that answers each question by what it is, whatever order the
    /// questions arrive in — `/status` asks five of them at once.
    struct Answering;

    #[async_trait]
    impl atomcode_host_api::HostControl for Answering {
        async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
            Ok(match command {
                HostCommand::WhoAmI { .. } => HostReply::Identity {
                    signed_in: true,
                    who: Some("lichao".into()),
                    detail: Some("lichao@example.com".into()),
                    stored_at: None,
                },
                HostCommand::Usage { .. } => HostReply::Usage {
                    windows: Vec::new(),
                    unavailable: None,
                    stats_unavailable: None,
                    plan: Some(atomcode_host_api::Entitlement {
                        plan: "CodingPlan Pro".into(),
                        active: true,
                        claimed_at: "2026-07-01".into(),
                        expires_at: "2026-12-31".into(),
                        remaining_days: 86,
                        total_days: 183,
                    }),
                    stats: None,
                },
                HostCommand::Sources { .. } => HostReply::Sources {
                    groups: vec![atomcode_host_api::SourceGroup {
                        summary: None,
                        label: "指令文件".into(),
                        files: vec![atomcode_host_api::SourceFile {
                            detail: None,
                            label: "项目".into(),
                            path: "/work/AGENTS.md".into(),
                            present: false,
                        }],
                    }],
                },
                _ => HostReply::Done,
            })
        }
        fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<atomcode_host_api::HostEvent> {
            tokio::sync::mpsc::unbounded_channel().1
        }
    }

    /// The Status panel retains account, plan and configuration details.
    #[tokio::test]
    async fn status_panel_includes_identity_and_plan_expiry() {
        let app = bare();
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, _agent) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, Arc::new(Answering));
        client.follow("lead");
        let _ = app
            .context()
            .provide::<crate::plugin::AgentClientSvc>(client.clone());
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(SessionCommands));
        assert!(matches!(
            all.dispatch("/status", &app.context()).await,
            Outcome::Do(Action::OpenStatus)
        ));
        let page = crate::settings::gather_status(
            Arc::new(Answering),
            "lead".into(),
            client.described(),
            None,
        )
        .await;
        let said = crate::modules::settings::status_text(&page);
        for expected in [
            "lead",
            "lichao",
            "lichao@example.com",
            "CodingPlan Pro",
            "2026-12-31",
            "86",
            "183",
            "AGENTS.md",
        ] {
            assert!(
                said.contains(expected),
                "{expected:?} missing from:\n{said}"
            );
        }
        assert!(
            said.contains(t(Msg::SettingsNotFound).as_ref()),
            "a missing file is said in words:\n{said}"
        );
    }

    /// `/undo` asks the host about the session this screen follows, based on the
    /// last fact it saw, and puts the words it hands back where the person
    /// types (`docs/adr/0024` §17).
    #[tokio::test]
    async fn undo_is_asked_of_the_host_and_the_words_come_back_to_the_composer() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Undone {
                prompt: Some("fix the parser".into()),
                restored_files: Vec::new(),
            }));
        let (app, client, all) = following(&host);
        assert_eq!(
            all.dispatch("/undo", &app.context()).await,
            Outcome::Do(Action::Paste("fix the parser".into()))
        );
        let _ = all.dispatch("/undo 3", &app.context()).await;
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::Undo {
                    session: "lead".into(),
                    turn: None,
                    based_on: 7,
                },
                HostCommand::Undo {
                    session: "lead".into(),
                    turn: Some(3),
                    based_on: 7,
                },
            ]
        );

        // With a member on screen, the lead's conversation is not what is shown.
        let _ = client.look_at("lead/scout");
        assert!(matches!(
            all.dispatch("/undo", &app.context()).await,
            Outcome::Refused(_)
        ));
        assert_eq!(
            host.asked.lock().unwrap().len(),
            2,
            "nothing more was asked"
        );
    }

    /// `/rewind` with nothing after it asks for the panel — the same thing a
    /// double-tap on Esc asks for, so there is one rewind on screen rather than
    /// two. With a turn and a scope it goes back without opening anything.
    #[tokio::test]
    async fn rewind_opens_the_panel_and_goes_back_with_a_scope() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Undone {
                prompt: None,
                restored_files: vec!["src/a.rs".into()],
            }));
        let (app, _client, all) = following(&host);
        assert_eq!(
            all.dispatch("/rewind", &app.context()).await,
            Outcome::Do(Action::ToggleRewind),
            "无参的 /rewind 不问宿主,它要的是那块面板"
        );
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "而且一趟往返都没发出去"
        );
        assert_eq!(
            all.dispatch("/rewind 2 代码", &app.context()).await,
            Outcome::Said("已还原 1 个文件".into())
        );
        assert_eq!(
            host.asked.lock().unwrap().last(),
            Some(&HostCommand::Rewind {
                session: "lead".into(),
                turn: 2,
                scope: atomcode_kernel::session::RewindScope::Code,
                based_on: 7,
                agreed: None,
            })
        );
    }

    /// Edits made between turns go back only when the person says so, and the refusal
    /// carries both what they are and the line that says it.
    #[tokio::test]
    async fn rewind_names_the_edits_it_would_take_and_how_to_go_on() {
        let _locale = crate::i18n::test_lock();
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Err(HostError::RewindTakesOtherEdits {
                files: (0..10).map(|n| format!("src/{n}.rs")).collect(),
                seen: "one list".into(),
            }),
            Ok(HostReply::Undone {
                prompt: None,
                restored_files: vec!["src/0.rs".into()],
            }),
        ]);
        let (app, _client, all) = following(&host);
        let Outcome::Refused(said) = all.dispatch("/rewind 2 code", &app.context()).await else {
            panic!("nothing was confirmed yet");
        };
        for n in 0..10 {
            assert!(
                said.contains(&format!("src/{n}.rs")),
                "every path must be visible: {said}"
            );
        }
        let again = t(Msg::RewindTypedConfirm { typed: "2 code" }).into_owned();
        assert!(said.contains(&again), "{said}");
        assert_eq!(
            all.dispatch(&again, &app.context()).await,
            Outcome::Said(t(Msg::RewindRestored { files: 1 }).into_owned()),
            "the line it names is one that works"
        );
        assert!(matches!(
            host.asked.lock().unwrap().last(),
            Some(HostCommand::Rewind { agreed: Some(seen), .. }) if seen == "one list"
        ));
    }

    /// Typing the confirmation answers for the list last shown, for that turn and scope.
    /// With nothing listed it cannot execute, and a list that changed is shown again.
    #[tokio::test]
    async fn a_typed_confirmation_answers_only_for_the_list_it_followed() {
        let _locale = crate::i18n::test_lock();
        let host = Arc::new(Recording::default());
        let listed = |file: &str, seen: &str| {
            Err(HostError::RewindTakesOtherEdits {
                files: vec![file.into()],
                seen: seen.into(),
            })
        };
        host.replies.lock().unwrap().extend([
            listed("notes.txt", "first"),
            listed("later.txt", "second"),
            listed("later.txt", "third"),
            Err(HostError::RewindConfirmationExpired),
        ]);
        let (app, _client, all) = following(&host);
        let confirm = t(Msg::RewindTypedConfirm { typed: "2 code" }).into_owned();
        // Each names the line to type instead, not the one just refused.
        let nothing = |typed| {
            let said = t(Msg::RewindNothingToConfirm { typed }).into_owned();
            assert!(said.contains(&format!("/rewind {typed}")), "{said}");
            Outcome::Refused(said)
        };
        assert_eq!(
            all.dispatch(&confirm, &app.context()).await,
            nothing("2 code")
        );
        let why = t(Msg::RewindAskedAgain).trim_end().to_string();
        for (line, file) in [
            ("/rewind 2 code", "notes.txt"),
            (confirm.as_str(), "later.txt"),
        ] {
            let Outcome::Refused(said) = all.dispatch(line, &app.context()).await else {
                panic!("{file} was not agreed to");
            };
            assert!(said.contains(file) && said.ends_with(&confirm), "{said}");
            assert_eq!(said.starts_with(&why), line == confirm, "{said}");
        }
        for other in ["2 both", "3 code", "2 code"] {
            let line = t(Msg::RewindTypedConfirm { typed: other }).into_owned();
            assert_eq!(all.dispatch(&line, &app.context()).await, nothing(other));
        }
        let asked = host.asked.lock().unwrap();
        assert_eq!(
            asked.len(),
            2,
            "unmatched confirmations never reach the host"
        );
        assert!(matches!(
            &asked[0],
            HostCommand::Rewind { agreed: None, .. }
        ));
        assert!(
            matches!(&asked[1], HostCommand::Rewind { agreed: Some(seen), .. } if seen == "first")
        );
        drop(asked);
        // The files listed went back to what they were before the answer arrived.
        let _ = all.dispatch("/rewind 2 code", &app.context()).await;
        assert_eq!(
            all.dispatch(&confirm, &app.context()).await,
            nothing("2 code")
        );
    }

    /// The confirmation is the last word or it is none: what follows it may be the person
    /// taking it back.
    #[tokio::test]
    async fn rewind_refuses_words_it_does_not_know() {
        let _locale = crate::i18n::test_lock();
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        for (line, stray) in [
            ("/rewind 1 代码 确认 取消", "取消"),
            ("/rewind 1 code confirm confirm", "confirm"),
            ("/rewind 1 code not confirm", "not"),
        ] {
            assert_eq!(
                all.dispatch(line, &app.context()).await,
                Outcome::Refused(t(Msg::RewindTypedAstray { what: stray }).into_owned()),
                "{line}"
            );
        }
        assert!(host.asked.lock().unwrap().is_empty(), "nothing went back");
    }

    #[tokio::test]
    async fn rewind_failure_keeps_multiline_git_details_out_of_the_screen() {
        let _locale = crate::i18n::test_lock();
        let detail =
            "workspace snapshot objects are missing\nfatal: long Git diagnostic\n".repeat(100);
        for line in ["/rewind 2 代码", "/undo"] {
            let host = Arc::new(Recording::default());
            host.replies
                .lock()
                .unwrap()
                .push_back(Err(HostError::Failed {
                    message: detail.clone(),
                }));
            let (app, _client, all) = following(&host);
            assert_eq!(
                all.dispatch(line, &app.context()).await,
                Outcome::Refused(t(Msg::RewindFailed).into_owned())
            );
        }
        let unavailable = crate::rewind::CodeOff::Failed(detail).say();
        assert_eq!(unavailable, t(Msg::RewindCodeFailed));
        assert!(!unavailable.contains("fatal:"));
        assert!(!unavailable.contains('\n'));
    }

    /// `/cost` 按模型分开算,而不是 `/context` 的别名。
    ///
    /// 此前它就是一行 `return self.run("context", ...)` —— 而那两条答的不是同
    /// 一个问题:`/context` 是「现在窗口里装了多少」,这一条是「这段对话
    /// 一共花了多少」。归因那一套有两份设计文档建过,数据一直在会话里。
    ///
    /// **按模型分开是重点**:中途换过模型时,合起来的总数什么也回答不了。
    /// 命中缓存那一项是 `prompt` 的子集,不是另一笔 —— 加进总数里就是把同
    /// 一批 token 算两遍。
    #[tokio::test]
    async fn cost_is_counted_per_model_rather_than_aliased_to_context() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([Ok(HostReply::Cost {
            models: vec![
                atomcode_host_api::ModelCost {
                    account: "AtomGit".into(),
                    model: "glm-5".into(),
                    prompt: 1000,
                    completion: 200,
                    cached: 400,
                },
                atomcode_host_api::ModelCost {
                    account: "自建".into(),
                    model: "qwen3".into(),
                    prompt: 50,
                    completion: 10,
                    cached: 0,
                },
            ],
            unattributed: 7,
        })]);
        let (app, _client, all) = following(&host);

        let said = match all.dispatch("/cost", &app.context()).await {
            Outcome::Said(said) => said,
            other => panic!("{other:?}"),
        };
        // 两个模型各自一段,不是合起来的一个总数。
        assert!(said.contains("glm-5") && said.contains("qwen3"), "{said}");
        assert!(
            said.contains("AtomGit") && said.contains("自建"),
            "账号名:{said}"
        );
        assert!(said.contains("1200"), "第一个的总数:{said}");
        assert!(said.contains("40%"), "缓存命中率:{said}");
        assert!(said.contains('7'), "归不了属的那一块单列:{said}");
        // 而它问的是 `Cost`,不是 `Context` —— 别名那一版在这里会露馅。
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![HostCommand::Cost {
                session: "lead".into()
            }]
        );
    }

    /// 被拒的提交说的是话,不是一个枚举的名字。
    ///
    /// 此前这里是 `format!("{error:?}")`,于是中文界面上写着
    /// 「没有送达:Unavailable」—— 一个英文词,而且不告诉任何人该怎么办。
    /// `Busy` 更难看:它会把整个结构体清单都印出来。
    ///
    /// 带理由的那一种要把理由带上:`Busy { reason }` 里的 reason 是运行时
    /// 自己写的,丢了就只剩「忙」。
    #[test]
    fn a_refusal_is_said_in_words() {
        use atomcode_kernel::event::CommandError as E;
        for error in [
            E::StaleQuestion,
            E::NotRunning,
            E::Unavailable,
            E::NotFound,
            E::Unsupported,
        ] {
            let said = refusal_words(&error);
            assert!(
                !said.contains(&format!("{error:?}")),
                "{error:?} 还是把枚举名印出来了:{said}"
            );
            assert!(!said.trim().is_empty(), "{error:?}");
        }
        let busy = refusal_words(&E::Busy {
            reason: "正在压缩 q4z".into(),
        });
        assert!(busy.contains("正在压缩 q4z"), "理由带上了:{busy}");
        assert!(!busy.contains("Busy {"), "而不是整个结构体:{busy}");
    }

    /// 换模型没存下来时,屏上要说两句。
    ///
    /// 换本身确实生效了,而写配置可能单独失败 —— 于是重启之后又
    /// 回到旧模型,而人当时看到的是一句干干净净的「模型 → X」。此前
    /// 这一半只进了日志文件,屏幕一个字不提。
    ///
    /// 两句都要说:只说第二句会读成「没换成」,只说第一句就是
    /// 今天这个样子。
    #[tokio::test]
    async fn reasoning_save_failures_are_visible_for_effort_and_thinking() {
        for command in ["/effort default", "/think on"] {
            let host = Arc::new(Recording::default());
            let (app, _client, all) = following(&host);
            host.replies
                .lock()
                .unwrap()
                .push_back(Ok(HostReply::DoneWithNote {
                    note: "SAVE-FAILED".into(),
                }));
            let Outcome::Said(said) = all.dispatch(command, &app.context()).await else {
                panic!("setting should take effect");
            };
            assert!(said.contains("SAVE-FAILED"), "{said}");
        }
    }

    #[tokio::test]
    async fn a_model_switch_that_was_not_written_down_says_both_halves() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies
            .lock()
            .unwrap()
            .extend([Ok(HostReply::DoneWithNote {
                note: "但没存下来 PERM-DENIED".into(),
            })]);
        match all.dispatch("/model glm-5", &app.context()).await {
            Outcome::Said(said) => {
                assert!(said.contains("glm-5"), "换成了哪个:{said}");
                assert!(said.contains("PERM-DENIED"), "以及没存下来：{said}");
            }
            other => panic!("{other:?}"),
        }
    }

    /// 换到一个声明了思考强度的模型,屏上要把档位递上来让人挑;
    /// 没声明的,一句「模型 → X」就够,不多问。
    /// `/effort` offers and takes only the levels the model on screen takes —
    /// the ones `/model` offers for it — and says which when asked for another;
    /// `auto` is `default`. Undeclared levels are not offered.
    #[tokio::test]
    async fn effort_keeps_to_the_levels_the_model_takes() {
        struct Rows;
        impl crate::providers::Providers for Rows {
            fn rows(&self) -> crate::providers::ProvidersView {
                let row = |id: &str, levels: Vec<String>| crate::providers::ModelRow {
                    id: id.into(),
                    account: "a".into(),
                    model: id.into(),
                    window: 1000,
                    max_tokens: None,
                    vision: None,
                    effort: None,
                    levels,
                    current: false,
                    managed: false,
                    alias: None,
                    desc: None,
                    alias_en: None,
                    desc_en: None,
                };

                crate::providers::ProvidersView::new(
                    Vec::new(),
                    vec![
                        row("glm", vec!["low".into(), "high".into()]),
                        row("plain", Vec::new()),
                    ],
                    Vec::new(),
                    Vec::new(),
                )
            }
            fn add_account(&self, _: &crate::providers::AccountDraft) -> Result<String, String> {
                Ok("x".into())
            }
            fn edit_account(
                &self,
                _: &str,
                _: &crate::providers::AccountDraft,
            ) -> Result<(), String> {
                Ok(())
            }
            fn delete_account(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn add_model(&self, _: &crate::providers::ModelDraft) -> Result<String, String> {
                Ok("x".into())
            }
            fn edit_model(&self, _: &str, _: &crate::providers::ModelDraft) -> Result<(), String> {
                Ok(())
            }
            fn delete_model(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        let _locale = crate::i18n::test_lock();
        crate::i18n::set_locale(crate::i18n::Locale::ZhCn);
        let on = |model: &str| {
            let host = Arc::new(Recording::default());
            let (app, client, all) = following(&host);
            let _ = app
                .context()
                .provide::<crate::plugin::ProvidersSvc>(Arc::new(Rows));
            client.describe(&atomcode_kernel::agent::AgentDescription {
                session: "lead".into(),
                model: Some(model.into()),
                ..Default::default()
            });
            (host, app, all)
        };

        let (host, app, all) = on("glm");
        match all.dispatch("/effort max", &app.context()).await {
            Outcome::Refused(why) => {
                assert!(why.contains("不支持 max"), "{why}");
                assert!(why.contains("low, high"), "{why}");
            }
            other => panic!("{other:?}"),
        }
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "nothing sent to the endpoint"
        );
        match all.dispatch("/effort", &app.context()).await {
            Outcome::Said(said) => {
                assert!(said.contains("low, high, default"), "{said}");
                assert!(!said.contains("max"), "{said}");
            }
            other => panic!("{other:?}"),
        }
        let _ = all.dispatch("/effort auto", &app.context()).await;
        assert!(
            matches!(
                host.asked.lock().unwrap().last(),
                Some(HostCommand::SetReasoningEffort { level: None, .. })
            ),
            "auto is default: {:?}",
            host.asked.lock().unwrap()
        );

        let (host, app, all) = on("plain");
        assert!(matches!(
            all.dispatch("/effort max", &app.context()).await,
            Outcome::Refused(_)
        ));
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "undeclared levels never reach the endpoint"
        );
    }

    #[tokio::test]
    async fn a_model_that_declares_effort_levels_offers_them_to_pick() {
        struct Declares;
        impl crate::providers::Providers for Declares {
            fn rows(&self) -> crate::providers::ProvidersView {
                let row = |id: &str, levels: Vec<String>, effort: Option<String>| {
                    crate::providers::ModelRow {
                        id: id.into(),
                        account: "a".into(),
                        model: id.into(),
                        window: 1000,
                        max_tokens: None,
                        vision: None,
                        effort,
                        levels,
                        current: false,
                        managed: false,
                        alias: None,
                        desc: None,
                        alias_en: None,
                        desc_en: None,
                    }
                };
                crate::providers::ProvidersView::new(
                    Vec::new(),
                    vec![
                        row("glm", vec!["low".into(), "high".into()], None),
                        row("plain", Vec::new(), None),
                        row("auto-only", Vec::new(), Some("auto".into())),
                        // A fixed value does not declare any other supported levels.
                        row("reasons", Vec::new(), Some("high".into())),
                        // id 自己带空格:尾巴不是一档时不许拆。
                        row("my model", vec!["low".into()], None),
                    ],
                    Vec::new(),
                    Vec::new(),
                )
            }
            fn add_account(&self, _: &crate::providers::AccountDraft) -> Result<String, String> {
                Ok("x".into())
            }
            fn edit_account(
                &self,
                _: &str,
                _: &crate::providers::AccountDraft,
            ) -> Result<(), String> {
                Ok(())
            }
            fn delete_account(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            fn add_model(&self, _: &crate::providers::ModelDraft) -> Result<String, String> {
                Ok("x".into())
            }
            fn edit_model(&self, _: &str, _: &crate::providers::ModelDraft) -> Result<(), String> {
                Ok(())
            }
            fn delete_model(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }

        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        let _ = app
            .context()
            .provide::<crate::plugin::ProvidersSvc>(Arc::new(Declares));

        // 声明了 levels 的:把档位交给 providers 面板去画,一行一档,
        // default 收尾 —— 挑强度那一层(`Action::PickEffort`)。
        match all.dispatch("/model glm", &app.context()).await {
            Outcome::Do(Action::PickEffort { model, levels, .. }) => {
                assert_eq!(model, "glm");
                assert_eq!(levels, ["low", "high", "default"]);
            }
            other => panic!("{other:?}"),
        }

        // The model is already selected. Choosing its default effort should
        // only change effort, so the running turn retains the same selection.
        let before = host.asked.lock().unwrap().len();
        match all.dispatch("/model glm default", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("default"), "{said}"),
            other => panic!("F2's line stopped on the level picker: {other:?}"),
        }
        assert!(matches!(
            &host.asked.lock().unwrap()[before..],
            [HostCommand::SetReasoningEffort { level: None, .. }]
        ));

        // 没声明的:还是那一句,不进挑强度那一层。
        match all.dispatch("/model plain", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("plain"), "{said}"),
            other => panic!("{other:?}"),
        }

        match all.dispatch("/model auto-only", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("auto-only"), "{said}"),
            other => panic!("auto must not open a level picker: {other:?}"),
        }
        let before = host.asked.lock().unwrap().len();
        assert!(matches!(
            all.dispatch("/effort high", &app.context()).await,
            Outcome::Refused(_)
        ));
        assert_eq!(
            host.asked.lock().unwrap().len(),
            before,
            "an undeclared level must not reach host control"
        );

        // A fixed configured value is kept without inventing a full level catalog.
        match all.dispatch("/model reasons", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("reasons"), "{said}"),
            other => panic!("{other:?}"),
        }

        // 带着档位一起换 —— 挑强度那一层的收尾就是这一句。它必须只说一句
        // 「换成了、并且按这档想」,不能再回去开一遍挑强度那一层:面板刚被
        // 那一挑选关上,再开就是把这一挑作废,永远收不了尾。
        match all.dispatch("/model glm high", &app.context()).await {
            Outcome::Said(said) => {
                assert!(said.contains("glm"), "{said}");
                assert!(said.contains("high"), "{said}");
            }
            other => panic!("{other:?}"),
        }

        // 模型 id 里带空格也还是 id:尾巴不是一档时不拆。
        match all.dispatch("/model my model", &app.context()).await {
            Outcome::Do(Action::PickEffort { model, .. }) => assert_eq!(model, "my model"),
            other => panic!("{other:?}"),
        }

        // 打了一部分:只有一个对得上就换成它,报的是全名。
        match all.dispatch("/model PLAI", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("plain"), "{said}"),
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(
                host.asked.lock().unwrap().last(),
                Some(HostCommand::SwitchModel { model, .. }) if model == "plain"
            ),
            "the host is asked for the whole name"
        );
        // 不止一个:一个都不换,把它们列出来挑。
        let before = host.asked.lock().unwrap().len();
        match all.dispatch("/model l", &app.context()).await {
            Outcome::Do(Action::OpenModels { query }) => assert_eq!(query, "l"),
            other => panic!("{other:?}"),
        }
        assert_eq!(host.asked.lock().unwrap().len(), before);
        // 一个都对不上:照旧由宿主说没有这个模型。
        let _ = all.dispatch("/model qwen", &app.context()).await;
        assert!(matches!(
            host.asked.lock().unwrap().last(),
            Some(HostCommand::SwitchModel { model, .. }) if model == "qwen"
        ));

        // 换成了、但没存下来:挑强度那一层顶掉了「换成了」那句,宿主的
        // 「没存下来」得跟着带过去,不能丢。
        host.replies
            .lock()
            .unwrap()
            .extend([Ok(HostReply::DoneWithNote {
                note: "但没存下来 PERM-DENIED".into(),
            })]);
        match all.dispatch("/model glm", &app.context()).await {
            Outcome::Do(Action::PickEffort { note, .. }) => {
                assert_eq!(note.as_deref(), Some("但没存下来 PERM-DENIED"));
            }
            other => panic!("{other:?}"),
        }

        // 模型换过去了、强度那一步被拒:拒绝要说,「换成了」那句也得留着 ——
        // 只报拒绝,人会以为什么都没变,可会话已经在新模型上了。
        assert!(matches!(
            all.dispatch("/model plain", &app.context()).await,
            Outcome::Said(_)
        ));
        host.replies
            .lock()
            .unwrap()
            .extend([Ok(HostReply::Done), Err(HostError::Stale { current: 1 })]);
        match all.dispatch("/model glm high", &app.context()).await {
            Outcome::Refused(said) => {
                assert!(said.contains("glm"), "换成了哪个:{said}");
                assert!(
                    said.contains(&*t(Msg::HostStale)),
                    "以及强度为什么没设上:{said}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// The rest of host control over a session is a command each, for the
    /// session this screen follows even while a member is on screen.
    #[tokio::test]
    async fn model_mcp_reload_and_signing_in_and_out_are_asked_of_the_host() {
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        host.replies.lock().unwrap().extend([Ok(HostReply::Done)]);
        let _ = client.look_at("lead/scout");
        for line in [
            "/model glm-5",
            "/mcp withdraw",
            "/reload",
            "/mcp reload",
            "/logout",
            "/login",
        ] {
            assert!(
                !matches!(
                    all.dispatch(line, &app.context()).await,
                    Outcome::Refused(_)
                ),
                "{line}"
            );
        }
        let lead = || "lead".to_string();
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::SwitchModel {
                    session: lead(),
                    model: "glm-5".into(),
                },
                HostCommand::WithdrawMcpTools { session: lead() },
                HostCommand::Reload { session: lead() },
                // `/mcp reload` — the classic screen's words — is `/reload`,
                // not an unknown subcommand, and then says where each server is.
                HostCommand::Reload { session: lead() },
                HostCommand::McpStatus { session: lead() },
                HostCommand::SignOut { session: lead() },
                HostCommand::SignIn { session: lead() },
            ]
        );
    }

    #[tokio::test]
    async fn browser_commands_are_local_host_intents_and_reload_is_explicit() {
        use atomcode_host_api::BrowserAction;
        let host = Arc::new(Recording::default());
        let (app, client, all) = following(&host);
        client.status("lead", atomcode_kernel::agent::AgentStatus::Idle);
        let catalogue = SessionCommands.commands();
        let command = catalogue.iter().find(|c| c.name == "browser").unwrap();
        assert_eq!(
            command
                .options
                .iter()
                .map(|o| o.value.as_ref())
                .collect::<Vec<_>>(),
            vec!["status", "doctor", "enable", "disable", "reload", "help"]
        );
        let cases = [
            ("", BrowserAction::Status),
            ("status", BrowserAction::Status),
            ("doctor", BrowserAction::Doctor),
            ("enable", BrowserAction::Enable),
            ("disable", BrowserAction::Disable),
            (
                "enable --allow-origin https://example.test --allow-origin http://localhost:8080",
                BrowserAction::EnableScoped {
                    origins: vec![
                        "https://example.test".into(),
                        "http://localhost:8080".into(),
                    ],
                },
            ),
            (
                "enable --deny-all-origins",
                BrowserAction::EnableScoped { origins: vec![] },
            ),
            (
                "enable --origin-policy-file /trusted/policy file.json",
                BrowserAction::EnablePolicyFile {
                    path: "/trusted/policy file.json".into(),
                },
            ),
            (
                "enable --unrestricted-origins",
                BrowserAction::EnableUnrestricted,
            ),
        ];
        let expected = cases.len();
        for (verb, action) in cases {
            host.replies
                .lock()
                .unwrap()
                .push_back(Ok(HostReply::DoneWithNote {
                    note: "configuration only".into(),
                }));
            let out = all
                .dispatch(&format!("/browser {verb}"), &app.context())
                .await;
            assert!(matches!(out, Outcome::Said(text) if text == "configuration only"));
            assert_eq!(
                host.asked.lock().unwrap().last(),
                Some(&HostCommand::Browser {
                    session: "lead".into(),
                    action
                })
            );
        }
        assert_eq!(
            host.asked.lock().unwrap().len(),
            expected,
            "no implicit reload or desktop action"
        );
        for arg in [
            "help",
            "--help",
            "unknown",
            "enable extra",
            "enable --allow-origin",
            "enable --deny-all-origins --allow-origin https://example.test",
            "enable --allow-origin --unrestricted-origins",
            "doctor --server /tmp/custom",
        ] {
            let out = all
                .dispatch(&format!("/browser {arg}"), &app.context())
                .await;
            assert!(matches!(out, Outcome::Said(_) | Outcome::Refused(_)));
            assert_eq!(host.asked.lock().unwrap().len(), expected, "{arg}");
        }
        all.dispatch("/browser reload", &app.context()).await;
        assert!(
            matches!(host.asked.lock().unwrap().get(expected), Some(HostCommand::Reload { session }) if session == "lead")
        );
        host.replies
            .lock()
            .unwrap()
            .push_back(Err(HostError::Failed {
                message: "permissions incomplete".into(),
            }));
        assert!(
            matches!(all.dispatch("/browser enable", &app.context()).await, Outcome::Refused(text) if text == "permissions incomplete")
        );
    }

    /// A server with no tools says why, from its state: "connected and offers
    /// nothing" and "failed" were one sentence, and a person could not tell a
    /// server to fix from one with nothing to give.
    #[tokio::test]
    async fn a_server_with_no_tools_says_what_state_it_is_in() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies.lock().unwrap().extend([
            Ok(HostReply::McpTools { tools: Vec::new() }),
            Ok(HostReply::McpServers {
                servers: vec![atomcode_host_api::McpServer {
                    name: "zouwu".into(),
                    state: atomcode_host_api::McpServerState::Failed {
                        message: "exit status 1".into(),
                    },
                }],
            }),
        ]);
        let said = match all.dispatch("/mcp tools zouwu", &app.context()).await {
            Outcome::Said(said) => said,
            other => panic!("{other:?}"),
        };
        assert_eq!(
            said,
            t(Msg::McpServerHasNoTools {
                server: "zouwu",
                state: &t(Msg::McpFailed {
                    message: "exit status 1"
                }),
            })
        );
    }

    fn rows(names: &[&str]) -> HostReply {
        HostReply::McpRows {
            paused: false,
            rows: names
                .iter()
                .map(|name| atomcode_host_api::McpRow {
                    name: (*name).into(),
                    state: atomcode_host_api::McpServerState::Connected,
                    source: "global".into(),
                    tool_count: 0,
                    config_path: None,
                })
                .collect(),
        }
    }

    /// A name that is no server is not acted on: signing out takes every MCP
    /// tool off and reconnects, and a page that never loads is no sign-in. The
    /// servers there are are named instead, as the classic screen names them.
    #[tokio::test]
    async fn mcp_login_and_logout_want_a_server_that_exists() {
        for line in ["/mcp logout gthub", "/mcp login gthub"] {
            let (said, asked) = said_by(line, vec![Ok(rows(&["github", "figma"]))]).await;
            assert_eq!(
                said,
                Outcome::Refused(
                    t(Msg::McpUnknownServer {
                        name: "gthub",
                        available: "github, figma"
                    })
                    .into_owned()
                ),
                "{line}"
            );
            assert!(
                !asked
                    .iter()
                    .any(|c| matches!(c, HostCommand::McpAct { .. })),
                "{line}: {asked:?}"
            );
        }
    }

    /// Untrusting a project that never was is said as such, as on the classic
    /// screen — not as a failure to reconfigure.
    #[tokio::test]
    async fn untrusting_an_untrusted_project_says_so() {
        let (said, _) = said_by(
            "/mcp untrust",
            vec![Err(HostError::Failed {
                message: format!(
                    "reconfigure failed: {}",
                    atomcode_capabilities::mcp::trust::PROJECT_NOT_TRUSTED
                ),
            })],
        )
        .await;
        assert_eq!(
            said,
            Outcome::Said(t(Msg::McpProjectNotTrusted).into_owned())
        );
    }

    fn server(
        name: &str,
        state: atomcode_host_api::McpServerState,
    ) -> atomcode_host_api::McpServer {
        atomcode_host_api::McpServer {
            name: name.into(),
            state,
        }
    }

    async fn said_by(
        line: &str,
        replies: Vec<Result<HostReply, HostError>>,
    ) -> (Outcome, Vec<HostCommand>) {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        host.replies.lock().unwrap().extend(replies);
        let outcome = all.dispatch(line, &app.context()).await;
        let asked = host.asked.lock().unwrap().clone();
        (outcome, asked)
    }

    /// `/mcp` answers the classic screen's subcommands with the classic
    /// screen's answers: help, trust and untrust, logout, login. Help and the
    /// usages ask the host nothing.
    #[tokio::test]
    async fn mcp_answers_the_classic_screens_subcommands() {
        for line in ["/mcp help", "/mcp --help", "/mcp -h"] {
            let (said, asked) = said_by(line, vec![]).await;
            assert_eq!(said, Outcome::Said(t(Msg::McpHelp).into_owned()), "{line}");
            assert!(asked.is_empty(), "{line}");
        }
        let help = t(Msg::McpHelp);
        for sub in [
            "reload", "tools", "trust", "untrust", "login", "logout", "withdraw",
        ] {
            assert!(help.contains(&format!("/mcp {sub}")), "help names {sub}");
        }

        let (said, asked) = said_by("/mcp trust", vec![]).await;
        assert_eq!(said, Outcome::Said(t(Msg::McpProjectTrusted).into_owned()));
        assert!(matches!(
            asked.as_slice(),
            [HostCommand::McpAct {
                action: atomcode_host_api::McpAction::Trust,
                ..
            }]
        ));
        let (said, asked) = said_by("/mcp untrust", vec![]).await;
        assert_eq!(
            said,
            Outcome::Said(t(Msg::McpProjectUntrusted).into_owned())
        );
        assert!(matches!(
            asked.as_slice(),
            [HostCommand::McpAct {
                action: atomcode_host_api::McpAction::Untrust,
                ..
            }]
        ));

        let (said, asked) = said_by("/mcp logout github", vec![Ok(rows(&["github"]))]).await;
        assert_eq!(
            said,
            Outcome::Said(t(Msg::McpLoggedOut { server: "github" }).into_owned())
        );
        assert!(matches!(
            asked.as_slice(),
            [HostCommand::McpManage { .. }, HostCommand::McpAct { server, action: atomcode_host_api::McpAction::Logout, .. }] if server == "github"
        ));
        let (said, asked) = said_by("/mcp logout", vec![]).await;
        assert_eq!(said, Outcome::Refused(t(Msg::McpLogoutUsage).into_owned()));
        assert!(asked.is_empty());

        // Signing in is the panel's: up on that server's page.
        let (said, _) = said_by("/mcp login github", vec![Ok(rows(&["github"]))]).await;
        assert_eq!(said, Outcome::Do(Action::OpenMcpServer("github".into())));
        let (said, _) = said_by("/mcp login", vec![]).await;
        assert_eq!(said, Outcome::Refused(t(Msg::McpLoginUsage).into_owned()));
    }

    /// `/mcp reload` says where each server stands afterwards, and how to let
    /// in the project's own servers when they are held back.
    #[tokio::test]
    async fn mcp_reload_lists_each_server_and_the_way_past_trust() {
        use atomcode_host_api::McpServerState as S;
        let (said, _) = said_by(
            "/mcp reload",
            vec![
                Ok(HostReply::Done),
                Ok(HostReply::McpServers {
                    servers: vec![server("fs", S::Connecting), server("proj", S::Untrusted)],
                }),
            ],
        )
        .await;
        let Outcome::Said(said) = said else {
            panic!("{said:?}");
        };
        assert!(said.starts_with(&*t(Msg::Reloaded)), "{said}");
        assert!(
            said.contains(&format!(
                "fs  {}",
                crate::i18n::product::t(crate::i18n::product::Msg::McpStatusConnecting)
            )),
            "{said}"
        );
        assert!(
            said.contains(&format!("proj  {}", t(Msg::McpUntrusted))),
            "{said}"
        );
        assert!(
            said.contains(&*t(Msg::McpBlockedTrustHint { count: 1 })),
            "{said}"
        );
    }

    /// `/mcp tools`: the list; a usage for no name or two; the servers there
    /// are for a name that is none of them.
    #[tokio::test]
    async fn mcp_tools_lists_or_says_which_servers_there_are() {
        use atomcode_host_api::McpServerState as S;
        let (said, _) = said_by(
            "/mcp tools fs",
            vec![Ok(HostReply::McpTools {
                tools: vec!["read".into(), "write".into()],
            })],
        )
        .await;
        assert_eq!(
            said,
            Outcome::Said(format!(
                "{}\n  - read\n  - write",
                t(Msg::McpToolsHeader { server: "fs" })
            ))
        );
        for line in ["/mcp tools", "/mcp tools a b"] {
            let (said, asked) = said_by(line, vec![]).await;
            assert_eq!(
                said,
                Outcome::Refused(t(Msg::McpNeedsServerName).into_owned()),
                "{line}"
            );
            assert!(asked.is_empty(), "{line}");
        }
        let (said, _) = said_by(
            "/mcp tools nope",
            vec![
                Ok(HostReply::McpTools { tools: vec![] }),
                Ok(HostReply::McpServers {
                    servers: vec![server("a", S::Connected), server("b", S::Connected)],
                }),
            ],
        )
        .await;
        assert_eq!(
            said,
            Outcome::Refused(
                t(Msg::McpUnknownServer {
                    name: "nope",
                    available: "a, b"
                })
                .into_owned()
            )
        );
    }

    /// `/mcp` with nothing after it raises the panel — it prints no list of
    /// servers, and it asks the host for nothing: the directory arrives over the
    /// panel's own port.
    ///
    /// The two states that list used to spell out are `McpState::about()`'s words,
    /// and the drawing layer's tests pin them where they are drawn. The half that
    /// says the panel really is up lives in `plugin.rs` — a command holds no host,
    /// so it cannot raise one itself.
    #[tokio::test]
    async fn mcp_with_no_argument_asks_for_the_panel() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        assert!(
            matches!(
                all.dispatch("/mcp", &app.context()).await,
                Outcome::Do(Action::ToggleMcp)
            ),
            "/mcp with no argument routes to the panel"
        );
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "opening the panel asks the host for nothing"
        );
    }

    /// `/model` with no argument opens the providers panel on its model list —
    /// one surface for switching and editing — instead of a models-only popup.
    /// It asks the host for nothing: opening a panel is screen state.
    #[tokio::test]
    async fn bare_model_opens_the_providers_model_list() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        assert!(
            matches!(
                all.dispatch("/model", &app.context()).await,
                Outcome::Do(Action::OpenModels { query }) if query.is_empty()
            ),
            "/model with no arg routes to the providers model list"
        );
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "opening the panel asks the host for nothing"
        );
    }

    /// `/context` says both numbers, because they answer different questions.
    ///
    /// What the screen can count is what it was shown. The budget is the host's
    /// — it packs a system prompt, instructions and tool definitions that never
    /// reach a front end — so a `/context` that only counted would be reporting
    /// the smaller half of the answer and calling it the answer.
    #[tokio::test]
    async fn context_says_what_is_in_the_conversation_and_how_much_room_is_left() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 200_000,
                used: 50_000,
                model: "glm-5".into(),
                working_dir: "/w".into(),
                persona: None,
                system_prompt: None,
            }));
        let (app, _client, all) = following(&host);

        match all.dispatch("/context", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("条事实"), "the counted half: {text}");
                assert!(text.contains("50000 / 200000"), "the budget half: {text}");
                assert!(text.contains("25%"), "and how full that is: {text}");
                assert!(
                    text.contains("glm-5"),
                    "a window belongs to a model: {text}"
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![HostCommand::Context {
                session: "lead".into(),
                prompt: false,
            }]
        );
    }

    /// `/context prompt` 拿的是这个会话真正跑着的那份系统提示词。
    ///
    /// 人问它的那一刻很具体:agent 表现得像是被告知了一件谁也不记得告诉过它的
    /// 事。而那份提示词是挂着的各行各写一段拼出来的 —— 没有任何一处能读到
    /// 全文,连写它的人也不能。
    ///
    /// **另一半同样要钉:不带参数的 `/context` 不许把它要过来。** 那是一份几千
    /// 字的东西,而状态面板每隔一会儿就问一次这条命令;只钉前一半的话,把
    /// `prompt` 恒设成 `true` 照样全绿,而每一次刷新都在搬一份提示词。
    #[tokio::test]
    async fn context_prompt_shows_the_system_prompt_and_plain_context_does_not_fetch_it() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: "/w".into(),
                persona: None,
                system_prompt: Some("You are a coding agent.\nTools: …".into()),
            }),
            Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: "/w".into(),
                persona: None,
                system_prompt: None,
            }),
        ]);
        let (app, _client, all) = following(&host);

        match all.dispatch("/context prompt", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("You are a coding agent."), "{text}");
                // 原样,不是摘要:人要读的就是这份东西本身。
                assert!(text.contains("Tools: …"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        // 没有提示词可说不是错误。
        match all.dispatch("/context prompt", &app.context()).await {
            Outcome::Said(text) => assert!(!text.is_empty(), "{text}"),
            other => panic!("{other:?}"),
        }
        let asked = host.asked.lock().unwrap().clone();
        assert!(
            asked
                .iter()
                .all(|c| matches!(c, HostCommand::Context { prompt: true, .. })),
            "问的时候要说明是要提示词的:{asked:?}"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn new_session_follow_up_shows_target_and_history_without_claiming_success() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::FollowUp { value: serde_json::json!({"prompt":"review", "execution_id":"followup-1", "new_session":{"permission_mode":"plan","model":"selection"}}) }),
            Ok(HostReply::FollowUp { value: serde_json::json!({"prompt":"{\"state\":\"uncertain\"}"}) }),
        ]);
        let (app, _client, all) = following(&host);
        match all.dispatch("/followup show", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("followup-1"));
                assert!(text.contains("selection"));
                assert!(text.contains("plan"));
            }
            other => panic!("{other:?}"),
        }
        match all
            .dispatch("/followup history followup-1", &app.context())
            .await
        {
            Outcome::Said(text) => assert_eq!(text, "{\"state\":\"uncertain\"}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn hooks_browser_reviews_configuration_before_offering_script_execution() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Hooks {value:serde_json::json!({"files":[],"plugins":[],"items":[{"id":"configured-id","name":"audit","event":"PreToolUse","scope":"project","command":"script","testable":true}]})}),
            Ok(HostReply::Hooks {value:serde_json::json!({"item":{"id":"configured-id","name":"audit","testable":true}})}),
        ]);
        let (app, _client, all) = following(&host);
        assert!(matches!(
            all.dispatch("/hooks", &app.context()).await,
            Outcome::Do(Action::OpenSheet(_))
        ));
        match all
            .dispatch("/hooks show configured-id", &app.context())
            .await
        {
            Outcome::Do(Action::OpenSheet(sheet)) => match sheet.page {
                crate::sheet::Page::List(list) => {
                    assert!(list
                        .rows
                        .iter()
                        .all(|row| row.preview.iter().all(|line| !line.contains('\n'))));
                    assert!(list.rows[0].value.starts_with("/hooks test "));
                    assert!(list.rows[0].preview.len() > 3);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        assert!(host
            .asked
            .lock()
            .unwrap()
            .iter()
            .all(|c| matches!(c,HostCommand::Hooks {args,..} if !args.starts_with("test"))));
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn follow_up_registration_is_an_explicit_host_operation() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::FollowUp {
                value: serde_json::json!({"prompt":"CHECK_ONCE","current_task":true}),
            }),
            Ok(HostReply::FollowUp {
                value: serde_json::json!({"prompt":null,"current_task":false}),
            }),
        ]);
        let (app, _client, all) = following(&host);
        match all
            .dispatch("/followup set CHECK_ONCE", &app.context())
            .await
        {
            Outcome::Said(text) => assert!(text.contains("CHECK_ONCE")),
            other => panic!("{other:?}"),
        }
        match all.dispatch("/followup clear", &app.context()).await {
            Outcome::Said(text) => assert_eq!(text, t(Msg::FollowUpCleared)),
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(&host.asked.lock().unwrap()[0], HostCommand::FollowUp { args, .. } if args=="set CHECK_ONCE")
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn context_persona_shows_provenance_and_the_exact_fragment() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: "/w".into(),
                system_prompt: Some("FULL_SYSTEM_SHOULD_NOT_BE_SHOWN".into()),
                persona: Some(atomcode_host_api::PersonaInfo {
                    source: "explicit".into(),
                    appended: Some(true),
                    text: "PERSONA\n\nAPPENDED 原文".into(),
                }),
            }));
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: "/w".into(),
                system_prompt: Some("OLD_HOST_PROMPT".into()),
                persona: None,
            }));
        let (app, _client, all) = following(&host);
        match all.dispatch("/context persona", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains(&*t(Msg::PersonaExplicit)));
                assert!(text.contains(&*t(Msg::PersonaAppended)));
                assert!(text.ends_with("PERSONA\n\nAPPENDED 原文"));
                assert!(!text.contains("FULL_SYSTEM_SHOULD_NOT_BE_SHOWN"));
            }
            other => panic!("{other:?}"),
        }
        match all.dispatch("/context persona", &app.context()).await {
            Outcome::Said(text) => assert_eq!(text, t(Msg::PersonaUnavailable)),
            other => panic!("{other:?}"),
        }
    }

    /// A host that cannot say what the window is says nothing rather than
    /// `0 / 0`, and the counted half still reaches the person.
    #[tokio::test]
    async fn context_without_a_known_window_still_says_what_it_knows() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 0,
                used: 0,
                model: String::new(),
                working_dir: "/w".into(),
                persona: None,
                system_prompt: None,
            }));
        let (app, _client, all) = following(&host);
        match all.dispatch("/context", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("条事实"), "{text}");
                assert!(
                    !text.contains("0 / 0"),
                    "a window nobody knows is not a number: {text}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// `/usage` opens the settings panel on its Usage page, where the
    /// allowance is drawn — what is left, when a spent window comes back, and
    /// "not metered" said differently from "could not ask" (the page's own
    /// criteria in `modules::settings`). It asks the host nothing itself: the
    /// panel does, as it opens.
    #[tokio::test]
    async fn usage_opens_the_usage_page() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        assert!(matches!(
            all.dispatch("/usage", &app.context()).await,
            Outcome::Do(Action::OpenUsage)
        ));
        assert!(host.asked.lock().unwrap().is_empty());
    }

    /// `pin` / `unpin` 是整词,不是前缀。
    ///
    /// `strip_prefix("pin")` 让 `/cd pinia-app` 变成「把 ia-app 加书签」——
    /// 目录压根没进去,而屏上说标好了;`/cd unpinned-dir` 更坏,
    /// `starts_with("pin")` 是假,于是变成「取消标记 ned-dir」。两条都是
    /// 「看起来成功了、实际做的是另一件事」。
    #[tokio::test]
    async fn cd_reads_pin_as_a_word_not_as_a_prefix() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        // 没挂书签端口。真是子命令的话会在那里被拒,不是命令的话
        // 会走到换目录那一路 —— 两者答得不一样,正好用来分辨。
        let pinned = all.dispatch("/cd pinia-app", &app.context()).await;
        assert_ne!(
            pinned,
            Outcome::Refused(t(Msg::NoPlaces).into_owned()),
            "`pinia-app` 是个目录名,不是 `pin ia-app`"
        );
        let unpinned = all.dispatch("/cd unpinned-dir", &app.context()).await;
        assert_ne!(
            unpinned,
            Outcome::Refused(t(Msg::NoPlaces).into_owned()),
            "`unpinned-dir` 同理"
        );
        // 而真的子命令仍然是子命令。
        // A path spelled the way this host spells it: `/srv/x` is not absolute on
        // Windows, so the pin would ask the host to resolve it instead of reaching the
        // missing places port — a different refusal than the one asserted here.
        let target = if cfg!(windows) { r"C:\srv\x" } else { "/srv/x" };
        assert_eq!(
            all.dispatch(&format!("/cd pin {target}"), &app.context())
                .await,
            Outcome::Refused(t(Msg::NoPlaces).into_owned()),
            "后面跟空格的才是子命令"
        );
    }

    /// `/cd` browses. Before this it took a path a person had to already know,
    /// and tuix had a picker for exactly that reason (`modals/dir_picker.rs`).
    ///
    /// What the picks are is the point: stepping in is `/cd <path>/` and
    /// staying is `/cd <path>` — this same command — so the browser cannot
    /// drift away from the typed form, because it is the typed form.
    #[tokio::test]
    async fn cd_browses_rather_than_demanding_a_path_already_known() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        let dir = tempfile::tempdir().expect("tempdir");
        // Names that a random temp path cannot accidentally contain, so the
        // assertions below are about the listing and not about luck.
        std::fs::create_dir_all(dir.path().join("src-alpha")).expect("dir");
        std::fs::create_dir_all(dir.path().join("docs-beta")).expect("dir");
        std::fs::create_dir_all(dir.path().join(".hidden-gamma")).expect("dir");
        std::fs::write(dir.path().join("alpha-file.txt"), "x").expect("file");

        // The trailing slash is "browse from here", which is what picking a row
        // sends back in.
        let at = format!("/cd {}/", dir.path().display());
        let sheet = sheet_of(all.dispatch(&at, &app.context()).await);
        assert_eq!(sheet.page.id(), "cd");
        let text = sheet_text(&sheet);

        assert!(text.contains("src-alpha"), "{text}");
        assert!(text.contains("docs-beta"), "{text}");
        // A browser you cannot back out of is a trap.
        assert!(text.contains("上一层"), "{text}");
        // And one you cannot stop in is useless: stepping in has to be able to
        // end somewhere.
        assert!(text.contains("就在这儿干活"), "{text}");
        assert!(
            !text.contains("alpha-file"),
            "files are not directories: {text}"
        );
        assert!(
            !text.contains("hidden-gamma"),
            "dot directories stay out: {text}"
        );
        // Nothing was asked of the host: browsing is looking, not moving.
        assert!(
            host.asked.lock().unwrap().is_empty(),
            "looking at a directory must not move the session into it"
        );

        // And the way out. The "stay here" row sends `/cd <from>` with no
        // trailing slash, which is this — so a browser that could be stepped
        // into but never out of would fail here. It did: `from` kept the slash
        // it was browsed with, and the row read as "browse here" again.
        let stay = format!("/cd {}", dir.path().display());
        match all.dispatch(&stay, &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("picking a directory must move into it, not reopen: {other:?}"),
        }
        assert!(matches!(
            host.asked.lock().unwrap().first(),
            Some(HostCommand::ChangeDirectory { .. })
        ));
    }

    /// The words people type for a mode reach the one mode switch — they are
    /// not a second implementation that would drift from it.
    #[tokio::test]
    async fn plan_build_and_auto_are_the_one_mode_switch_under_other_names() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        for (typed, wanted) in [
            ("/plan", atomcode_host_api::Mode::Plan),
            ("/build", atomcode_host_api::Mode::Ask),
        ] {
            let _ = all.dispatch(typed, &app.context()).await;
            assert_eq!(
                host.asked.lock().unwrap().last(),
                Some(&HostCommand::SetMode {
                    session: "lead".into(),
                    mode: wanted,
                }),
                "{typed}"
            );
        }
        for typed in ["/auto", "/mode auto"] {
            assert!(
                matches!(all.dispatch(typed, &app.context()).await, Outcome::Said(text) if text == t(Msg::AutoEnabled))
            );
            assert_eq!(
                host.asked.lock().unwrap().last(),
                Some(&HostCommand::EnableAutoForProject {
                    session: "lead".into()
                })
            );
        }
        // And `/mode plan` still reaches the same place, so the two doors agree.
        let _ = all.dispatch("/mode plan", &app.context()).await;
        assert_eq!(
            host.asked.lock().unwrap().last(),
            Some(&HostCommand::SetMode {
                session: "lead".into(),
                mode: atomcode_host_api::Mode::Plan,
            })
        );
    }

    /// The two tables over the four modes agree, and both spellings of the one
    /// mode mean it.
    ///
    /// The cycle key builds a `/mode <word>` line from [`mode_word`], and the
    /// command reads it back with [`mode_named`]. A pair that disagreed — a word
    /// the command does not take, or a word that named a different mode — is the
    /// drift this pins, and it would show up as a key that says "no such mode"
    /// rather than as a wrong mode.
    #[test]
    fn every_mode_has_one_word_both_ways_and_the_cycle_visits_them_all() {
        use atomcode_host_api::Mode;
        for mode in [Mode::Plan, Mode::Ask, Mode::AcceptEdits, Mode::Auto] {
            let word = mode_word(mode);
            assert_eq!(mode_named(word), Some(mode), "`{word}` does not round-trip");
        }
        // The long spelling is the one mode, not a fifth.
        assert_eq!(mode_named("accept-edits"), Some(Mode::AcceptEdits));
        assert_eq!(mode_named("nonsense"), None);

        // Four steps from anywhere and the cycle is back where it started,
        // visiting each mode once — the property that makes the key usable
        // without looking.
        let mut seen = Vec::new();
        let mut mode = Mode::Ask;
        for _ in 0..4 {
            seen.push(mode);
            mode = mode.next();
        }
        assert_eq!(mode, Mode::Ask, "the cycle does not close");
        seen.sort_by_key(|m| mode_word(*m));
        seen.dedup();
        assert_eq!(seen.len(), 4, "the cycle skips a mode: {seen:?}");
    }

    /// `/autonomy` says whether the session is driving itself, and how far it
    /// has got — the thing the runtime publishes every round to a stream this
    /// screen is not on.
    #[tokio::test]
    async fn autonomy_says_what_the_session_is_doing_on_its_own() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Autonomy {
                running: Some(atomcode_host_api::Running {
                    usage: None,
                    recovering: false,
                    waiting_for_quota: false,
                    retry_in_secs: None,
                    goal_stage: None,
                    goal_detail: None,
                    kind: "goal".into(),
                    what: "测试全过".into(),
                    round: 3,
                    of: Some(20),
                    elapsed_secs: 252,
                    paused: None,
                }),
            }),
            Ok(HostReply::Autonomy {
                running: Some(atomcode_host_api::Running {
                    usage: None,
                    recovering: false,
                    waiting_for_quota: false,
                    retry_in_secs: None,
                    goal_stage: None,
                    goal_detail: None,
                    kind: "loop".into(),
                    what: "再看一遍".into(),
                    round: 9,
                    of: None,
                    elapsed_secs: 40,
                    paused: Some("PausedAtCap".into()),
                }),
            }),
            Ok(HostReply::Autonomy { running: None }),
        ]);
        let (app, _client, all) = following(&host);

        match all.dispatch("/autonomy", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("测试全过"), "{text}");
                assert!(text.contains("3/20"), "with a cap it says the cap: {text}");
                assert!(text.contains("4 分 12 秒"), "{text}");
            }
            other => panic!("{other:?}"),
        }
        match all.dispatch("/autonomy", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("循环") && text.contains("第 9 轮"), "{text}");
                assert!(!text.contains('/'), "no cap, no slash: {text}");
                assert!(text.contains("停着"), "a paused one says so: {text}");
            }
            other => panic!("{other:?}"),
        }
        // Idle is said, not refused.
        match all.dispatch("/autonomy", &app.context()).await {
            Outcome::Said(text) => assert!(text.contains("没有在自己干"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(host.asked.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn language_reads_and_writes_the_one_setting_it_names() {
        let host = Arc::new(Recording::default());
        let language = || atomcode_host_api::Setting {
            id: "language".into(),
            label: "语言".into(),
            value: "zh".into(),
            accepts: "zh | en".into(),
            applies: "下一回合".into(),
        };
        // Two readings, then the write, then a host that has no such setting.
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Settings {
                settings: vec![language()],
            }),
            Ok(HostReply::Settings {
                settings: vec![language()],
            }),
            Ok(HostReply::Done),
            Ok(HostReply::Settings {
                settings: Vec::new(),
            }),
        ]);
        let (app, _client, all) = following(&host);

        // With nothing after it, `/language` says what it is and what it
        // takes. It used to open `/config`'s value picker; `/config` is the
        // screen's settings panel now, and a session command cannot open a
        // screen panel for one row.
        match all.dispatch("/language", &app.context()).await {
            Outcome::Said(text) => {
                assert!(text.contains("zh") && text.contains("zh | en"), "{text}")
            }
            other => panic!("{other:?}"),
        }
        match all.dispatch("/language en", &app.context()).await {
            Outcome::Said(text) => assert!(text.contains("en"), "{text}"),
            other => panic!("{other:?}"),
        }
        // A host with no such setting says so rather than pretending.
        assert!(matches!(
            all.dispatch("/language en", &app.context()).await,
            Outcome::Refused(_)
        ));

        let lead = || "lead".to_string();
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::Settings { session: lead() },
                HostCommand::Settings { session: lead() },
                HostCommand::SetSetting {
                    session: lead(),
                    id: "language".into(),
                    value: "en".into(),
                },
                HostCommand::Settings { session: lead() },
            ],
            "the named door reads the setting, then writes it"
        );
    }

    /// `/diff git` asks the other question, and a row picked out of that
    /// listing opens the same one.
    ///
    /// **The scope has to travel with the row.** Each row's value is the
    /// command that opens it, so a `git` listing whose rows said `/diff <path>`
    /// would show the *session's* diff of a file the person picked out of the
    /// checkout's list — the same file, silently a different answer.
    #[tokio::test]
    async fn diff_git_asks_about_the_checkout_and_its_rows_stay_in_that_scope() {
        use atomcode_host_api::ChangeScope;
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Changes {
                files: vec![atomcode_host_api::ChangedFile {
                    path: "src/a.rs".into(),
                    added: 2,
                    removed: 1,
                    binary: false,
                    change: Some(atomcode_host_api::FileChange::Modified),
                    staged: true,
                }],
                diff: None,
                unavailable: None,
            }),
            Ok(HostReply::Changes {
                files: Vec::new(),
                diff: Some("@@ -1 +1 @@\n-a\n+b\n".into()),
                unavailable: None,
            }),
        ]);
        let (app, _client, all) = following(&host);

        let mut sheet = sheet_of(all.dispatch("/diff git", &app.context()).await);
        assert_eq!(sheet.page.id(), "diff");
        // The row says what it is and whether it is staged — the difference
        // between what a commit would take and what it would leave.
        let drawn = sheet_text(&sheet);
        assert!(
            drawn.contains("改过") && drawn.contains("已暂存"),
            "{drawn}"
        );

        // **Picking the row is what carries the scope**, and the value is where
        // it lives — not the label, which is just the path either way. Judged
        // by pressing Enter on it, because that is the only thing that reads
        // the value at all.
        let picked = press(&mut sheet, crate::surface::Key::Enter);
        assert_eq!(
            picked,
            crate::sheet::Step::Chose("/diff git src/a.rs".into()),
            "a row listed from the checkout opens the checkout's diff of it, \
             not the session's — same file, silently a different answer"
        );

        // And that command is the one that asks, and it opens the diff to
        // read. Going back to the listing is the sheet's (the list it was
        // picked from stays behind it, cursor and all), so nothing is
        // re-asked of the host and no scope can be swapped on the way back.
        let read = sheet_of(all.dispatch("/diff git src/a.rs", &app.context()).await);
        assert!(matches!(read.page, crate::sheet::Page::Read(_)), "{read:?}");
        assert_eq!(read.page.id(), "diff");
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::Changes {
                    session: "lead".into(),
                    file: None,
                    scope: ChangeScope::Workspace,
                },
                HostCommand::Changes {
                    session: "lead".into(),
                    file: Some("src/a.rs".into()),
                    scope: ChangeScope::Workspace,
                },
            ]
        );
    }

    /// Staged **and** changed again since is its own word.
    ///
    /// A commit made from that state takes something other than what is on
    /// screen, and that is the most expensive thing this listing can fail to
    /// say. Judged as a pure function so the wording needs no host, no
    /// repository and no session to reach.
    #[test]
    fn a_file_staged_and_edited_again_says_both() {
        use atomcode_host_api::FileChange as C;
        assert_eq!(change_word(C::Modified, true), Msg::DiffModifiedStaged);
        assert_eq!(change_word(C::Modified, false), Msg::DiffModified);
        assert_eq!(change_word(C::Added, true), Msg::DiffAddedStaged);
        assert_eq!(change_word(C::Deleted, true), Msg::DiffDeletedStaged);
        // Untracked is neither: git has never heard of the file, so "staged"
        // has nothing to be true of.
        assert_eq!(change_word(C::Untracked, false), Msg::DiffUntracked);
        assert_eq!(change_word(C::Untracked, true), Msg::DiffUntracked);
        // A letter this build does not know still reads as a change.
        assert_eq!(change_word(C::Other, false), Msg::DiffModified);
    }

    /// `/diff` answers the most-asked question of a coding session at two
    /// depths: which files, then what changed in one.
    ///
    /// "Cannot tell" and "nothing changed" are different answers — one is a
    /// session with no workspace snapshots, the other a session that has not
    /// touched anything — and a screen that said the same for both would send
    /// somebody looking for a bug that is not there.
    #[tokio::test]
    async fn diff_lists_what_changed_and_then_shows_one_of_them() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Changes {
                files: vec![
                    atomcode_host_api::ChangedFile {
                        path: "src/parser.rs".into(),
                        added: 12,
                        removed: 3,
                        binary: false,
                        change: None,
                        staged: false,
                    },
                    atomcode_host_api::ChangedFile {
                        path: "logo.png".into(),
                        added: 0,
                        removed: 0,
                        binary: true,
                        change: None,
                        staged: false,
                    },
                ],
                diff: None,
                unavailable: None,
            }),
            Ok(HostReply::Changes {
                files: Vec::new(),
                diff: Some("@@ -1 +1 @@\n-a\n+b\n".into()),
                unavailable: None,
            }),
            Ok(HostReply::Changes {
                files: Vec::new(),
                diff: None,
                unavailable: None,
            }),
            Ok(HostReply::Changes {
                files: Vec::new(),
                diff: None,
                unavailable: Some("这个会话不做工作区快照".into()),
            }),
        ]);
        let (app, _client, all) = following(&host);

        let list = sheet_of(all.dispatch("/diff", &app.context()).await);
        assert_eq!(list.page.id(), "diff");
        let read = sheet_of(all.dispatch("/diff src/parser.rs", &app.context()).await);
        let crate::sheet::Page::Read(page) = &read.page else {
            panic!("a diff to read: {read:?}");
        };
        // Numbered and signed the way the classic screen draws a diff, not
        // the raw `@@` text.
        let drawn = sheet_text(&read);
        assert!(!drawn.contains("@@"), "{drawn}");
        assert!(!page.lines.is_empty(), "{drawn}");
        // Changed nothing: said, not refused.
        match all.dispatch("/diff", &app.context()).await {
            Outcome::Said(text) => assert!(text.contains("还没有改过"), "{text}"),
            other => panic!("{other:?}"),
        }
        // Cannot tell: refused, with the host's own reason.
        match all.dispatch("/diff", &app.context()).await {
            Outcome::Refused(why) => assert!(why.contains("工作区快照"), "{why}"),
            other => panic!("{other:?}"),
        }

        let lead = || "lead".to_string();
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::Changes {
                    session: lead(),
                    file: None,
                    scope: atomcode_host_api::ChangeScope::Session,
                },
                HostCommand::Changes {
                    session: lead(),
                    file: Some("src/parser.rs".into()),
                    scope: atomcode_host_api::ChangeScope::Session,
                },
                HostCommand::Changes {
                    session: lead(),
                    file: None,
                    scope: atomcode_host_api::ChangeScope::Session,
                },
                HostCommand::Changes {
                    session: lead(),
                    file: None,
                    scope: atomcode_host_api::ChangeScope::Session,
                },
            ]
        );
    }

    /// Who is signed in, and the other thinking knob.
    ///
    /// `/think` is not `/effort`: one says whether the model thinks at all, the
    /// other how hard. Both are asked of the host against the session this
    /// screen follows.
    #[tokio::test]
    async fn who_is_signed_in_and_whether_the_model_thinks_at_all() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Identity {
                signed_in: true,
                who: Some("lichao".into()),
                detail: Some("li@example.com".into()),
                stored_at: None,
            }),
            Ok(HostReply::Identity {
                signed_in: false,
                who: None,
                detail: None,
                stored_at: None,
            }),
            Ok(HostReply::Settings {
                settings: vec![atomcode_host_api::Setting {
                    id: "thinking".into(),
                    label: "思考".into(),
                    value: "off".into(),
                    accepts: "on | off".into(),
                    applies: "下一回合".into(),
                }],
            }),
        ]);
        let (app, _client, all) = following(&host);
        assert_eq!(
            all.dispatch("/whoami", &app.context()).await,
            Outcome::Said("lichao · li@example.com".into())
        );
        // Nobody signed in is an answer, not a refusal.
        match all.dispatch("/whoami", &app.context()).await {
            Outcome::Said(text) => assert!(text.contains("没有人登录"), "{text}"),
            other => panic!("{other:?}"),
        }
        match all.dispatch("/think", &app.context()).await {
            Outcome::Said(text) => assert!(text.contains("off"), "{text}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            all.dispatch("/think on", &app.context()).await,
            Outcome::Said("思考：on".into())
        );
        assert!(matches!(
            all.dispatch("/think 一点点", &app.context()).await,
            Outcome::Refused(_)
        ));
        let lead = || "lead".to_string();
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![
                HostCommand::WhoAmI { session: lead() },
                HostCommand::WhoAmI { session: lead() },
                HostCommand::Thinking { session: lead() },
                HostCommand::SetThinking {
                    session: lead(),
                    on: true,
                },
            ],
            "the refused one asked nothing"
        );
    }

    /// A screen following a session the model has answered in, with `answer` as
    /// its last reply.
    fn answered(answer: &str) -> (App, Arc<Commands>, Arc<crate::surface::Headless>) {
        answered_on(answer, Arc::new(Recording::default()))
    }

    /// A host that says the session `lead` is working in `dir`. The id and the
    /// directory differ on purpose: a path joined onto the id is then a path
    /// that does not exist, which is what these commands once did.
    fn working_in(dir: &std::path::Path) -> Arc<Recording> {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: dir.display().to_string(),
                persona: None,
                system_prompt: None,
            }));
        host
    }

    fn answered_on(
        answer: &str,
        host: Arc<Recording>,
    ) -> (App, Arc<Commands>, Arc<crate::surface::Headless>) {
        answered_in_rounds(&[answer], host)
    }

    /// One turn whose reply came in several rounds — text, a tool, more text.
    fn answered_in_rounds(
        rounds: &[&str],
        host: Arc<Recording>,
    ) -> (App, Arc<Commands>, Arc<crate::surface::Headless>) {
        let mut events = vec![SessionEvent::UserMessage {
            turn: 1,
            text: "写个 hello".into(),
            images: Vec::new(),
        }];
        events.extend(
            rounds
                .iter()
                .enumerate()
                .map(|(i, text)| said_in_round(i as u32 + 1, text)),
        );
        with_events(events, host)
    }

    fn said_in_round(round: u32, text: &str) -> SessionEvent {
        SessionEvent::AssistantMessage {
            turn: 1,
            round,
            text: text.into(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            reasoning_blocks: Vec::new(),
            meta: None,
        }
    }

    /// The commands over a session whose log is exactly `events`.
    fn with_events(
        events: Vec<SessionEvent>,
        host: Arc<Recording>,
    ) -> (App, Arc<Commands>, Arc<crate::surface::Headless>) {
        let app = bare();
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, _agent) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, host);
        client.follow("lead");
        for (seq, event) in events.into_iter().enumerate() {
            client.keep(&atomcode_kernel::session::Committed {
                session: "lead".into(),
                seq: seq as u64 + 1,
                at: 0,
                event,
            });
        }
        let surface = crate::surface::Headless::new(80, 24);
        let ctx = app.context();
        let _ = ctx.provide::<crate::plugin::AgentClientSvc>(client);
        let _ = ctx.provide::<crate::plugin::SurfaceSvc>(surface.clone());
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(TakeAwayCommands));
        (app, all, surface)
    }

    /// The commands over a session whose log is exactly `events`, on a screen
    /// with **no clipboard** — the case where the refusal has to be about the
    /// clipboard rather than about the content.
    fn with_events_without_clipboard(
        events: Vec<SessionEvent>,
        host: Arc<Recording>,
    ) -> (App, Arc<Commands>) {
        let app = bare();
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, _agent) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, host);
        client.follow("lead");
        for (seq, event) in events.into_iter().enumerate() {
            client.keep(&atomcode_kernel::session::Committed {
                session: "lead".into(),
                seq: seq as u64 + 1,
                at: 0,
                event,
            });
        }
        let ctx = app.context();
        let _ = ctx.provide::<crate::plugin::AgentClientSvc>(client);
        // No `SurfaceSvc`: this screen has no clipboard at all.
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(TakeAwayCommands));
        (app, all)
    }

    /// A screen with no clipboard says **that**, not "there is nothing to copy".
    ///
    /// The clipboard is the more fundamental refusal: without one there is
    /// nothing to copy *into*, whatever the conversation holds. Answering
    /// "there is nothing to copy yet" would point the person at the wrong thing
    /// — their own conversation instead of their terminal.
    ///
    /// The conversation is **empty** on purpose: both content refusals ("nothing
    /// to copy yet", "no code block") would fire before the clipboard one, so
    /// only the order pins which refusal the person sees.
    #[tokio::test]
    async fn a_screen_without_a_clipboard_says_so_first() {
        let (app, all) = with_events_without_clipboard(Vec::new(), Arc::new(Recording::default()));
        let outcome = all.dispatch("/copy", &app.context()).await;
        match outcome {
            Outcome::Refused(reason) => {
                assert!(
                    reason.contains("剪贴板") || reason.contains("clipboard"),
                    "the refusal is about the clipboard, not about the content: {reason}"
                );
                assert!(
                    !reason.contains("还没有") && !reason.contains("nothing to copy"),
                    "and not the content refusal that would come first in the wrong order: {reason}"
                );
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn copy_code_keeps_yaml_source_without_its_surface_or_header() {
        let source = "services:\n  api:\n    image: server:latest\n\n    environment:\n      - WORKER_CONCURRENCY=2";
        let (app, all, surface) = answered(&format!("```yaml\n{source}\n```"));
        let _ = all.dispatch("/copy code", &app.context()).await;
        assert_eq!(surface.clipboard_text().as_deref(), Some(source));
    }

    /// `/copy code` takes the code out of the last answer and nothing else —
    /// not the prose around it, not the fences. Bare, it is the last block;
    /// the old spellings (`/copy N`, `/copy all`) still work, in any case.
    #[tokio::test]
    async fn copy_code_takes_the_code_out_of_the_last_answer() {
        let (app, all, surface) =
            answered("这样写:\n\n```rust\nfn main() {}\n```\n\n或者:\n\n```sh\necho hi\n```\n");
        let copied = |line: &'static str| {
            let all = all.clone();
            let ctx = app.context();
            let surface = surface.clone();
            async move {
                let outcome = all.dispatch(line, &ctx).await;
                (outcome, surface.clipboard_text())
            }
        };
        assert_eq!(copied("/copy code").await.1, Some("echo hi".into()));
        assert_eq!(copied("/copy code 1").await.1, Some("fn main() {}".into()));
        assert_eq!(
            copied("/copy CODE ALL").await.1,
            Some("fn main() {}\n\necho hi".into())
        );
        assert_eq!(copied("/copy 1").await.1, Some("fn main() {}".into()));
        assert_eq!(
            copied("/copy all").await.1,
            Some("fn main() {}\n\necho hi".into())
        );
        match copied("/copy code 2").await.0 {
            Outcome::Said(said) => assert!(said.contains('2') && said.contains('7'), "{said}"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            copied("/copy code 9").await.0,
            Outcome::Refused(_)
        ));
        assert!(matches!(
            copied("/copy nonsense").await.0,
            Outcome::Refused(_)
        ));

        // No code in the answer: `/copy code` says so, and says what to do.
        let (app, all, surface) = answered("没有代码,就这么说说");
        match all.dispatch("/copy code", &app.context()).await {
            Outcome::Refused(why) => assert!(why.contains("/copy"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(surface.clipboard_text(), None);
    }

    /// A plain `/copy` of a reply with nothing to pick out of it is the whole
    /// reply, at once — the report was `/copy` answering
    /// "no code block" to a reply that had none, and copying nothing.
    #[tokio::test]
    async fn copy_takes_a_reply_with_no_parts_whole_and_at_once() {
        let (app, all, surface) = answered("没有代码,就这么说说");
        match all.dispatch("/copy", &app.context()).await {
            Outcome::Said(said) => assert!(said.contains("1"), "{said}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(surface.clipboard_text(), Some("没有代码,就这么说说".into()));

        // Before anything was said there is nothing, and it says that — not
        // "no code block".
        let (app, all, surface) = answered("");
        assert!(matches!(
            all.dispatch("/copy", &app.context()).await,
            Outcome::Refused(_)
        ));
        assert_eq!(surface.clipboard_text(), None);
    }

    /// The reply is the whole turn's: code written before a tool ran is still
    /// in it, and `/copy code` finds it there.
    #[tokio::test]
    async fn copy_takes_the_whole_turn_not_only_its_last_round() {
        let (app, all, surface) = answered_in_rounds(
            &[
                "先写代码:\n\n```sh\nmake test\n```",
                "测试跑完了,全部通过。",
            ],
            Arc::new(Recording::default()),
        );
        let _ = all.dispatch("/copy msg", &app.context()).await;
        let copied = surface.clipboard_text().expect("copied");
        assert!(
            copied.contains("make test") && copied.contains("全部通过"),
            "{copied}"
        );
        let _ = all.dispatch("/copy code", &app.context()).await;
        assert_eq!(surface.clipboard_text(), Some("make test".into()));
    }

    /// What the projection puts between a turn's rounds as a user message — a
    /// todo reminder here — is not where the turn began: the code written
    /// before it is still the reply's.
    #[tokio::test]
    async fn copy_reaches_past_a_reminder_in_the_middle_of_the_turn() {
        let (app, all, surface) = with_events(
            vec![
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "写个 hello".into(),
                    images: Vec::new(),
                },
                said_in_round(1, "先写代码:\n\n```sh\nmake test\n```"),
                SessionEvent::Injected {
                    turn: 1,
                    text: "remember the todo list".into(),
                    origin: atomcode_kernel::session::InjectionOrigin::Reminder,
                },
                said_in_round(2, "测试跑完了,全部通过。"),
            ],
            Arc::new(Recording::default()),
        );
        let _ = all.dispatch("/copy code", &app.context()).await;
        assert_eq!(surface.clipboard_text(), Some("make test".into()));
        let _ = all.dispatch("/copy msg", &app.context()).await;
        let copied = surface.clipboard_text().expect("copied");
        assert!(
            copied.contains("make test") && copied.contains("全部通过"),
            "{copied}"
        );
    }

    /// Stopped mid-answer: the partial reply is on screen, and `/copy` takes
    /// it — the marker the cancel leaves is not something the person said.
    #[tokio::test]
    async fn copy_takes_the_partial_reply_after_a_cancel() {
        let (app, all, surface) = with_events(
            vec![
                SessionEvent::UserMessage {
                    turn: 1,
                    text: "写个 hello".into(),
                    images: Vec::new(),
                },
                SessionEvent::PartialReply {
                    turn: 1,
                    round: 1,
                    text: "写到一半的回答".into(),
                    reasoning: String::new(),
                },
                SessionEvent::Interrupted {
                    turn: 1,
                    undone: false,
                },
            ],
            Arc::new(Recording::default()),
        );
        match all.dispatch("/copy", &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(surface.clipboard_text(), Some("写到一半的回答".into()));
    }

    /// Fences as markdown has them: tildes too, and a longer fence holds a
    /// shorter one inside it rather than ending on it.
    #[test]
    fn code_blocks_read_both_fences_and_their_lengths() {
        let text = "~~~toml\na = 1\n~~~\n\n````md\n```rs\nfn x() {}\n```\n````\n";
        assert_eq!(
            code_blocks(text),
            vec!["a = 1".to_string(), "```rs\nfn x() {}\n```".to_string()]
        );
        // Unclosed: what was written still counts.
        assert_eq!(
            code_blocks("```sh\necho half"),
            vec!["echo half".to_string()]
        );
        // Backticks around words on one line are inline code, not a fence that
        // swallows everything after it.
        assert_eq!(
            code_blocks("```make```\nthen\n```sh\nls\n```"),
            vec!["ls".to_string()]
        );
    }

    fn code_blocks(text: &str) -> Vec<String> {
        reply_parts(text)
            .into_iter()
            .filter(|part| part.kind == PartKind::Code)
            .map(|part| part.text)
            .collect()
    }

    /// A block inside a list item stands as far in as the item's text; those
    /// columns are not the code's, and Python pasted with them does not run.
    #[test]
    fn code_inside_a_list_item_loses_the_lists_indent_and_keeps_its_own() {
        assert_eq!(
            code_blocks("1. 先跑:\n\n   ```py\n   if x:\n       go()\n\n   ```\n"),
            vec!["if x:\n    go()\n".to_string()]
        );
    }

    /// Quotes and code in the order the reply has them. A quote is a run of `>`
    /// lines, told from the next by the line between them; a fence inside it is
    /// part of it, and a `>` inside code is code.
    #[test]
    fn a_replys_parts_are_its_quotes_and_its_code_in_order() {
        let parts = reply_parts(
            "版本一\n> 288 天。  \n>\n> 继续。\n\n版本二\n> 3 月 19 日\n>第二行\n\n\
             ```sh\necho a > b\n> c\n```\n> ```\n> in a quote\n> ```\n>\n",
        );
        let seen: Vec<(PartKind, &str, &str)> = parts
            .iter()
            .map(|part| (part.kind, part.lang.as_str(), part.text.as_str()))
            .collect();
        assert_eq!(
            seen,
            vec![
                (PartKind::Quote, "", "288 天。\n\n继续。"),
                (PartKind::Quote, "", "3 月 19 日\n第二行"),
                (PartKind::Code, "sh", "echo a > b\n> c"),
                (PartKind::Quote, "", "```\nin a quote\n```"),
            ]
        );
    }

    /// The report: an answer that offers two drafts as quotes, and `/copy` could
    /// only take all of it. Now it lists what there is — the whole reply under
    /// the cursor — and each row copies exactly what it names.
    #[tokio::test]
    async fn copy_lists_the_parts_of_a_reply_that_has_any() {
        let (app, all, surface) = answered(
            "两个版本:\n\n版本一\n> 288 天,59 个版本。\n> 元旦快乐\n\n版本二\n> 3 月 19 日\n\n```sh\necho hi\n```",
        );
        let list = picked_from(all.dispatch("/copy", &app.context()).await);
        assert_eq!(
            surface.clipboard_text(),
            None,
            "nothing is copied by asking"
        );
        assert_eq!(list.cursor, 0);
        let labels: Vec<&str> = list.rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(
            labels[1..],
            ["288 天,59 个版本。", "3 月 19 日", "echo hi"],
            "no row for turning the list off where there is no setting to do it with"
        );
        assert_eq!(list.rows[1].preview, ["288 天,59 个版本。", "元旦快乐"]);

        for (row, want) in [
            (1, "288 天,59 个版本。\n元旦快乐"),
            (2, "3 月 19 日"),
            (3, "echo hi"),
        ] {
            let _ = all.dispatch(&list.rows[row].value, &app.context()).await;
            assert_eq!(surface.clipboard_text().as_deref(), Some(want));
        }
        let _ = all.dispatch(&list.rows[0].value, &app.context()).await;
        let whole = surface.clipboard_text().expect("copied");
        assert!(whole.starts_with("两个版本") && whole.ends_with("```"));

        // The same things, typed.
        let _ = all.dispatch("/copy quote 1", &app.context()).await;
        assert_eq!(
            surface.clipboard_text().as_deref(),
            Some("288 天,59 个版本。\n元旦快乐")
        );
        let _ = all.dispatch("/copy quote", &app.context()).await;
        assert_eq!(surface.clipboard_text().as_deref(), Some("3 月 19 日"));
        assert!(matches!(
            all.dispatch("/copy quote 3", &app.context()).await,
            Outcome::Refused(_)
        ));
    }

    /// The model answers again while the list is up: the rows still copy what
    /// they show, not whatever stands second in the new reply.
    #[tokio::test]
    async fn a_row_of_the_copy_list_copies_what_it_was_made_from() {
        let (app, all, surface) = answered("```sh\necho old\n```");
        let list = picked_from(all.dispatch("/copy", &app.context()).await);
        let client = app
            .context()
            .service::<crate::plugin::AgentClientSvc>()
            .expect("a client");
        for (seq, event) in [
            (
                3,
                SessionEvent::UserMessage {
                    turn: 2,
                    text: "再来".into(),
                    images: Vec::new(),
                },
            ),
            (
                4,
                SessionEvent::AssistantMessage {
                    turn: 2,
                    round: 1,
                    text: "```sh\necho new\n```".into(),
                    reasoning: String::new(),
                    tool_calls: Vec::new(),
                    reasoning_blocks: Vec::new(),
                    meta: None,
                },
            ),
        ] {
            client.keep(&atomcode_kernel::session::Committed {
                session: "lead".into(),
                seq,
                at: 0,
                event,
            });
        }
        let _ = all.dispatch(&list.rows[1].value, &app.context()).await;
        assert_eq!(surface.clipboard_text().as_deref(), Some("echo old"));
        let _ = all.dispatch("/copy code", &app.context()).await;
        assert_eq!(surface.clipboard_text().as_deref(), Some("echo new"));
    }

    /// The last row is for a person who always wants the whole reply: it copies
    /// it, and the next bare `/copy` does the same without asking.
    #[tokio::test]
    async fn the_copy_list_can_be_turned_off_from_itself() {
        let (app, all, surface) = answered("看:\n\n```sh\necho hi\n```");
        let settings = Arc::new(CopySettings::default());
        let _ = app
            .context()
            .provide::<crate::plugin::SettingsSvc>(settings.clone());
        let list = picked_from(all.dispatch("/copy", &app.context()).await);
        let last = list.rows.last().expect("rows").value.clone();
        assert!(matches!(
            all.dispatch(&last, &app.context()).await,
            Outcome::Said(_)
        ));
        assert!(settings.0.load(std::sync::atomic::Ordering::Relaxed));
        let whole = surface.clipboard_text().expect("copied");
        assert!(whole.contains("看") && whole.contains("echo hi"));

        let _ = all.dispatch("/copy code", &app.context()).await;
        assert!(matches!(
            all.dispatch("/copy", &app.context()).await,
            Outcome::Said(_)
        ));
        assert_eq!(surface.clipboard_text(), Some(whole));
    }

    /// The one setting `/copy` reads, `true` inside once it was turned off.
    #[derive(Default)]
    struct CopySettings(std::sync::atomic::AtomicBool);

    impl crate::settings::Settings for CopySettings {
        fn rows(&self) -> crate::settings::SettingsView {
            let off = self.0.load(std::sync::atomic::Ordering::Relaxed);
            crate::settings::SettingsView::new(vec![crate::settings::SettingRow {
                id: crate::settings::COPY_PICKER.into(),
                label: "copy".into(),
                value: (!off).to_string(),
                kind: crate::settings::SettingKind::Boolean,
                applies: crate::settings::Applies::Immediately,
            }])
        }
        fn set(&self, id: &str, value: &str) -> Result<crate::settings::SettingsView, String> {
            assert_eq!(id, crate::settings::COPY_PICKER);
            self.0
                .store(value == "false", std::sync::atomic::Ordering::Relaxed);
            Ok(self.rows())
        }
        fn reset(&self, id: &str) -> Result<crate::settings::SettingsView, String> {
            self.set(id, "true")
        }
    }

    fn picked_from(outcome: Outcome) -> crate::sheet::List {
        match outcome {
            Outcome::Do(Action::OpenSheet(sheet)) => match sheet.page {
                crate::sheet::Page::List(list) => list,
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
    }

    /// `/view` opens the file beside the code, without sending anything.
    #[tokio::test]
    async fn view_opens_a_file_without_putting_it_in_the_conversation() {
        let (app, all, _surface) = answered("好了");
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("main.rs");
        std::fs::write(&file, "fn main() {}\n").expect("write");
        match all
            .dispatch(&format!("/view {}", file.display()), &app.context())
            .await
        {
            Outcome::Do(Action::OpenSheet(sheet)) => {
                assert_eq!(sheet.page.id(), "view");
                assert!(sheet_text(&sheet).contains("fn main() {}"));
            }
            other => panic!("{other:?}"),
        }
        // Nothing was said to the model and nothing was written.
        assert!(matches!(
            all.dispatch("/view /nowhere/at/all", &app.context()).await,
            Outcome::Refused(_)
        ));
    }

    /// A relative path is beside the code the session works on — the directory
    /// the host names, not the session id this screen follows. The two were
    /// once confused: `/view src/main.rs` read `<id>/src/main.rs`, and only an
    /// absolute path ever worked.
    #[tokio::test]
    async fn view_reads_a_relative_path_in_the_working_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("note.txt"), "IN-THE-WORKING-DIR\n").expect("write");
        let (app, all, _surface) = answered_on("好了", working_in(dir.path()));
        let sheet = sheet_of(all.dispatch("/view note.txt", &app.context()).await);
        assert!(
            sheet_text(&sheet).contains("IN-THE-WORKING-DIR"),
            "the file beside the code opens"
        );
    }

    /// `/save` with a relative name — or none — writes into the working
    /// directory, which is what "beside the code" means.
    #[tokio::test]
    async fn save_writes_a_relative_name_into_the_working_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (app, all, _surface) = answered_on("写好了", working_in(dir.path()));
        match all.dispatch("/save 聊天.md", &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        assert!(
            dir.path().join("聊天.md").is_file(),
            "saved beside the code"
        );

        let (app, all, _surface) = answered_on("写好了", working_in(dir.path()));
        match all.dispatch("/save", &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("a bare /save has somewhere to go: {other:?}"),
        }
        assert!(
            dir.path().join("atomcode-lead.md").is_file(),
            "the default name lands in the working directory too"
        );
    }

    /// A path only the host can place is not guessed at: when the host does not
    /// say where the session works (this one answers `Context` with `Done`), a
    /// relative name is refused rather than written under whatever the screen
    /// happens to hold.
    #[tokio::test]
    async fn a_relative_path_with_no_one_to_place_it_is_refused() {
        let (app, all, _surface) = answered("写好了");
        // The reason, not just a refusal: joined onto the session id the write
        // fails too, and would be refused for the wrong reason.
        match all.dispatch("/save 聊天.md", &app.context()).await {
            Outcome::Refused(why) => assert_eq!(
                why,
                t(Msg::HostSaidSomethingElse {
                    reply: &format!("{:?}", HostReply::Done),
                }),
                "{why}"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// A host that is there but cannot answer says why — it is not reported as
    /// no host at all, which would send a person looking for the wrong fault.
    #[tokio::test]
    async fn a_host_that_cannot_place_a_path_says_why() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().push_back(Err(HostError::Busy {
            reason: "rebuilding".into(),
        }));
        let (app, all, _surface) = answered_on("好了", host);
        match all.dispatch("/view note.txt", &app.context()).await {
            Outcome::Refused(why) => assert_eq!(
                why,
                refusal(HostError::Busy {
                    reason: "rebuilding".into()
                }),
                "the host's own reason, not NoHost"
            ),
            other => panic!("{other:?}"),
        }
    }

    /// Opening Status does not wait for host requests or print a transcript answer.
    #[tokio::test]
    async fn status_opens_the_status_page_without_waiting_for_the_host() {
        let host = Arc::new(Recording::default());
        let (app, _client, all) = following(&host);
        assert!(matches!(
            all.dispatch("/status", &app.context()).await,
            Outcome::Do(Action::OpenStatus)
        ));
        assert!(host.asked.lock().unwrap().is_empty());
    }

    /// `/cd pin` with no directory marks the one the session is working in.
    #[tokio::test]
    async fn cd_pin_marks_the_working_directory() {
        #[derive(Default)]
        struct Kept {
            pinned: std::sync::Mutex<Vec<String>>,
            unpinned: std::sync::Mutex<Vec<String>>,
        }
        #[async_trait]
        impl crate::places::Places for Kept {
            async fn bookmarks(&self) -> Vec<String> {
                Vec::new()
            }
            async fn pin(&self, dir: &str) -> Result<(), String> {
                self.pinned.lock().unwrap().push(dir.to_string());
                Ok(())
            }
            async fn unpin(&self, dir: &str) -> Result<(), String> {
                self.unpinned.lock().unwrap().push(dir.to_string());
                Ok(())
            }
        }
        let dir = tempfile::tempdir().expect("tempdir");
        // One answer per relative place asked about: bare, `src`, `src` again.
        let host = working_in(dir.path());
        for _ in 0..2 {
            host.replies
                .lock()
                .unwrap()
                .push_back(Ok(HostReply::Context {
                    window: 1,
                    used: 0,
                    model: "m".into(),
                    working_dir: dir.path().display().to_string(),
                    persona: None,
                    system_prompt: None,
                }));
        }
        let (app, _client, all) = following(&host);
        let kept = Arc::new(Kept::default());
        let _ = app
            .context()
            .provide::<crate::plugin::PlacesSvc>(kept.clone());
        let _ = all.dispatch("/cd pin", &app.context()).await;
        // A named directory is placed the way `/view` places a file: a mark
        // that only means something from wherever the process was started is
        // not a mark, and `unpin` must name the same string `pin` stored.
        let _ = all.dispatch("/cd pin src", &app.context()).await;
        let _ = all.dispatch("/cd unpin src", &app.context()).await;
        let src = dir.path().join("src").display().to_string();
        let mut pinned = vec![dir.path().display().to_string(), src.clone()];
        if let Some(home) = crate::text::home_dir() {
            let _ = all.dispatch("/cd pin ~/proj", &app.context()).await;
            pinned.push(home.join("proj").display().to_string());
        }
        assert_eq!(
            *kept.pinned.lock().unwrap(),
            pinned,
            "the marks are places, not the session id or the text as typed"
        );
        assert_eq!(*kept.unpinned.lock().unwrap(), vec![src]);
    }

    /// A file too long to show is shown as far as it goes — **and the title
    /// says so**. A viewer that silently stops at line 1000 is a viewer that
    /// tells you the file ends there.
    #[tokio::test]
    async fn view_clips_a_long_file_and_the_title_says_how_far_it_got() {
        let (app, all, _surface) = answered("好了");
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("long.log");
        let body: String = (0..VIEW_MAX_LINES + 500)
            .map(|i| format!("line {i}\n"))
            .collect();
        std::fs::write(&file, body).expect("write");
        match all
            .dispatch(&format!("/view {}", file.display()), &app.context())
            .await
        {
            Outcome::Do(Action::OpenSheet(sheet)) => {
                let title = sheet_text(&sheet)
                    .lines()
                    .nth(1)
                    .unwrap_or_default()
                    .to_string();
                assert!(
                    title.contains(&VIEW_MAX_LINES.to_string()),
                    "the title must say how much is missing: {title}"
                );
            }
            other => panic!("{other:?}"),
        }
    }

    /// `/view ~/notes.md` means the file in the home directory — the path a
    /// person types is the path this screen printed at them.
    ///
    /// Judged here rather than through a dispatch, because a dispatch would
    /// have to own the machine's `HOME` to have an opinion.
    #[test]
    fn view_resolves_a_typed_tilde_before_deciding_it_is_relative() {
        let home = std::path::Path::new("/home/me");
        assert_eq!(
            view_path("~/notes.md", "/work/proj", Some(home)),
            std::path::PathBuf::from("/home/me/notes.md"),
            "an unexpanded ~ is relative, and would land under the working dir"
        );
        // The two paths that were already right stay right.
        assert_eq!(
            view_path("/etc/hosts", "/work/proj", Some(home)),
            std::path::PathBuf::from("/etc/hosts")
        );
        assert_eq!(
            view_path("src/main.rs", "/work/proj", Some(home)),
            std::path::PathBuf::from("/work/proj/src/main.rs")
        );
    }

    /// The three caps, each judged against a file of a few bytes rather than
    /// one of eight megabytes — which is what `view_file_within` is for.
    #[test]
    fn each_cap_leaves_its_own_mark() {
        let dir = tempfile::tempdir().expect("tempdir");

        // Lines: two kept of four, and it admits there were more.
        let lines = dir.path().join("lines.txt");
        std::fs::write(&lines, "a\nb\nc\nd\n").expect("write");
        let seen = view_file_within(&lines, 1024, 2, 100)
            .expect("read")
            .expect("text");
        assert_eq!(seen.body, "a\nb\n");
        assert!(seen.at_line_cap, "it stopped early and must say so");
        assert!(!seen.at_byte_cap);

        // Bytes: the read stops, and that is a different notice from the line
        // cap because the count of what is missing is unknown, not merely large.
        let big = dir.path().join("big.txt");
        std::fs::write(&big, "0123456789abcdef").expect("write");
        let seen = view_file_within(&big, 8, 100, 100)
            .expect("read")
            .expect("text");
        assert_eq!(seen.body, "01234567\n");
        assert!(seen.at_byte_cap);

        // Columns: the long line is cut, kept, and counted — one line of a
        // minified bundle must not become the whole screen.
        let wide = dir.path().join("wide.js");
        std::fs::write(&wide, "short\n".to_string() + &"x".repeat(50)).expect("write");
        let seen = view_file_within(&wide, 1024, 100, 10)
            .expect("read")
            .expect("text");
        assert_eq!(seen.long_lines, 1, "the cut lines are counted");
        assert_eq!(
            seen.body.lines().last().map(str::len),
            Some(10),
            "cut to the cap, not dropped"
        );
    }

    /// A binary is refused by name, not drawn. Opening one in a text viewer
    /// fills the screen with nothing and whatever escapes happened to be in it.
    #[tokio::test]
    async fn view_refuses_a_file_that_is_not_text() {
        let (app, all, _surface) = answered("好了");
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.png");
        std::fs::write(&file, [0x89, b'P', b'N', b'G', 0x00, 0x1a, 0x0a]).expect("write");
        match all
            .dispatch(&format!("/view {}", file.display()), &app.context())
            .await
        {
            Outcome::Refused(_) => {}
            other => panic!("a binary must not be drawn: {other:?}"),
        }
    }

    /// `/save` writes the conversation as markdown, beside the code the session
    /// is working on.
    #[tokio::test]
    async fn save_writes_the_conversation_as_markdown() {
        let (app, all, _surface) = answered("写好了");
        let dir = tempfile::tempdir().expect("tempdir");
        let into = dir.path().join("聊天.md");
        match all
            .dispatch(&format!("/save {}", into.display()), &app.context())
            .await
        {
            Outcome::Said(text) => assert!(text.contains("聊天.md"), "{text}"),
            other => panic!("{other:?}"),
        }
        let written = std::fs::read_to_string(&into).expect("written");
        assert!(
            written.contains("## 我") && written.contains("写个 hello"),
            "{written}"
        );
        assert!(
            written.contains("## 模型") && written.contains("写好了"),
            "{written}"
        );
    }

    /// `/save` does not write over a file it did not write.
    ///
    /// The failure this rules out is losing work to a typo: `/save Cargo.toml`
    /// replaces a source file with a transcript, silently, and the only notice
    /// is the success line. A `.md` target is a previous save being replaced,
    /// which is what saving again means.
    #[tokio::test]
    async fn save_refuses_to_overwrite_a_file_it_did_not_write() {
        let (app, all, _surface) = answered("写好了");
        let dir = tempfile::tempdir().expect("tempdir");

        let source = dir.path().join("Cargo.toml");
        std::fs::write(&source, "[package]\nname = \"mine\"\n").expect("write");
        match all
            .dispatch(&format!("/save {}", source.display()), &app.context())
            .await
        {
            Outcome::Refused(_) => {}
            other => panic!("a source file must survive a typo: {other:?}"),
        }
        assert!(
            std::fs::read_to_string(&source)
                .expect("still there")
                .contains("name = \"mine\""),
            "and it is untouched"
        );

        // Saving again over a previous save is the ordinary case and goes
        // through — refusing that would make the command usable once.
        let again = dir.path().join("notes.md");
        std::fs::write(&again, "old").expect("write");
        match all
            .dispatch(&format!("/save {}", again.display()), &app.context())
            .await
        {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        assert!(
            !std::fs::read_to_string(&again)
                .expect("read")
                .contains("old"),
            "the previous save was replaced"
        );

        // A path that is not there yet is written, whatever its extension.
        let fresh = dir.path().join("fresh.txt");
        match all
            .dispatch(&format!("/save {}", fresh.display()), &app.context())
            .await
        {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        assert!(fresh.exists());
    }

    /// `/whoami` also says where the credential that says so is kept.
    ///
    /// The question this answers is the one asked *after* the name comes back
    /// wrong — which file do I delete, which one did I copy to the other
    /// machine. So it is its own line and the last one: pushed onto the first,
    /// it would cost the name its place for a path nobody reads until
    /// something is broken.
    ///
    /// A host that signs in some other way sends nothing, and then this says
    /// nothing rather than a line with an empty path in it. The end-to-end
    /// half is the `stored_at` in the reply reaching the words at all — the
    /// contract grew a field and a screen that ignored it would look exactly
    /// like one that did not.
    #[tokio::test]
    async fn whoami_says_where_the_credential_is_kept() {
        let host = Arc::new(Recording::default());
        host.replies.lock().unwrap().extend([
            Ok(HostReply::Identity {
                signed_in: true,
                who: Some("李超".into()),
                detail: Some("me@example.com".into()),
                stored_at: Some("/tmp/nowhere/auth.json".into()),
            }),
            Ok(HostReply::Identity {
                signed_in: true,
                who: Some("李超".into()),
                detail: None,
                stored_at: None,
            }),
        ]);
        let (app, _client, all) = following(&host);

        match all.dispatch("/whoami", &app.context()).await {
            Outcome::Said(said) => {
                let (first, rest) = said.split_once('\n').expect("two lines: {said}");
                assert!(
                    first.contains("李超") && first.contains("me@example.com"),
                    "who they are comes first: {said}"
                );
                assert!(
                    rest.contains("/tmp/nowhere/auth.json"),
                    "and where it is kept is its own line: {said}"
                );
            }
            other => panic!("{other:?}"),
        }
        // A host with nothing to say about a file says nothing.
        match all.dispatch("/whoami", &app.context()).await {
            Outcome::Said(said) => assert_eq!(said, "李超"),
            other => panic!("{other:?}"),
        }
    }

    /// `/copy msg` takes the whole reply, not just the code in it.
    ///
    /// The other half of what people do with an answer: a block is for
    /// running, the message is for pasting into an issue or a review — and
    /// that is exactly when dragging across a wrapped terminal picks up
    /// gutters and fold marks.
    #[tokio::test]
    async fn copy_msg_takes_the_whole_reply_prose_and_all() {
        let (app, all, surface) = answered("先说一句,然后:\n\n```rs\nfn main() {}\n```\n");
        match all.dispatch("/copy msg", &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        let copied = surface.clipboard_text().expect("something was copied");
        assert!(copied.contains("先说一句"), "the prose is in it: {copied}");
        assert!(copied.contains("fn main"), "and the code: {copied}");

        // And the block form still copies only the block, or the two would be
        // one command with a confusing argument.
        match all.dispatch("/copy code", &app.context()).await {
            Outcome::Said(_) => {}
            other => panic!("{other:?}"),
        }
        let block = surface.clipboard_text().expect("copied");
        assert!(!block.contains("先说一句"), "{block}");
    }

    /// `/paste` names its source and nothing else.
    ///
    /// **Thinner than it was, on purpose.** It used to read the clipboard here
    /// and hand back `Action::Paste(text)`; that is why the command was
    /// text-only, and why a clipboard picture had no road on a terminal that
    /// eats ctrl-v. Resolving the source moved to the handler, where the
    /// clipboard is read once and a picture can attach — so what is left to
    /// judge here is the routing and where a named path is, and the substance
    /// is judged in
    /// `attach::{from_clipboard, from_file}` and by the two `e2e` judgements
    /// that press the keys.
    #[tokio::test]
    async fn paste_names_its_source_and_leaves_the_reading_to_the_handler() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (app, _client, _) = following(&working_in(dir.path()));
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(ScreenCommands));

        assert_eq!(
            all.dispatch("/paste", &app.context()).await,
            Outcome::Do(Action::PasteFrom(None)),
            "no argument is the clipboard"
        );
        // A path is placed here, where the host can be asked: the handler is
        // synchronous and holds only the session id, which is not a directory.
        if let Some(home) = crate::text::home_dir() {
            assert_eq!(
                all.dispatch("/paste ~/shot.png", &app.context()).await,
                Outcome::Do(Action::PasteFrom(Some(
                    home.join("shot.png").display().to_string()
                ))),
                "`~` is the home directory, and needs no host"
            );
        }
        // The host's one answer is still unspent: `~` did not ask for it.
        assert_eq!(
            all.dispatch("/paste shot.png", &app.context()).await,
            Outcome::Do(Action::PasteFrom(Some(
                dir.path().join("shot.png").display().to_string()
            ))),
            "a relative path is in the working directory, not under the session id"
        );
    }

    /// `/team` and `/todo` take a named state, and refuse a word they do not
    /// know.
    ///
    /// **The refusal is the point.** `args` used to be dropped on the floor, so
    /// `/team stauts` toggled the panel: a typo that did something. The named
    /// states are the other half — `show` has to mean show, and a toggle means
    /// the opposite of itself every other time, which is unusable from a script
    /// or from a session just resumed onto another screen.
    #[tokio::test]
    async fn error_details_are_accessible_without_a_pointer() {
        let app = bare();
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(ScreenCommands));
        assert!(matches!(
            all.dispatch("/errors", &app.context()).await,
            Outcome::Do(Action::ToggleFold("provider_diagnostic"))
        ));
        assert!(matches!(
            all.dispatch("/errors show", &app.context()).await,
            Outcome::Do(Action::SetFold(
                "provider_diagnostic",
                crate::host::Showing::Open
            ))
        ));
        assert!(matches!(
            all.dispatch("/errors hide", &app.context()).await,
            Outcome::Do(Action::SetFold(
                "provider_diagnostic",
                crate::host::Showing::Folded
            ))
        ));
        assert!(matches!(
            all.dispatch("/errors typo", &app.context()).await,
            Outcome::Refused(_)
        ));
    }

    #[tokio::test]
    async fn team_and_todo_take_a_named_state_and_refuse_anything_else() {
        use crate::host::Showing;
        let app = bare();
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(ScreenCommands));

        assert!(
            matches!(
                all.dispatch("/team", &app.context()).await,
                Outcome::Do(Action::ToggleFold(_))
            ),
            "/team bare is still the toggle"
        );
        // `/todo` bare prints the plan (`todo_prints_the_plan_even_once_it_is_finished`);
        // its toggle is the named one.
        assert!(
            matches!(
                all.dispatch("/todo toggle", &app.context()).await,
                Outcome::Do(Action::ToggleFold("todo"))
            ),
            "/todo toggle"
        );
        for name in ["team", "todo"] {
            for word in ["show", "open"] {
                assert!(
                    matches!(
                        all.dispatch(&format!("/{name} {word}"), &app.context())
                            .await,
                        Outcome::Do(Action::SetFold(_, Showing::Open))
                    ),
                    "/{name} {word}"
                );
            }
            for word in ["hide", "fold", "close"] {
                assert!(
                    matches!(
                        all.dispatch(&format!("/{name} {word}"), &app.context())
                            .await,
                        Outcome::Do(Action::SetFold(_, Showing::Folded))
                    ),
                    "/{name} {word}"
                );
            }
            match all
                .dispatch(&format!("/{name} stauts"), &app.context())
                .await
            {
                Outcome::Refused(why) => {
                    assert!(why.contains("show") && why.contains("hide"), "{why}")
                }
                other => panic!("a typo must never act: {other:?}"),
            }
        }
    }

    /// **`/todo` prints the plan, finished or not.** Once every item is done
    /// the panel leaves (`modules::todo`), and `/todo` is how the list is read
    /// after that — as `atomcode-tuix`'s `/todo` prints it. A toggle there did
    /// nothing a person could see: the panel it would open was empty.
    #[tokio::test]
    async fn todo_prints_the_plan_even_once_it_is_finished() {
        let app = bare();
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, mut agent) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, Arc::new(Recording::default()));
        client.follow("lead");
        let ctx = app.context();
        let _ = ctx.provide::<crate::plugin::AgentClientSvc>(client.clone());
        let all = Arc::new(Commands::new());
        let _ = all.add(Arc::new(ScreenCommands));

        match all.dispatch("/todo", &ctx).await {
            Outcome::Said(said) => {
                assert_eq!(
                    said,
                    crate::i18n::product::t(crate::i18n::product::Msg::TodoNoPlan).into_owned(),
                    "no plan yet"
                )
            }
            other => panic!("{other:?}"),
        }

        client.keep(&atomcode_kernel::session::Committed {
            session: "lead".into(),
            seq: 1,
            at: 0,
            event: SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: String::new(),
                reasoning: String::new(),
                tool_calls: vec![atomcode_kernel::tool::ToolCall {
                    id: "c1".into(),
                    name: "todowrite".into(),
                    arguments: r#"{"todos":[{"content":"读代码","status":"completed"},{"content":"跑测试","status":"completed"}]}"#.into(),
                }],
                reasoning_blocks: Vec::new(),
                meta: None,
            },
        });
        match all.dispatch("/todo", &ctx).await {
            Outcome::Said(said) => {
                assert!(said.starts_with(&*t(Msg::TodoListed)), "{said}");
                assert!(said.contains("读代码") && said.contains("跑测试"), "{said}");
            }
            other => panic!("{other:?}"),
        }
        match all.dispatch("/todo stauts", &ctx).await {
            Outcome::Refused(why) => assert!(why.contains("toggle"), "{why}"),
            other => panic!("{other:?}"),
        }

        // The edits go to the session's own `todo` command, words as typed —
        // the task keeps its case even though the verb is matched without it.
        while agent.try_recv().is_ok() {}
        for line in ["/todo ADD Fix The Bug", "/todo clear"] {
            assert!(
                matches!(all.dispatch(line, &ctx).await, Outcome::Quiet),
                "{line}"
            );
        }
        let invoked: Vec<(String, String)> = std::iter::from_fn(|| agent.try_recv().ok())
            .filter_map(|command| match command {
                atomcode_kernel::event::AgentCommand::Invoke { name, args, .. } => {
                    Some((name, args))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            invoked,
            [
                ("todo".to_string(), "ADD Fix The Bug".to_string()),
                ("todo".to_string(), "clear".to_string()),
            ]
        );
    }

    /// And a named state is flat: asking twice for the same one leaves it
    /// there, where a toggle would have taken it away again.
    #[test]
    fn asking_for_a_state_twice_leaves_it_in_that_state() {
        use crate::host::{Presentation, Showing};
        let mut p = Presentation::default_folds();
        p.show_as("team", Showing::Folded);
        p.show_as("team", Showing::Folded);
        assert_eq!(p.showing("team"), Showing::Folded);
        p.toggle("team");
        assert_eq!(
            p.showing("team"),
            Showing::Open,
            "and the toggle still steps"
        );
    }

    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    /// `/review`'s compact syntax becomes the tool's explicit schema.
    ///
    /// Judged on the prompt rather than through a session: what this command
    /// *means* is the arguments it names, and the session it goes to is the
    /// host's business (`/background` and `StartBackground` are judged there).
    #[test]
    fn a_review_prompt_names_the_scope_and_depth_the_tool_takes() {
        let bare = review_prompt("");
        assert!(
            bare.contains(r#"{"scope":{"kind":"working_tree"}}"#),
            "{bare}"
        );
        assert!(bare.contains("code_review"), "it names the tool: {bare}");
        assert!(!bare.contains("depth"), "no depth unless asked: {bare}");
        assert!(
            !review_prompt("staged").contains("depth"),
            "a scope alone is not a depth"
        );

        assert!(
            review_prompt("staged").contains(r#"{"scope":{"kind":"staged"}}"#),
            "{}",
            review_prompt("staged")
        );

        // A ref is the committed range, not the legacy top-level `base` field,
        // whose diff quietly included the working tree as a side effect.
        let range = review_prompt("release/v5.1.0");
        assert!(
            range.contains(r#"{"kind":"range","base":"release/v5.1.0","head":"HEAD"}"#),
            "{range}"
        );

        // A ref that needs escaping cannot break the arguments it sits in.
        let odd = review_prompt("odd\"ref");
        assert!(odd.contains(r#""base":"odd\"ref""#), "{odd}");

        // Depth is a keyword before the scope, alone or with one.
        let deep = review_prompt("deep");
        assert_eq!(deep.lines().next(), Some("/review deep"));
        assert!(
            deep.contains(r#""depth":"deep""#) && deep.contains(r#""kind":"working_tree""#),
            "{deep}"
        );
        let both = review_prompt("deep+verify staged");
        assert!(
            both.contains(r#""depth":"deep+verify""#) && both.contains(r#""kind":"staged""#),
            "{both}"
        );
        // A ref that merely starts with those letters is a ref, not a depth.
        let named = review_prompt("deeper");
        assert!(named.contains(r#""base":"deeper""#), "{named}");
        assert!(!named.contains("depth"), "{named}");

        // Words that cannot be a ref are what to look at, not a base: the
        // range stays the default, and the words reach the reviewer.
        let said = review_prompt("下代码改动");
        assert!(
            said.contains(r#""scope":{"kind":"working_tree"}"#),
            "{said}"
        );
        assert!(said.contains("下代码改动"), "{said}");
        assert!(!said.contains(r#""base""#), "{said}");
        assert_eq!(
            review_what("下代码改动"),
            format!("{} · 下代码改动", t(Msg::ReviewWhatUncommitted))
        );
        // A ref, then words: both.
        let both = review_prompt("deep main 看看鉴权");
        assert!(
            both.contains(r#""base":"main""#) && both.contains(r#""depth":"deep""#),
            "{both}"
        );
        assert!(both.ends_with("看看鉴权"), "{both}");
        // An option is never a ref: it would reach git as a flag.
        let flag = review_prompt("--output=x");
        assert!(!flag.contains(r#""base""#), "{flag}");
    }

    #[test]
    fn review_constraints_are_in_tool_arguments() {
        for instruction in [
            "只给结论，不要修改代码",
            "审计并修复确认的问题",
            "重点检查 \"鉴权\"\n只给结论",
        ] {
            let prompt = review_prompt(&format!("deep staged {instruction}"));
            let args = prompt
                .split("tool with ")
                .nth(1)
                .unwrap()
                .split(", then give me")
                .next()
                .unwrap();
            let args: serde_json::Value = serde_json::from_str(args).unwrap();
            assert_eq!(args["instructions"], instruction);
            assert_eq!(args["scope"]["kind"], "staged");
            assert_eq!(args["depth"], "deep");
        }
    }

    /// A set that carries `/review` the way the agent's catalog does — and, like
    /// it, carries nothing at *mount* time: the description arrives after the
    /// tree is built, which is why the mount itself never clashes.
    struct AgentReview {
        told: std::sync::atomic::AtomicBool,
    }

    impl AgentReview {
        fn new() -> Self {
            Self {
                told: std::sync::atomic::AtomicBool::new(false),
            }
        }
        /// The description arrived: now its catalog lists `review`.
        fn described(&self) {
            self.told.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[async_trait]
    impl CommandSet for AgentReview {
        fn id(&self) -> &'static str {
            "cmd-agent-catalog"
        }
        fn commands(&self) -> Vec<Command> {
            if !self.told.load(std::sync::atomic::Ordering::SeqCst) {
                return Vec::new();
            }
            vec![Command::said(
                "review",
                "让评审员看一遍现在的改动；只读，不改".into(),
            )]
        }
        async fn run(&self, _name: &str, _args: &str, _ctx: &Context) -> Outcome {
            Outcome::Said("inline".into())
        }
    }

    /// `/review` is the screen's own, and the screen says so out loud.
    ///
    /// The agent's catalog carries a `review` too — `atomcode-harness`'s
    /// `ReviewCommand`, its reviewer run in this conversation — and it mounts
    /// after this set. `CommandSet::overrides` is the only way a name may be
    /// claimed twice, so the claim is written down rather than left to mount
    /// order. `spec` also has a local picker over its runtime catalog command.
    /// The dispatch below says whose review command actually runs, since
    /// the screen's refuses for want of a host and the agent's would have said
    /// `inline`.
    #[tokio::test]
    async fn review_takes_the_name_from_the_agent_catalog() {
        assert_eq!(
            SessionCommands.overrides(),
            vec!["review", "spec"],
            "the claim is what makes the overlap legal"
        );

        let c = Commands::new();
        c.add(Arc::new(SessionCommands)).unwrap();
        let agent = Arc::new(AgentReview::new());
        c.add(agent.clone())
            .expect("nothing clashes at mount: no description has arrived yet");
        agent.described();

        assert_eq!(
            c.all().iter().filter(|x| x.name == "review").count(),
            1,
            "one /review, not two"
        );
        let app = bare();
        assert_eq!(
            c.dispatch("/review", &app.context()).await,
            Outcome::Refused(t(Msg::NoAgent).into_owned()),
            "the screen's own /review ran (it refuses for want of an agent), \
             not the agent's catalog one (which would have said `inline`)"
        );

        // Mount order is not what decides it. The other order — the agent's
        // description already in hand when the screen's set arrives, so *this*
        // set is the incoming one — ends in the same place, and the claim is
        // what makes it legal: without it `add` refuses the overlap outright.
        let reversed = Commands::new();
        let agent = Arc::new(AgentReview::new());
        agent.described();
        reversed.add(agent).unwrap();
        reversed
            .add(Arc::new(SessionCommands))
            .expect("the claim makes the overlap legal, whichever mounts first");
        assert_eq!(
            reversed.all().iter().filter(|x| x.name == "review").count(),
            1,
            "still one /review"
        );
    }

    fn bare() -> App {
        App::new(PluginRegistry::new(), ConfigTree::default())
    }

    /// The five shipped sets, assembled directly.
    ///
    /// Whether these are the sets a real screen gets is not this test's job any
    /// more — `crate::rows::SCREEN` decides that, and `rows`' own tests check
    /// that every row it names exists. What is tested here is the property that
    /// survives either way: the shipped sets do not collide, and `/help`
    /// renders them.
    fn builtin_for_test() -> Arc<Commands> {
        let c = Arc::new(Commands::new());
        let _ = c.add(Arc::new(ScreenCommands));
        let _ = c.add(Arc::new(SessionCommands));
        let _ = c.add(Arc::new(PluginCommands));
        let _ = c.add(Arc::new(ToolCommands));
        let _ = c.add(Arc::new(SetupCommands));
        let _ = c.add(Arc::new(TakeAwayCommands));
        let _ = c.add(Arc::new(ImportCommands));
        let _ = c.add(Arc::new(HelpCommands { all: c.clone() }));
        c
    }

    /// The launcher's commands and the agent's are checked where they are all
    /// mounted together (`atomcode-cli/tests/tui_front.rs`).
    #[test]
    fn every_shipped_command_has_a_group_in_help() {
        let ungrouped: Vec<Command> = builtin_for_test()
            .all()
            .into_iter()
            .filter(|c| c.category == Category::Other)
            .collect();
        assert!(ungrouped.is_empty(), "{ungrouped:?}");
    }

    /// A built-in is placed by name; what a person installed is their own; a
    /// built-in nobody placed is left where the launcher's test finds it.
    #[test]
    fn the_agents_commands_are_grouped_by_what_they_are() {
        use atomcode_kernel::agent::{CommandDescription, CommandTarget};
        let group = |name: &str, usage: Option<PMsg<'static>>, target| {
            agent_category(&CommandDescription {
                name: name.into(),
                usage: usage.map(|u| pt(u).into_owned()),
                target,
                ..Default::default()
            })
        };
        let session = CommandTarget::Session;
        let agent = CommandTarget::Agent;
        assert_eq!(group("goal", None, session), Category::Task);
        assert_eq!(group("stop", None, agent), Category::Task);
        assert_eq!(
            group("tidy", Some(PMsg::CmdCatalogPromptCommandUsage), session),
            Category::Custom
        );
        assert_eq!(group("from-a-plugin", None, agent), Category::Custom);
        assert_eq!(group("brand-new", None, session), Category::Other);
    }

    fn work_sheet_text(outcome: Outcome) -> String {
        let Outcome::Do(Action::OpenSheet(sheet)) = outcome else {
            panic!("{outcome:?}");
        };
        match sheet.page {
            crate::sheet::Page::List(list) if list.rows.is_empty() => list.empty,
            crate::sheet::Page::List(list) => list
                .rows
                .iter()
                .map(|row| format!("{} · {}", row.label, row.about))
                .collect::<Vec<_>>()
                .join("\n"),
            crate::sheet::Page::Doc(doc) => doc
                .lines(200)
                .iter()
                .map(crate::frame::Line::plain)
                .collect::<Vec<_>>()
                .join("\n"),
            other => panic!("{other:?}"),
        }
    }

    /// `/work` lists the shell jobs still running, one row each.
    ///
    /// The host owns the table, so the screen asks and draws what it is
    /// given — it never keeps a list of its own.
    #[tokio::test]
    async fn work_lists_the_jobs_the_host_holds() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobs {
                goes_on: false,
                jobs: vec![
                    atomcode_host_api::BackgroundJob {
                        job_id: "bg-1".into(),
                        command: "cargo build".into(),
                        state: atomcode_host_api::BackgroundJobState::Running,
                        started_at: 0,
                        left_running: false,
                        // The list is an index: it carries no output.
                        output_tail: String::new(),
                    },
                    atomcode_host_api::BackgroundJob {
                        job_id: "bg-2".into(),
                        command: "npm run dev".into(),
                        state: atomcode_host_api::BackgroundJobState::Exited { code: 0 },
                        started_at: 0,
                        left_running: false,
                        output_tail: String::new(),
                    },
                ],
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work", &app.context()).await);
        assert!(said.contains("bg-1"), "{said}");
        assert!(said.contains("cargo build"), "{said}");
        assert!(said.contains("bg-2"), "{said}");
        assert!(
            matches!(
                host.asked.lock().unwrap().first(),
                Some(HostCommand::BackgroundJobs)
            ),
            "asked: {:?}",
            host.asked.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn work_panel_search_stays_local_and_enter_opens_the_matching_job() {
        use crate::sheet::{self, Step};
        use crate::surface::{Key, KeyPress};

        let host = Arc::new(Recording::default());
        let job = atomcode_host_api::BackgroundJob {
            job_id: "bg-52".into(),
            command: "npm run dev".into(),
            state: atomcode_host_api::BackgroundJobState::Running,
            started_at: 0,
            left_running: false,
            output_tail: String::new(),
        };
        host.replies.lock().unwrap().extend([
            Ok(HostReply::BackgroundJobs {
                goes_on: false,
                jobs: vec![job.clone()],
            }),
            Ok(HostReply::BackgroundJobDetail { job }),
        ]);
        let (app, _client, all) = following(&host);
        let Outcome::Do(Action::OpenSheet(mut panel)) = all.dispatch("/work", &app.context()).await
        else {
            panic!("expected a job list panel");
        };
        for ch in "npm".chars() {
            assert_eq!(
                sheet::key(&mut panel, KeyPress::plain(Key::Char(ch)), 8),
                Step::Stay
            );
        }
        assert_eq!(host.asked.lock().unwrap().len(), 1);
        let Step::Chose(command) = sheet::key(&mut panel, KeyPress::plain(Key::Enter), 8) else {
            panic!("expected a job detail command");
        };
        assert_eq!(command, "/work see bg-52");
        assert!(
            work_sheet_text(all.dispatch(&command, &app.context()).await).contains("npm run dev")
        );
        assert!(matches!(
            host.asked.lock().unwrap().as_slice(),
            [HostCommand::BackgroundJobs, HostCommand::BackgroundJob { job_id }] if job_id == "bg-52"
        ));
    }

    /// A command written across lines still takes exactly one row: the list is
    /// one row per job.
    #[tokio::test]
    async fn work_keeps_a_multi_line_command_on_one_row() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobs {
                goes_on: false,
                jobs: vec![atomcode_host_api::BackgroundJob {
                    job_id: "bg-4".into(),
                    command: "cargo build\n  && cargo test".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 0,
                    left_running: false,
                    output_tail: String::new(),
                }],
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work", &app.context()).await);
        assert_eq!(said.lines().count(), 1, "one row per job: {said}");
        assert!(said.contains("cargo build && cargo test"), "{said}");
    }

    /// A command that carries terminal escapes shows the command, not the
    /// escapes — the same fence the rest of the screen puts in front of
    /// foreign text.
    #[tokio::test]
    async fn work_does_not_show_the_escapes_inside_a_command() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobs {
                goes_on: false,
                jobs: vec![atomcode_host_api::BackgroundJob {
                    job_id: "bg-5".into(),
                    command: "\x1b[32mcargo build\x1b[0m".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 0,
                    left_running: false,
                    output_tail: String::new(),
                }],
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work", &app.context()).await);
        assert!(said.contains("cargo build"), "{said}");
        assert!(
            !said.contains('\x1b'),
            "no escape reaches the screen: {said:?}"
        );
        assert!(!said.contains("[32m"), "nor the rest of it: {said:?}");
    }

    /// The detail keeps the command whole — the escapes go, the line
    /// structure stays, because the detail is where the whole command belongs.
    #[tokio::test]
    async fn work_see_keeps_the_command_whole_but_not_its_escapes() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDetail {
                job: atomcode_host_api::BackgroundJob {
                    job_id: "bg-6".into(),
                    command: "\x1b[32mcargo build\n&& cargo test\x1b[0m".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 1_758_000_000_000,
                    left_running: false,
                    output_tail: String::new(),
                },
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work see bg-6", &app.context()).await);
        assert!(said.contains("cargo build"), "{said}");
        assert!(
            said.contains("&& cargo test"),
            "the command is whole: {said}"
        );
        assert!(
            !said.contains('\x1b'),
            "no escape reaches the screen: {said:?}"
        );
    }

    /// The output goes through the same fence as the command: a job's output
    /// is foreign text like any other, and the screen's last line of defence
    /// is here rather than in whoever produced it.
    #[tokio::test]
    async fn work_see_does_not_show_the_escapes_inside_the_output() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDetail {
                job: atomcode_host_api::BackgroundJob {
                    job_id: "bg-7".into(),
                    command: "cargo build".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 1_758_000_000_000,
                    left_running: false,
                    output_tail: "\x1b[32mCompiling\x1b[0m".into(),
                },
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work see bg-7", &app.context()).await);
        assert!(said.contains("Compiling"), "{said}");
        assert!(
            !said.contains('\x1b'),
            "no escape reaches the screen: {said:?}"
        );
        assert!(!said.contains("[32m"), "nor the rest of it: {said:?}");
    }

    /// The three states, each in its own words — and the leftover child
    /// spelled out, since that is the fact the whole view exists for.
    #[test]
    fn a_job_says_which_state_it_is_in() {
        let job = |state, left_running: bool| atomcode_host_api::BackgroundJob {
            job_id: "bg-1".into(),
            command: "cargo build".into(),
            state,
            started_at: 0,
            left_running,
            output_tail: String::new(),
        };
        use atomcode_host_api::BackgroundJobState as S;
        assert_eq!(
            work_state_words(&job(S::Running, false)),
            t(Msg::WorkStateRunning)
        );
        assert_eq!(
            work_state_words(&job(S::Exited { code: 3 }, false)),
            t(Msg::WorkStateExited { code: 3 })
        );
        assert_eq!(
            work_state_words(&job(S::Killed, false)),
            t(Msg::WorkStateKilled)
        );
        // The leftover child says so on top of the state, not instead of it.
        assert_eq!(
            work_state_words(&job(S::Exited { code: 0 }, true)),
            format!(
                "{} {}",
                t(Msg::WorkStateExited { code: 0 }),
                t(Msg::WorkLeftRunning)
            )
        );
    }

    /// No job at all is said as such — not an empty list that reads like a
    /// screen that failed to answer.
    #[tokio::test]
    async fn work_says_when_nothing_is_running() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobs {
                jobs: vec![],
                goes_on: false,
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work", &app.context()).await);
        assert_eq!(said, t(Msg::WorkEmpty));
    }

    /// `/work drop bg-2` throws that job away — the tree stopped and the
    /// entry gone, which is what the host reports back.
    #[tokio::test]
    async fn work_drop_names_the_job_it_dropped() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDropped {
                job_id: "bg-2".into(),
                signalled: true,
            }));
        let (app, _client, all) = following(&host);
        let said = match all.dispatch("/work drop bg-2", &app.context()).await {
            Outcome::Said(said) => said,
            other => panic!("{other:?}"),
        };
        assert!(said.contains("bg-2"), "{said}");
        assert!(
            matches!(
                host.asked.lock().unwrap().first(),
                Some(HostCommand::DropBackgroundJob { job_id }) if job_id == "bg-2"
            ),
            "asked: {:?}",
            host.asked.lock().unwrap()
        );
    }

    /// A job that had already finished has nothing to stop — and the screen
    /// says *that*, not that it stopped a tree which was already gone.
    #[tokio::test]
    async fn work_drop_says_when_there_was_nothing_to_stop() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDropped {
                job_id: "bg-3".into(),
                signalled: false,
            }));
        let (app, _client, all) = following(&host);
        let said = match all.dispatch("/work drop bg-3", &app.context()).await {
            Outcome::Said(said) => said,
            other => panic!("{other:?}"),
        };
        assert_eq!(said, t(Msg::WorkDroppedAlreadyFinished { job_id: "bg-3" }));
    }

    /// `/work see bg-2` reads one job — with what it wrote, which is the
    /// reason a person asks about one job instead of the list.
    #[tokio::test]
    async fn work_see_shows_the_output_of_one_job() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDetail {
                job: atomcode_host_api::BackgroundJob {
                    job_id: "bg-2".into(),
                    command: "npm run dev".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 1_758_000_000_000,
                    left_running: false,
                    output_tail: "listening on 3000".into(),
                },
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work see bg-2", &app.context()).await);
        assert!(said.contains("bg-2"), "{said}");
        assert!(said.contains("listening on 3000"), "{said}");
        assert!(said.contains("started ") || said.contains(" 起"), "{said}");
    }

    /// A job with no readable start time says nothing about when it started —
    /// no "started -" after a word that promised a time.
    #[tokio::test]
    async fn work_see_omits_the_start_time_when_it_is_unknown() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobDetail {
                job: atomcode_host_api::BackgroundJob {
                    job_id: "bg-2".into(),
                    command: "npm run dev".into(),
                    state: atomcode_host_api::BackgroundJobState::Running,
                    started_at: 0,
                    left_running: false,
                    output_tail: "listening on 3000".into(),
                },
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work see bg-2", &app.context()).await);
        assert!(said.contains("bg-2"), "{said}");
        assert!(!said.contains("started"), "no promise of a time: {said}");
        assert!(!said.contains(" 起"), "no promise of a time: {said}");
    }

    /// A shell that exited while what it started still holds the output is
    /// not drawn as merely "exited": that leftover child is exactly what may
    /// still hold the port, and `/work` exists to make it visible.
    #[tokio::test]
    async fn work_says_when_a_job_left_its_child_running() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::BackgroundJobs {
                goes_on: false,
                jobs: vec![atomcode_host_api::BackgroundJob {
                    job_id: "bg-3".into(),
                    command: "npm run dev &".into(),
                    state: atomcode_host_api::BackgroundJobState::Exited { code: 0 },
                    started_at: 0,
                    left_running: true,
                    output_tail: String::new(),
                }],
            }));
        let (app, _client, all) = following(&host);
        let said = work_sheet_text(all.dispatch("/work", &app.context()).await);
        assert!(said.contains("bg-3"), "{said}");
        assert!(
            said.contains(t(Msg::WorkLeftRunning).as_ref()),
            "the leftover child is the point: {said}"
        );
    }

    /// A job the list showed a moment ago can be gone — the model's
    /// `bash_poll` collects it. Say that, and name the id, rather than
    /// borrowing the "the session has been changed" sentence.
    #[tokio::test]
    async fn work_see_says_when_the_job_is_gone() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Err(HostError::NotFound));
        let (app, _client, all) = following(&host);
        let said = match all.dispatch("/work see bg-9", &app.context()).await {
            Outcome::Refused(said) => said,
            other => panic!("{other:?}"),
        };
        assert_eq!(said, t(Msg::WorkNoSuchJob { job_id: "bg-9" }));
    }

    /// Same for a drop of a job that is no longer there: "no such job", not a
    /// failure to stop something that was never running.
    #[tokio::test]
    async fn work_drop_says_when_the_job_is_gone() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Err(HostError::NotFound));
        let (app, _client, all) = following(&host);
        let said = match all.dispatch("/work drop bg-9", &app.context()).await {
            Outcome::Refused(said) => said,
            other => panic!("{other:?}"),
        };
        assert_eq!(said, t(Msg::WorkNoSuchJob { job_id: "bg-9" }));
    }

    /// A job the host could not safely signal is **kept**, not dropped.
    ///
    /// The screen says so in its own language. The host's English sentence
    /// would otherwise land here verbatim — and a person reading a Chinese
    /// screen would be told about it in English.
    ///
    /// **The id carries a placeholder-shaped text on purpose.** `t` and
    /// `t_verbatim` differ on exactly this: `t` fills the build's own
    /// placeholders, `t_verbatim` leaves them. The screen renders this
    /// sentence verbatim, so an id that came back filled in would mean the
    /// screen had rewritten what the job was called.
    #[tokio::test]
    async fn work_drop_says_when_the_job_was_kept() {
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Err(HostError::BackgroundJobKept {
                job_id: "bg-{user_dir}".into(),
            }));
        let (app, _client, all) = following(&host);
        let said = match all.dispatch("/work drop bg-4", &app.context()).await {
            Outcome::Refused(said) => said,
            other => panic!("{other:?}"),
        };
        // **`t_verbatim`, not `t`.** The screen renders this sentence
        // verbatim, so the assertion reads it the same way — and the
        // placeholder-shaped id makes the difference visible.
        assert_eq!(
            said,
            t_verbatim(Msg::WorkKept {
                job_id: "bg-{user_dir}"
            })
        );
        assert!(
            said.contains("{user_dir}"),
            "the id's own braces are not replaced: {said}"
        );
    }

    /// `/work` and `/bg` are different things, so the menu must not offer one
    /// under the other's name.
    #[test]
    fn work_is_not_an_alias_of_bg() {
        let all = builtin_for_test();
        let commands = all.all();
        let work = commands.iter().find(|c| c.name == "work").expect("/work");
        let bg = commands
            .iter()
            .find(|c| c.name == "background")
            .expect("/bg");
        assert!(
            !work.aliases.iter().any(|a| *a == "bg"),
            "/work must not answer to /bg"
        );
        assert!(
            !bg.aliases.iter().any(|a| *a == "work"),
            "/bg must not answer to /work"
        );
    }

    #[test]
    fn the_shipped_set_mounts_without_conflicting_with_itself() {
        let c = builtin_for_test();
        let names: Vec<_> = c.all().iter().map(|x| x.name.to_string()).collect();
        assert!(["help", "compact", "effort"]
            .iter()
            .all(|n| names.contains(&n.to_string())));
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "no duplicates: {names:?}");
    }

    #[test]
    fn language_offers_its_values_inline_not_as_free_text() {
        let c = builtin_for_test();
        let language = c.find("language").expect("language is a command");
        assert!(
            language.takes.is_none(),
            "the closed set is shown in the slash menu"
        );
        let values: Vec<&str> = language.options.iter().map(|o| o.value.as_ref()).collect();
        assert_eq!(values, ["auto", "en", "zh_CN"]);
        assert!(language
            .options
            .iter()
            .all(|option| !option.about.trim().is_empty()));
    }

    #[test]
    fn effort_offers_its_levels_inline_not_a_modal() {
        // The levels are a closed set, so the slash menu expands `/effort` into
        // one row per level (the way `/` shows commands) instead of a modal. The
        // registry entry carries them as options — every level plus `default` —
        // and no `takes` sentence, which is what makes the menu expand rather
        // than complete-with-a-space.
        let c = builtin_for_test();
        let effort = c.find("effort").expect("effort is a command");
        assert!(
            effort.takes.is_none(),
            "no arg sentence: the menu expands the levels instead"
        );
        let values: Vec<&str> = effort.options.iter().map(|o| o.value.as_ref()).collect();
        for level in atomcode_harness::REASONING_EFFORT_LEVELS {
            assert!(values.contains(&level), "offers `{level}`: {values:?}");
        }
        assert_eq!(
            values.last(),
            Some(&"default"),
            "`default` is the last row: {values:?}"
        );
    }

    /// 菜单是一张表:每一行的描述都在同一格开始。
    ///
    /// 判据压在整张已发行命令表上,而不是一个自己造的小列表:会不会破列取决于
    /// 表里有哪些行、它们的参数说明有多长,而这两件事只有表自己知道 —— `/plugin`
    /// 的取值清单是一整句用法,`/cd` 的也一样。读的是面板真正画出来的那几行,
    /// 所以被验证的是看见的东西,不是某个自己算的列宽。
    #[test]
    #[allow(
        clippy::string_slice,
        reason = "test: `at` is a `find` on the same row, a char boundary"
    )]
    fn every_gloss_in_the_shipped_menu_starts_in_one_cell() {
        let c = builtin_for_test();
        let items: Vec<crate::menu::Item> = c
            .matching("")
            .iter()
            .map(|command| command.menu_row())
            .collect();
        assert!(items.len() > 30, "命令表太薄了: {}", items.len());

        let cells = gloss_cells(&items);
        assert_eq!(
            cells.iter().filter(|c| c.is_some()).count(),
            items.iter().filter(|i| !i.about.is_empty()).count(),
            "有描述的行没被读全"
        );
        let column = cells[0].expect("第一行有描述");
        assert!(
            cells.iter().all(|c| *c == Some(column)),
            "描述没齐在同一格: {cells:?}"
        );
        // 而且这一格就在整表最宽的名字后面两个空格:表里没有任何一行把列顶开。
        // 顶开的那一行,正是这条判据要挡住的东西 —— `/plugin` 的参数说明曾经
        // 长的就是它。
        let widest = items
            .iter()
            .map(|i| crate::width::str_width(&i.label))
            .max()
            .expect("表不是空的");
        assert_eq!(
            column,
            widest + 5,
            "最宽的名字是 {widest} 格,描述却从 {column} 格开始:有行把这一列顶开了"
        );

        // 窗口在光标下滚动时这一列不动:列宽是照着整张表量的,不是照着屏幕上那十行。
        for cursor in [0, 12, items.len() - 1] {
            let mut list = crate::menu::Slash::new(items.clone());
            list.move_by(cursor as i32);
            let start = list.window(10);
            for (i, row) in list
                .render(crate::frame::Rect::new(0, 0, 400, 10), 10)
                .iter()
                .enumerate()
            {
                let item = &items[start + i];
                if item.about.is_empty() {
                    continue;
                }
                let row = row.plain();
                let at = row
                    .find(item.about.as_str())
                    .unwrap_or_else(|| panic!("/{} 的描述没画在行里: {row}", item.label));
                assert_eq!(
                    crate::width::str_width(&row[..at]),
                    column,
                    "光标在第 {cursor} 行时 /{} 的描述不在列上: {row}",
                    item.label
                );
            }
        }
    }

    /// 每一行的描述从第几格开始(`None` = 这行没有描述),读的是面板画出来的那几行。
    ///
    /// 行宽给足,免得面板把行尾切掉:这里问的是列,不是截断。顺带钉住行尾那条规矩 ——
    /// 参数说明在描述**之后**,两者之间不隔着命令名。
    #[allow(
        clippy::string_slice,
        reason = "test: `at` is a `find` on the same row, a char boundary"
    )]
    fn gloss_cells(items: &[crate::menu::Item]) -> Vec<Option<usize>> {
        let list = crate::menu::Slash::new(items.to_vec());
        let rows = list.render(
            crate::frame::Rect::new(0, 0, 400, items.len() as u16),
            items.len(),
        );
        items
            .iter()
            .zip(&rows)
            .map(|(item, line)| {
                if item.about.is_empty() {
                    return None;
                }
                let row = line.plain();
                let at = row
                    .find(item.about.as_str())
                    .unwrap_or_else(|| panic!("/{} 的描述没画在行里: {row}", item.label));
                if !item.hint.is_empty() {
                    let hint = row.find(&item.hint).expect("行尾说明也画在行里");
                    assert!(hint > at, "/{} 的参数说明跑到了描述前面: {row}", item.label);
                }
                Some(crate::width::str_width(&row[..at]))
            })
            .collect()
    }

    #[tokio::test]
    async fn recent_places_skips_missing_paths_and_files_before_filling_the_list() {
        let root = tempfile::tempdir().unwrap();
        let removed = root.path().join("removed");
        std::fs::create_dir(&removed).unwrap();
        std::fs::remove_dir(&removed).unwrap();
        let file = root.path().join("file");
        std::fs::write(&file, "not a directory").unwrap();
        let dirs: Vec<String> = (0..7)
            .map(|n| {
                let dir = root.path().join(format!("project-{n}"));
                std::fs::create_dir(&dir).unwrap();
                dir.display().to_string()
            })
            .collect();
        let mut paths = vec![removed.display().to_string(); 6];
        paths.push(file.display().to_string());
        paths.extend([dirs[0].clone(), dirs[1].clone(), dirs[1].clone()]);
        paths.extend(dirs[2..].iter().cloned());
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Sessions {
                hints: Default::default(),
                sessions: paths
                    .into_iter()
                    .enumerate()
                    .map(|(n, dir)| atomcode_host_api::StoredSession {
                        id: format!("session-{n}"),
                        title: None,
                        working_dir: Some(dir),
                        created_at: 0,
                        updated_at: 0,
                        turns: 1,
                        needs_newer_version: false,
                        scheduled: false,
                        held: None,
                        ..Default::default()
                    })
                    .collect(),
            }));
        let places = recent_places(Some(host), &dirs[0], &[dirs[1].clone()]).await;
        assert_eq!(places, dirs[2..7]);
    }

    /// `/cd` 先给「我要去哪儿」的答案,再给「这儿有什么」:标过的目录排最前,
    /// 其次是最近在里面干过活的,最后才是当前目录底下的东西。
    #[tokio::test]
    async fn cd_offers_marked_places_then_recent_ones() {
        struct Marked;
        #[async_trait]
        impl crate::places::Places for Marked {
            async fn bookmarks(&self) -> Vec<String> {
                vec!["/w/marked".to_string()]
            }
            async fn pin(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
            async fn unpin(&self, _: &str) -> Result<(), String> {
                Ok(())
            }
        }
        let here = tempfile::tempdir().unwrap();
        std::fs::create_dir(here.path().join("under-here")).unwrap();
        let recent_dir = tempfile::tempdir().unwrap();
        let recent_path = recent_dir.path().display().to_string();
        let host = Arc::new(Recording::default());
        // 先问工作目录,再问会话目录。
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Context {
                window: 1,
                used: 0,
                model: "m".into(),
                working_dir: here.path().display().to_string(),
                persona: None,
                system_prompt: None,
            }));
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::Sessions {
                hints: Default::default(),
                sessions: vec![
                    atomcode_host_api::StoredSession {
                        id: "one".into(),
                        title: None,
                        working_dir: Some(recent_path.clone()),
                        created_at: 0,
                        updated_at: 2,
                        turns: 1,
                        needs_newer_version: false,
                        scheduled: false,
                        held: None,
                        ..Default::default()
                    },
                    atomcode_host_api::StoredSession {
                        id: "two".into(),
                        title: None,
                        working_dir: Some("/w/marked".into()),
                        created_at: 0,
                        updated_at: 1,
                        turns: 1,
                        needs_newer_version: false,
                        scheduled: false,
                        held: None,
                        ..Default::default()
                    },
                ],
            }));
        let (app, _client, all) = following(&host);
        let _ = app
            .context()
            .provide::<crate::plugin::PlacesSvc>(Arc::new(Marked));
        let mut sheet = sheet_of(all.dispatch("/cd", &app.context()).await);
        assert_eq!(sheet.page.id(), "cd");
        let text = sheet_text(&sheet);
        let marked = text
            .find("/w/marked")
            .unwrap_or_else(|| panic!("标过的在里面:{text}"));
        let recent = text
            .find(&recent_path)
            .unwrap_or_else(|| panic!("最近去过的在里面:{text}"));
        assert!(marked < recent, "标过的排在最近去过的前面:\n{text}");
        assert_eq!(
            text.matches("/w/marked").count(),
            1,
            "同一个地方只出现一次——它既是标过的又是最近去过的:\n{text}"
        );
        // 而底下浏览的是**宿主说的工作目录**,不是这块屏幕跟着的会话 id:
        // 裸 `/cd` 曾经拿会话 id 当路径去读,于是只会报「读不了」。
        assert!(
            text.contains("under-here"),
            "浏览的是当前工作目录底下的东西:\n{text}"
        );

        // 人本来就知道路径的那一半:列表里一条都不匹配时,回车去的就是打出来的
        // 那个地方。此前这是个死键,只能关掉列表重打一遍命令。
        for ch in "/srv/deploy".chars() {
            crate::sheet::key(
                &mut sheet,
                crate::surface::KeyPress::ch(ch),
                crate::sheet::READ_ROWS,
            );
        }
        assert_eq!(
            press(&mut sheet, crate::surface::Key::Enter),
            crate::sheet::Step::Chose("/cd /srv/deploy".into()),
            "打出来的路径就是要去的地方"
        );
    }

    /// The classic screen's name for "how do I use this" reaches the listing
    /// this screen already has, rather than a second help written from the same
    /// thirteen lines.
    #[tokio::test]
    async fn the_classic_name_for_help_reaches_it() {
        let c = builtin_for_test();
        let (_, list) = help_opened(&c, "/guide").await;
        assert!(list.rows.iter().any(|r| r.value == "/help"));
        // One row in the menu, annotated — not a second entry competing with it.
        assert_eq!(c.all().iter().filter(|c| c.name == "help").count(), 1);
        assert_eq!(
            c.find("guide").expect("the alias resolves").display_name(),
            "help (guide)"
        );
    }

    #[tokio::test]
    async fn a_command_whose_seam_is_missing_says_so_instead_of_panicking() {
        let c = builtin_for_test();
        let app = bare(); // no session, no control, no tools
        for line in ["/compact", "/context", "/clear", "/resume", "/effort high"] {
            match c.dispatch(line, &app.context()).await {
                Outcome::Refused(m) => assert!(!m.is_empty(), "{line} refused with nothing"),
                other => panic!("{line} should refuse, got {other:?}"),
            }
        }
    }

    /// `/agents` is how a person reaches a member the team strip no longer has a
    /// row for: the roster it reads keeps the stopped ones (`docs/adr/0023` §5),
    /// and picking one asks the screen to look at it rather than switching from
    /// inside the command.
    #[tokio::test]
    async fn agents_lists_stopped_members_and_picking_one_asks_the_screen() {
        let c = builtin_for_test();
        let app = bare();
        let roster = Arc::new(crate::plugin::Roster::default());
        // One member running, one stopped.
        roster.note_for_test("lead/scout", "scout", false);
        roster.note_for_test("lead/lib", "lib", true);
        let _ = app
            .context()
            .provide::<crate::plugin::TeamRosterSvc>(roster.clone());
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        let _ = app
            .context()
            .provide::<crate::plugin::AgentClientSvc>(client);

        let sheet = sheet_of(c.dispatch("/agents", &app.context()).await);
        assert_eq!(sheet.page.id(), "agents", "the sheet says what it is");

        // The lead is a row, and so is every member — the stopped one included,
        // saying that it has stopped so nobody wonders why the strip is bare.
        let said = sheet_text(&sheet);
        assert!(said.contains("main"), "the lead is a row:\n{said}");
        assert!(said.contains("scout"), "the running one:\n{said}");
        assert!(
            said.contains("lib") && said.contains("已停"),
            "the stopped one is listed, and says so:\n{said}"
        );

        // And the pick is an action, not a switch done here.
        assert_eq!(
            c.dispatch("/look lead/lib", &app.context()).await,
            Outcome::Do(Action::LookAt("lead/lib".into()))
        );
        // Not listed: it is what a pick dispatches, not something anyone types.
        assert!(
            c.all().iter().all(|x| x.name != "look"),
            "`/look` is hidden"
        );
    }

    #[tokio::test]
    async fn subagents_is_one_alias_and_lists_retained_tasks_from_the_host() {
        let commands = builtin_for_test();
        let app = bare();
        let ctx = app.context();
        let roster = Arc::new(crate::plugin::Roster::default());
        roster.note_for_test("lead/scout", "scout", true);
        let _ = ctx.provide::<crate::plugin::TeamRosterSvc>(roster).unwrap();
        let host = Arc::new(Recording::default());
        host.replies
            .lock()
            .unwrap()
            .push_back(Ok(HostReply::TaskSessions {
                sessions: vec![
                    atomcode_host_api::TaskSession {
                        id: "sub-a".into(),
                        label: Some("Audit parser".into()),
                    },
                    atomcode_host_api::TaskSession {
                        id: "sub-old".into(),
                        label: None,
                    },
                ],
            }));
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.connect(tokio::sync::mpsc::unbounded_channel().0, host.clone());
        client.follow("lead");
        let _ = ctx
            .provide::<crate::plugin::AgentClientSvc>(client)
            .unwrap();

        assert_eq!(commands.find("subagents").unwrap().name, "agents");
        assert!(commands
            .all()
            .iter()
            .all(|command| command.name != "subagents"));
        let sheet = sheet_of(commands.dispatch("/subagents", &ctx).await);
        let crate::sheet::Page::List(list) = sheet.page else {
            panic!("an agent picker");
        };
        assert!(list.rows.iter().any(|row| row.value == "/look lead/scout"));
        assert!(list
            .rows
            .iter()
            .any(|row| row.value == "/look sub-old" && row.label.contains("sub-old")));
        let task = list
            .rows
            .iter()
            .find(|row| row.label.contains("Audit parser"))
            .unwrap();
        assert_eq!(
            commands.dispatch(&task.value, &ctx).await,
            Outcome::Do(Action::LookAt("sub-a".into()))
        );
        assert_eq!(
            *host.asked.lock().unwrap(),
            vec![HostCommand::ListTaskSessions {
                session: "lead".into()
            }]
        );
    }

    #[tokio::test]
    async fn screen_commands_become_actions_so_a_key_and_a_command_share_one_path() {
        let c = builtin_for_test();
        let app = bare();
        assert_eq!(
            c.dispatch("/quit", &app.context()).await,
            Outcome::Do(Action::Quit)
        );
        // `/exit` is an alias of `/quit`, not a second command: it resolves to the
        // same action.
        assert_eq!(
            c.dispatch("/exit", &app.context()).await,
            Outcome::Do(Action::Quit)
        );
        assert_eq!(
            c.dispatch("/reasoning", &app.context()).await,
            Outcome::Do(Action::ToggleFold("reasoning"))
        );
        // `/config` is the settings panel, and it reaches the screen the same
        // way every other screen command does: as an action, so the command and
        // any key bound to it later are one implementation.
        assert_eq!(
            c.dispatch("/config", &app.context()).await,
            Outcome::Do(Action::ToggleSettings)
        );
        assert_eq!(
            c.dispatch("/theme", &app.context()).await,
            Outcome::Do(Action::OpenSetting("ui.theme"))
        );
        assert!(c.all().iter().any(|command| command.name == "theme"));
        // And `/provider` is the other panel, on the same terms. It used to be a
        // picker over `HostCommand::Providers` that could only switch between
        // the legacy `[providers.*]` entries — which is why an account in the
        // new schema was invisible to it (`docs/adr/0022` §3, and the panel's
        // own doc).
        assert_eq!(
            c.dispatch("/provider", &app.context()).await,
            Outcome::Do(Action::ToggleProviders)
        );
    }

    #[tokio::test]
    async fn showinject_names_one_injection_the_group_or_all_of_them() {
        let c = builtin_for_test();
        let app = bare();

        // Bare: the group, which is the gesture a person forms an opinion about.
        assert_eq!(
            c.dispatch("/showinject", &app.context()).await,
            Outcome::Do(Action::ToggleFolds(
                crate::content::ENVIRONMENTAL_INJECTIONS.to_vec()
            ))
        );
        // One, by the name that appears in the menu and by the kind that appears
        // in a fold state. Both spellings, because people name what they see.
        assert_eq!(
            c.dispatch("/showinject reminder", &app.context()).await,
            Outcome::Do(Action::ToggleFold("injected:reminder"))
        );
        assert_eq!(
            c.dispatch("/showinject nudge", &app.context()).await,
            Outcome::Do(Action::ToggleFold("injected:nudge"))
        );
        assert_eq!(
            c.dispatch("/showinject injected:reminder", &app.context())
                .await,
            Outcome::Do(Action::ToggleFold("injected:reminder"))
        );
        // The injection a person may want most, since it is the one that is off
        // the screen and also the one carrying someone else's words.
        assert_eq!(
            c.dispatch("/showinject peer", &app.context()).await,
            Outcome::Do(Action::ToggleFold("injected:peer"))
        );
        assert_eq!(
            c.dispatch("/showinject all", &app.context()).await,
            Outcome::Do(Action::ToggleFolds(
                crate::content::INJECTIONS.iter().map(|(_, k)| *k).collect()
            ))
        );

        // Case is not the person's problem: the word is lower-cased before it is
        // looked up, so what arrives from a menu or a paste lands the same way.
        assert_eq!(
            c.dispatch("/showinject REMINDER", &app.context()).await,
            Outcome::Do(Action::ToggleFold("injected:reminder"))
        );

        // And a refusal names what would have worked. A silent no-op here looks
        // exactly like the injection not being there.
        match c.dispatch("/showinject nonsense", &app.context()).await {
            Outcome::Refused(why) => {
                assert!(why.contains("reminder"), "{why}");
                assert!(why.contains("all"), "{why}");
            }
            other => panic!("a name nobody has should be refused, not {other:?}"),
        }
    }
}

/// `/plugin`: the panel, and the same jobs from the command line.
///
/// A set of its own rather than a line in [`ScreenCommands`], because this one
/// command is two things: with nothing after it, it pulls the panel up — the
/// same gesture `/config` and `/provider` are — and with something after it, it
/// does the job the panel would have done, without the panel. The classic front
/// end offered both and people type both.
///
/// Everything here goes over [`crate::plugins::Plugins`]. What a marketplace is,
/// where a plugin lands on disk, what `git` has to be run — none of it is here
/// (`docs/adr/0022` §3). What *is* here is reading what a person typed: a bare
/// plugin name resolved against what the marketplaces carry, `--scope` read into
/// a [`Scope`], the four `marketplace` verbs. That is screen work — the same
/// kind `/model <id>` does — and it needs no more than the rows the port already
/// hands over.
/// `/toolbox` — the panel, and the same two switches from the command line.
///
/// Not `/tools`: that one is already how tool *output* is shown.
///
/// The panel is for looking: forty MCP tools is a list, not a name you
/// remember. The typed form is for when you already know the name, and for a
/// pattern (`/tools off mcp__github__*`) that would be a lot of ⏎ in a list.
pub struct ToolCommands;

fn tools_catalogue() -> Vec<Command> {
    vec![
        Command::said_taking("toolbox", t(Msg::CmdTakesToolbox), t(Msg::CmdAboutToolbox))
            .with_category(Category::Extension),
    ]
}

#[async_trait]
impl CommandSet for ToolCommands {
    fn id(&self) -> &'static str {
        "cmd-tools"
    }
    fn commands(&self) -> Vec<Command> {
        tools_catalogue()
    }
    async fn run(&self, _name: &str, args: &str, ctx: &Context) -> Outcome {
        let args = args.trim();
        if args.is_empty() {
            return Outcome::Do(Action::ToggleTools);
        }
        let Some(port) = ctx.service::<crate::plugin::ToolCatalogSvc>() else {
            return Outcome::Refused(t(Msg::NoToolCatalog).into_owned());
        };
        let (verb, pattern) = match args.split_once(char::is_whitespace) {
            Some((verb, rest)) => (verb, rest.trim()),
            None => (args, ""),
        };
        let on = match verb {
            "on" => true,
            "off" => false,
            other => {
                return Outcome::Refused(t(Msg::ToolboxUnknownVerb { what: other }).into_owned());
            }
        };
        if pattern.is_empty() {
            return Outcome::Refused(t(Msg::ToolboxNeedsPattern { verb }).into_owned());
        }
        // What changed is read off the catalog the port answers with, not
        // guessed from what was asked: a name the config excluded does not move,
        // and saying it did would be the one lie this command could tell.
        let before = port.list().await.unwrap_or_default();
        match port.switch(pattern, on).await {
            Ok(after) => {
                let moved: Vec<String> = after
                    .tools()
                    .iter()
                    .filter(|t| {
                        before
                            .tools()
                            .iter()
                            .any(|b| b.name == t.name && b.state != t.state)
                    })
                    .map(|t| t.name.clone())
                    .collect();
                if moved.is_empty() {
                    return Outcome::Said(t(Msg::ToolboxNothingMoved { pattern }).into_owned());
                }
                let names = moved.join(&t(Msg::ToolboxNameJoiner));
                Outcome::Said(
                    match on {
                        true => t(Msg::ToolboxPutBack { names: &names }),
                        false => t(Msg::ToolboxTurnedOff { names: &names }),
                    }
                    .into_owned(),
                )
            }
            Err(why) => Outcome::Refused(why),
        }
    }
}

pub struct PluginCommands;

fn plugin_catalogue() -> Vec<Command> {
    vec![
        Command::said_taking("plugin", t(Msg::CmdTakesPlugin), t(Msg::CmdAboutPlugin))
            .with_category(Category::Extension),
    ]
}

/// What `--scope` was set to, and everything that was not that.
///
/// Returns the words with the flag taken out, so the caller reads a plugin name
/// out of what is left rather than having to skip over a flag that may be
/// written three ways.
fn scope_from(args: &str) -> (crate::plugins::Scope, Vec<String>) {
    use crate::plugins::Scope;
    let mut scope = Scope::User;
    let mut rest: Vec<String> = Vec::new();
    let mut expecting = false;
    for word in args.split_whitespace() {
        if expecting {
            expecting = false;
            scope = match word.to_lowercase().as_str() {
                "project" => Scope::Project,
                "local" => Scope::Local,
                _ => Scope::User,
            };
            continue;
        }
        // Three spellings, because all three get typed: `--scope project`,
        // `--scope=project`, and the bare word after `--scope`.
        if let Some(value) = word.strip_prefix("--scope=") {
            scope = match value.to_lowercase().as_str() {
                "project" => Scope::Project,
                "local" => Scope::Local,
                _ => Scope::User,
            };
            continue;
        }
        if word == "--scope" {
            expecting = true;
            continue;
        }
        rest.push(word.to_string());
    }
    (scope, rest)
}

/// A `<名字>` or a `<名字>@<市场>`, matched against what is on offer.
///
/// `Err` is the sentence to show: nothing by that name, or several and here are
/// the commands that say which. Ambiguity is never resolved by picking one —
/// two marketplaces carrying a plugin with one name is exactly the case where
/// guessing installs the wrong thing.
fn pick<'a>(
    rows: &'a [crate::plugins::PluginRow],
    typed: &str,
    verb: &str,
) -> Result<&'a crate::plugins::PluginRow, String> {
    let (name, market) = if let Some(package) = typed.strip_prefix("dsh:") {
        (package, Some(crate::plugins::DSH_SOURCE))
    } else {
        match typed.rsplit_once('@') {
            Some((name, market)) if !name.is_empty() && !market.is_empty() => (name, Some(market)),
            _ => (typed, None),
        }
    };
    let hits: Vec<&crate::plugins::PluginRow> = rows
        .iter()
        .filter(|row| row.name == name && market.is_none_or(|m| row.marketplace == m))
        .collect();
    match hits.len() {
        0 => Err(t(Msg::PluginNoSuch { typed }).into_owned()),
        1 => Ok(hits[0]),
        _ => {
            let lines: Vec<String> = hits
                .iter()
                .map(|row| format!("  /plugin {verb} {}", row.id()))
                .collect();
            Err(t(Msg::PluginAmbiguous {
                name,
                lines: &lines.join("\n"),
            })
            .into_owned())
        }
    }
}

#[async_trait]
impl CommandSet for PluginCommands {
    fn id(&self) -> &'static str {
        "cmd-plugin"
    }
    fn commands(&self) -> Vec<Command> {
        plugin_catalogue()
    }
    async fn run(&self, _name: &str, args: &str, ctx: &Context) -> Outcome {
        let args = args.trim();
        // Nothing after it is the panel. Everything below needs the port; this
        // does not, because a screen with no port still has to say so with the
        // sentence the action carries rather than one invented here.
        if args.is_empty() {
            return Outcome::Do(Action::TogglePlugins);
        }
        let Some(port) = ctx.service::<crate::plugin::PluginsSvc>() else {
            return Outcome::Refused(t(Msg::NoPluginPort).into_owned());
        };
        // Said as the job goes out, not after: a clone takes seconds, and a
        // command that printed nothing until it was over looks like a command
        // that did nothing.
        let ui = ctx.service::<atomcode_harness::seams::UiSvc>();
        let announce = |line: String| {
            if let Some(ui) = ui.as_ref() {
                ui.say(&line);
            }
        };
        let (verb, rest) = match args.split_once(char::is_whitespace) {
            Some((verb, rest)) => (verb, rest.trim()),
            None => (args, ""),
        };
        let view = port.rows();
        match verb {
            "list" => {
                let installed: Vec<String> = view
                    .plugins()
                    .iter()
                    .filter_map(|row| {
                        row.installed
                            .map(|scope| format!("  {} ({})", row.id(), scope.label()))
                    })
                    .collect();
                if installed.is_empty() {
                    return Outcome::Said(t(Msg::PluginNothingInstalled).into_owned());
                }
                Outcome::Said(
                    t(Msg::PluginInstalledList {
                        lines: &installed.join("\n"),
                    })
                    .into_owned(),
                )
            }
            "install" => {
                let (scope, rest) = scope_from(rest);
                let Some(typed) = rest.first() else {
                    return Outcome::Refused(t(Msg::PluginInstallWhich).into_owned());
                };
                if let Some(package) = typed.strip_prefix("dsh:") {
                    let mut registry = None;
                    let mut builds = Vec::new();
                    for option in rest[1..].chunks(2) {
                        match option {
                            [flag, value] if flag == "--registry" && registry.is_none() => {
                                registry = Some(value.clone())
                            }
                            [flag, value] if flag == "--approve-build" => {
                                builds.push(value.clone())
                            }
                            _ => {
                                return Outcome::Refused(
                                    "Expected --registry <url> or --approve-build <key>".to_owned(),
                                )
                            }
                        }
                    }
                    return match port.dsh_install(package, scope, registry, builds).await {
                        Ok(said) => reload_then(ctx, said).await,
                        Err(why) => Outcome::Refused(why),
                    };
                }
                let row = match pick(view.plugins(), typed, "install") {
                    Ok(row) => row,
                    Err(why) => return Outcome::Refused(why),
                };
                if row.installed.is_some() {
                    return Outcome::Refused(
                        t(Msg::PluginAlreadyInstalled { id: &row.id() }).into_owned(),
                    );
                }
                let (plugin, market) = (row.name.clone(), row.marketplace.clone());
                announce(
                    t(Msg::PluginInstalling {
                        plugin: &plugin,
                        market: &market,
                    })
                    .into_owned(),
                );
                match port.install(&plugin, &market, scope).await {
                    Ok(said) => reload_then(ctx, said).await,
                    Err(why) => Outcome::Refused(why),
                }
            }
            "uninstall" => {
                let Some(typed) = rest.split_whitespace().next() else {
                    return Outcome::Refused(t(Msg::PluginUninstallWhich).into_owned());
                };
                let installed: Vec<crate::plugins::PluginRow> = view
                    .plugins()
                    .iter()
                    .filter(|row| row.installed.is_some())
                    .cloned()
                    .collect();
                let row = match pick(&installed, typed, "uninstall") {
                    Ok(row) => row.clone(),
                    Err(_) => {
                        return Outcome::Refused(t(Msg::PluginNotInstalled { typed }).into_owned())
                    }
                };
                let scope = row.installed.unwrap_or(crate::plugins::Scope::User);
                announce(t(Msg::PluginUninstalling { id: &row.id() }).into_owned());
                match port.uninstall(&row.name, &row.marketplace, scope).await {
                    Ok(said) => reload_then(ctx, said).await,
                    Err(why) => Outcome::Refused(why),
                }
            }
            "trust" | "untrust" => {
                let Some(typed) = rest.split_whitespace().next() else {
                    return Outcome::Refused(
                        t(if verb == "trust" {
                            Msg::PluginTrustWhich
                        } else {
                            Msg::PluginUntrustWhich
                        })
                        .into_owned(),
                    );
                };
                let installed: Vec<crate::plugins::PluginRow> = view
                    .plugins()
                    .iter()
                    .filter(|row| row.installed.is_some())
                    .cloned()
                    .collect();
                let row = match pick(&installed, typed, verb) {
                    Ok(row) => row.clone(),
                    Err(why) => return Outcome::Refused(why),
                };
                let done = if verb == "trust" {
                    port.trust(&row.name, &row.marketplace, row.digest.as_deref())
                        .await
                } else {
                    port.untrust(&row.name, &row.marketplace).await
                };
                match done {
                    Ok(said) => reload_then(ctx, said).await,
                    Err(why) => Outcome::Refused(why),
                }
            }
            "update" => {
                let Some(typed) = rest.split_whitespace().next() else {
                    return Outcome::Refused(t(Msg::PluginUpdateWhich).into_owned());
                };
                let installed: Vec<crate::plugins::PluginRow> = view
                    .plugins()
                    .iter()
                    .filter(|row| row.installed.is_some())
                    .cloned()
                    .collect();
                let row = match pick(&installed, typed, "update") {
                    Ok(row) => row.clone(),
                    Err(_) => {
                        return Outcome::Refused(t(Msg::PluginNotInstalled { typed }).into_owned())
                    }
                };
                let scope = row.installed.unwrap_or(crate::plugins::Scope::User);
                announce(t(Msg::PluginUpdating { id: &row.id() }).into_owned());
                match port.update(&row.name, &row.marketplace, scope).await {
                    Ok(said) => reload_then(ctx, said).await,
                    Err(why) => Outcome::Refused(why),
                }
            }
            "marketplace" | "market" => {
                let (action, rest) = match rest.split_once(char::is_whitespace) {
                    Some((action, rest)) => (action, rest.trim()),
                    None => (rest, ""),
                };
                match action {
                    "dsh-index" => {
                        return match port.dsh_index(rest).await {
                            Ok(entries) => Outcome::Said(entries),
                            Err(why) => Outcome::Refused(why),
                        }
                    }
                    "list" | "" => {
                        if view.markets().is_empty() {
                            return Outcome::Said(t(Msg::MarketNoneYet).into_owned());
                        }
                        let lines: Vec<String> = view
                            .markets()
                            .iter()
                            .map(|m| {
                                t(Msg::MarketRow {
                                    name: &m.name,
                                    source: &m.source,
                                    plugins: m.plugins,
                                    installed: m.installed,
                                })
                                .into_owned()
                            })
                            .collect();
                        Outcome::Said(
                            t(Msg::MarketList {
                                lines: &lines.join("\n"),
                            })
                            .into_owned(),
                        )
                    }
                    "add" => {
                        if rest.is_empty() {
                            return Outcome::Refused(t(Msg::MarketAddWhich).into_owned());
                        }
                        announce(t(Msg::MarketFetching { what: rest }).into_owned());
                        match port.add_market(rest).await {
                            Ok(crate::plugins::MarketAdd::Added(said)) => {
                                reload_then(ctx, said).await
                            }
                            Ok(crate::plugins::MarketAdd::Found { said, url }) => {
                                // Said above the question, and still there as the
                                // answer to what was typed once it is gone.
                                announce(said);
                                Outcome::Open(add_found_market(&url))
                            }
                            Err(why) => Outcome::Refused(why),
                        }
                    }
                    "remove" | "rm" => {
                        if rest.is_empty() {
                            return Outcome::Refused(t(Msg::MarketRemoveWhich).into_owned());
                        }
                        announce(t(Msg::MarketRemoving { what: rest }).into_owned());
                        match port.remove_market(rest).await {
                            Ok(said) => reload_then(ctx, said).await,
                            Err(why) => Outcome::Refused(why),
                        }
                    }
                    "update" => {
                        if rest.is_empty() {
                            return Outcome::Refused(t(Msg::MarketUpdateWhich).into_owned());
                        }
                        announce(t(Msg::MarketUpdating { what: rest }).into_owned());
                        match port.update_market(rest).await {
                            Ok(said) => reload_then(ctx, said).await,
                            Err(why) => Outcome::Refused(why),
                        }
                    }
                    other => {
                        Outcome::Refused(t(Msg::MarketUnknownAction { what: other }).into_owned())
                    }
                }
            }
            // The same reload `/reload` is, spelled the way the classic front
            // end spelled it: people who learned `/plugin reload` there keep it.
            "reload" => match reload(ctx).await {
                Ok(()) => Outcome::Said(t(Msg::Reloaded).into_owned()),
                Err(why) => Outcome::Refused(why),
            },
            other => Outcome::Refused(t(Msg::PluginUnknownAction { what: other }).into_owned()),
        }
    }
}

/// The question before adding a repository the person did not name in full.
/// Answering it runs the same command with the full address.
fn add_found_market(url: &str) -> Arc<crate::wizard::Wizard> {
    use crate::wizard::{StepDef, StepKind, Wizard};
    let title = t(Msg::MarketFoundTitle).into_owned();
    // The address is what is being agreed to, so it stands alone and in full: a
    // step cuts the lines that do not fit, and this is what a screen of eighty holds.
    let step =
        StepDef::new("found", title.clone(), StepKind::Note).saying(crate::width::wrap(url, 74));
    Wizard::new(
        "market-found",
        title,
        vec![step],
        Box::new(|_| {}),
        format!("/plugin marketplace add {url}"),
    )
}

/// Say what landed, then build the graph again.
///
/// Writing to disk is not making it so: a plugin brings skills, commands and
/// hooks, and none of them reach the running agent until it is reloaded. A
/// reload that fails is said *with* the success, not instead of it — the files
/// really are on disk, and a person told only about the failure would install
/// the same thing twice.
async fn reload_then(ctx: &Context, said: String) -> Outcome {
    match reload(ctx).await {
        Ok(()) => Outcome::Said(said),
        Err(why) => Outcome::Said(
            t(Msg::ReloadFailedAfter {
                said: &said,
                why: &why,
            })
            .into_owned(),
        ),
    }
}

async fn reload(ctx: &Context) -> Result<(), String> {
    let Some(client) = ctx.service::<crate::plugin::AgentClientSvc>() else {
        return Err(t(Msg::NoAgent).into_owned());
    };
    let Some(control) = client.control() else {
        return Err(t(Msg::NoHost).into_owned());
    };
    control
        .call(HostCommand::Reload {
            session: client.root(),
        })
        .await
        .map(|_| ())
        .map_err(refusal)
}

#[cfg(test)]
mod plugin_tests {
    use super::*;
    use crate::plugins::{PluginRow, Scope};

    fn row(name: &str, market: &str) -> PluginRow {
        PluginRow {
            name: name.into(),
            marketplace: market.into(),
            description: String::new(),
            installed: None,
            hook_trust: None,
            digest: None,
        }
    }

    /// `--scope` is read out of the words, whichever of the three ways it was
    /// written, and what is left is the name.
    ///
    /// The spaced form is the one that broke in the classic front end: the
    /// parser stripped `--scope=` only, so `--scope project` installed into the
    /// user scope and said nothing.
    #[test]
    fn the_scope_is_read_out_of_the_words_and_never_left_in_the_name() {
        for written in [
            "tidy --scope project",
            "tidy --scope=project",
            "--scope project tidy",
        ] {
            let (scope, rest) = scope_from(written);
            assert_eq!(scope, Scope::Project, "`{written}`");
            assert_eq!(rest, ["tidy"], "`{written}` leaves only the name");
        }
        let (scope, rest) = scope_from("tidy");
        assert_eq!(scope, Scope::User, "nothing said is this machine");
        assert_eq!(rest, ["tidy"]);
        let (scope, _) = scope_from("tidy --scope local");
        assert_eq!(scope, Scope::Local);
    }

    /// A name two marketplaces carry is never guessed at.
    ///
    /// Guessing here installs the wrong thing under the right name, which is
    /// the one outcome nobody can debug afterwards.
    #[test]
    fn an_ambiguous_name_is_refused_with_the_commands_that_settle_it() {
        let rows = vec![
            row("lens", "official"),
            row("lens", "mine"),
            row("tidy", "official"),
        ];
        let Err(why) = pick(&rows, "lens", "install") else {
            panic!("two marketplaces carrying one name is not a pick");
        };
        assert!(why.contains("/plugin install lens@official"), "{why}");
        assert!(why.contains("/plugin install lens@mine"), "{why}");

        // Said in full, it resolves.
        let picked = pick(&rows, "lens@mine", "install").expect("a qualified name is unambiguous");
        assert_eq!(picked.marketplace, "mine");

        // And a name nobody carries is a refusal, not a silent no-op.
        assert!(pick(&rows, "nope", "install").is_err());

        // One carrier needs no qualifying.
        assert_eq!(
            pick(&rows, "tidy", "install")
                .expect("one carrier")
                .marketplace,
            "official"
        );
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;
    use atomcode_plexus::{App, ConfigTree, PluginRegistry};

    /// A host that keeps what it was asked, and answers `Done`.
    #[derive(Default)]
    struct Recording {
        asked: std::sync::Mutex<Vec<HostCommand>>,
        /// Where its session works, unless in `/current-project`.
        dir: std::sync::Mutex<Option<String>>,
        /// A turn is running, so it cannot reload.
        busy: std::sync::atomic::AtomicBool,
    }

    #[async_trait]
    impl atomcode_host_api::HostControl for Recording {
        async fn call(&self, command: HostCommand) -> Result<HostReply, HostError> {
            let context = matches!(command, HostCommand::Context { .. });
            let reload = matches!(command, HostCommand::Reload { .. });
            self.asked.lock().unwrap().push(command);
            if reload && self.busy.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(HostError::Busy {
                    reason: "a turn".into(),
                });
            }
            if context {
                Ok(HostReply::Context {
                    window: 0,
                    used: 0,
                    model: String::new(),
                    working_dir: self
                        .dir
                        .lock()
                        .unwrap()
                        .clone()
                        .unwrap_or_else(|| "/current-project".into()),
                    system_prompt: None,
                    persona: None,
                })
            } else {
                Ok(HostReply::Done)
            }
        }
        fn subscribe(&self) -> tokio::sync::mpsc::UnboundedReceiver<atomcode_host_api::HostEvent> {
            tokio::sync::mpsc::unbounded_channel().1
        }
    }

    /// A setup port whose answer to "installed?" is `installed`, and which counts
    /// how many times it was asked to install.
    #[derive(Default)]
    struct FakeSetup {
        installed: bool,
        capabilities: bool,
        applied: std::sync::Mutex<Vec<(String, String)>>,
        installs: std::sync::Mutex<usize>,
    }

    #[async_trait]
    impl crate::setup::Setup for FakeSetup {
        fn installed(&self) -> bool {
            self.installed
        }
        fn capability_setup(&self) -> bool {
            self.capabilities
        }
        async fn check(
            &self,
            root: &std::path::Path,
            _force: bool,
        ) -> Result<Option<crate::setup::CapabilityReport>, String> {
            assert_eq!(root, std::path::Path::new("/current-project"));
            Ok(Some(crate::setup::CapabilityReport {
                summary: "capabilities".into(),
                entries: vec![crate::setup::CapabilityEntry {
                    id: "context7".into(),
                    name: "Context7".into(),
                    status: "optional".into(),
                    detail: "Docs".into(),
                    installable: true,
                }],
            }))
        }
        async fn plan(
            &self,
            root: &std::path::Path,
            id: &str,
        ) -> Result<crate::setup::CapabilityPlan, String> {
            assert_eq!(root, std::path::Path::new("/current-project"));
            Ok(crate::setup::CapabilityPlan {
                id: id.into(),
                detail: "Add a disabled server".into(),
                token: "reviewed".into(),
            })
        }
        async fn apply(
            &self,
            root: &std::path::Path,
            id: &str,
            token: &str,
        ) -> Result<String, String> {
            assert_eq!(root, std::path::Path::new("/current-project"));
            self.applied.lock().unwrap().push((id.into(), token.into()));
            Ok("added disabled".into())
        }
        async fn install(&self) -> Result<String, String> {
            *self.installs.lock().unwrap() += 1;
            Ok("✅ Setup 完成 — 1 装好，0 跳过，0 失败".into())
        }
    }

    struct Rig {
        app: App,
        host: Arc<Recording>,
        /// What the screen sent the agent — `Invoke` is how `/setup` is
        /// forwarded, and this is the only place that can see it.
        sent: std::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<atomcode_kernel::event::AgentCommand>,
        >,
        port: Arc<FakeSetup>,
        all: Arc<Commands>,
    }

    fn rig(installed: bool) -> Rig {
        rig_with(installed, false)
    }

    fn rig_with(installed: bool, capabilities: bool) -> Rig {
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let host = Arc::new(Recording::default());
        let client = Arc::new(crate::plugin::AgentClient::default());
        let (commands, received) = tokio::sync::mpsc::unbounded_channel();
        client.connect(commands, host.clone());
        client.follow("lead");
        let _ = app
            .context()
            .provide::<crate::plugin::AgentClientSvc>(client);
        let port = Arc::new(FakeSetup {
            installed,
            capabilities,
            applied: Default::default(),
            installs: std::sync::Mutex::new(0),
        });
        let _ = app
            .context()
            .provide::<crate::plugin::SetupSvc>(port.clone());
        let all = Arc::new(Commands::new());
        all.add(Arc::new(SetupCommands)).unwrap();
        Rig {
            app,
            host,
            sent: std::sync::Mutex::new(received),
            port,
            all,
        }
    }

    impl Rig {
        /// Everything the screen has sent the agent so far.
        fn sent(&self) -> Vec<atomcode_kernel::event::AgentCommand> {
            let mut rx = self.sent.lock().unwrap();
            let mut out = Vec::new();
            while let Ok(command) = rx.try_recv() {
                out.push(command);
            }
            out
        }

        /// The name `/setup` handed over, if it handed one over.
        fn invoked(&self) -> Option<String> {
            self.sent().into_iter().find_map(|c| match c {
                atomcode_kernel::event::AgentCommand::Invoke { name, .. } => Some(name),
                _ => None,
            })
        }
    }

    #[tokio::test]
    async fn capability_setup_checks_then_requires_review_before_applying_in_current_directory() {
        let rig = rig_with(true, true);
        rig.sent(); // Discard the initial Describe sent when the client follows lead.
        let report = rig.all.dispatch("/setup", &rig.app.context()).await;
        assert!(matches!(report, Outcome::Do(Action::OpenSheet(_))));
        assert!(
            rig.sent().is_empty(),
            "inspection must not start a model turn"
        );
        assert!(rig.port.applied.lock().unwrap().is_empty());
        assert_eq!(*rig.port.installs.lock().unwrap(), 0);
        let review = rig
            .all
            .dispatch("/setup install context7", &rig.app.context())
            .await;
        let Outcome::Do(Action::OpenSheet(sheet)) = review else {
            panic!("must review first")
        };
        let crate::sheet::Page::Read(read) = sheet.page else {
            panic!("reviewed plan")
        };
        assert!(rig.port.applied.lock().unwrap().is_empty());
        let (_, command) = read.action.unwrap();
        let result = rig.all.dispatch(&command, &rig.app.context()).await;
        assert!(matches!(result, Outcome::Said(_)));
        assert_eq!(
            *rig.port.applied.lock().unwrap(),
            vec![("context7".into(), "reviewed".into())]
        );
        assert!(rig.sent().is_empty());
    }

    #[tokio::test]
    async fn automation_recommendations_still_use_the_existing_skill_path() {
        let rig = rig_with(true, true);
        rig.all
            .dispatch("/setup automations hooks", &rig.app.context())
            .await;
        assert!(rig.sent().iter().any(|c| matches!(c, atomcode_kernel::event::AgentCommand::Invoke { name, args, .. } if name == "setup" && args == "hooks")));
    }

    /// On a machine that already has the seeds, `/setup` is one thing: hand the
    /// name to the agent. No unpacking, no file lock, no rebuild.
    #[tokio::test]
    async fn a_machine_that_has_the_seeds_only_forwards() {
        let rig = rig(true);
        let outcome = rig.all.dispatch("/setup", &rig.app.context()).await;
        assert!(
            matches!(outcome, Outcome::Said(_)),
            "forwarding is not a refusal: {outcome:?}"
        );
        assert_eq!(
            rig.invoked().as_deref(),
            Some("setup"),
            "the name went over"
        );
        assert_eq!(*rig.port.installs.lock().unwrap(), 0, "nothing to install");
        assert!(
            rig.host.asked.lock().unwrap().is_empty(),
            "no reload for work that did not happen: {:?}",
            rig.host.asked.lock().unwrap()
        );
    }

    /// On a machine that has never run it, the three steps happen in the order
    /// that makes them work: install, reload, forward. The reload is not
    /// decoration — handing over a name the agent does not have yet is the
    /// failure this whole command exists to avoid.
    #[tokio::test]
    async fn a_machine_without_the_seeds_installs_reloads_then_forwards() {
        let rig = rig(false);
        let outcome = rig.all.dispatch("/setup hooks", &rig.app.context()).await;
        assert!(matches!(outcome, Outcome::Said(_)), "{outcome:?}");
        assert_eq!(*rig.port.installs.lock().unwrap(), 1, "installed once");
        assert_eq!(
            *rig.host.asked.lock().unwrap(),
            vec![HostCommand::Reload {
                session: "lead".into()
            }],
            "the graph is rebuilt before the name is handed over"
        );
        // And the args the person typed travel with it: the seed skill takes a
        // focus area, and dropping it would silently answer a narrower question.
        let sent = rig.sent();
        assert!(
            sent.iter().any(|c| matches!(
                c,
                atomcode_kernel::event::AgentCommand::Invoke { name, args, .. }
                    if name == "setup" && args == "hooks"
            )),
            "the words after `/setup` are the skill's argument: {sent:?}"
        );
    }

    /// Taking trust back reaches the open session: what it loaded is let go of at
    /// once, or the person is told that it is still there.
    #[tokio::test]
    async fn revoking_trust_reloads_the_session_when_something_was_authorized() {
        use atomcode_capabilities::mcp::trust;
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap().join("project");
        std::fs::create_dir_all(project.join(".git")).unwrap();
        let dirs = atomcode_capabilities::ProductDirs::new(tmp.path().join("user"), ".test");
        let rig = rig(true);
        *rig.host.dir.lock().unwrap() = Some(project.display().to_string());
        let ctx = rig.app.context();
        let _ = ctx.provide::<crate::plugin::ProductDirsSvc>(Arc::new(dirs.clone()));
        let revoke = || async {
            rig.host.asked.lock().unwrap().clear();
            let Outcome::Said(said) = rig.all.dispatch("/trust revoke", &ctx).await else {
                panic!("not carried out")
            };
            let asked = rig.host.asked.lock().unwrap();
            let reload = |c: &HostCommand| matches!(c, HostCommand::Reload { .. });
            (said, asked.iter().any(reload))
        };
        let still = t(Msg::TrustStillLoaded);
        let taken = t(Msg::TrustTakenBack);

        let (said, reloaded) = revoke().await;
        assert!(
            !reloaded && !said.contains(taken.as_ref()),
            "nothing was: {said}"
        );

        trust::trust_project(&project, dirs.user()).unwrap();
        let (said, reloaded) = revoke().await;
        assert!(reloaded && said.contains(taken.as_ref()), "{said}");
        assert!(!said.contains(still.as_ref()), "{said}");

        // Mid-turn the grant goes all the same; only the session waits.
        rig.host
            .busy
            .store(true, std::sync::atomic::Ordering::SeqCst);
        trust::trust_project(&project, dirs.user()).unwrap();
        let (said, _) = revoke().await;
        assert!(!trust::is_project_trusted(&project, dirs.user()));
        assert!(said.contains(still.as_ref()), "{said}");
    }

    #[test]
    fn directory_command_changes_only_the_active_project() {
        use atomcode_capabilities::project_trust::directory::{self, Decision};
        let tmp = tempfile::tempdir().unwrap();
        let dirs = atomcode_capabilities::ProductDirs::new(tmp.path().join("user"), ".test");
        let first = tmp.path().join("first");
        let second = tmp.path().join("second");
        for dir in [&first, &second] {
            std::fs::create_dir_all(dir.join(".git")).unwrap();
        }
        let run = |dir: &std::path::Path, action| directory_command(&dirs, dir, action).unwrap();
        run(&first, "");
        run(&first, "allow extra");
        assert!(directory::list(&dirs).unwrap().is_empty());
        let said = run(&first, "allow").0;
        assert!(said.contains(t(Msg::TrustCovers).as_ref()), "{said}");
        assert_eq!(
            directory::lookup(&dirs, &first).unwrap().unwrap().decision,
            Some(Decision::Trusted)
        );
        // Only what is in force is said: nothing about the other choice.
        let says = |dir: &std::path::Path, msg| run(dir, "").0.contains(t(msg).as_ref());
        assert!(says(&first, Msg::TrustStandard) && !says(&first, Msg::TrustLimited));
        assert!(says(&second, Msg::TrustLimited) && !says(&second, Msg::TrustStandard));
        assert_eq!(
            directory::lookup(&dirs, &second).unwrap().unwrap().decision,
            None
        );
        assert!(run(&second, "list").0.contains("first"));
        atomcode_capabilities::mcp::trust::trust_project(&first, dirs.user()).unwrap();
        let (said, reload) = run(&first, "revoke");
        assert!(reload && said.contains(t(Msg::TrustTakenBack).as_ref()));
        assert!(!atomcode_capabilities::mcp::trust::is_project_trusted(
            &first,
            dirs.user()
        ));
        let (said, reload) = run(&first, "revoke");
        assert!(!reload && !said.contains(t(Msg::TrustTakenBack).as_ref()));
        assert_eq!(
            directory::lookup(&dirs, &first).unwrap().unwrap().decision,
            Some(Decision::Restricted)
        );
    }

    /// The name is claimed whether or not the agent offers it, so a machine with
    /// the seeds and one without end in the same place.
    #[test]
    fn setup_takes_the_name_from_the_agent_catalog() {
        assert_eq!(SetupCommands.overrides(), vec!["setup", "trust"]);
        assert!(SetupCommands.commands().iter().any(|c| c.name == "setup"));
    }

    /// A screen with no port says so, rather than claiming to have installed
    /// something.
    #[tokio::test]
    async fn no_port_is_a_refusal_not_a_silent_success() {
        let app = App::new(PluginRegistry::new(), ConfigTree::default());
        let client = Arc::new(crate::plugin::AgentClient::default());
        client.follow("lead");
        let _ = app
            .context()
            .provide::<crate::plugin::AgentClientSvc>(client);
        let all = Arc::new(Commands::new());
        all.add(Arc::new(SetupCommands)).unwrap();
        match all.dispatch("/setup", &app.context()).await {
            Outcome::Refused(why) => assert!(!why.is_empty(), "refused with nothing"),
            other => panic!("{other:?}"),
        }
    }
}

#[cfg(test)]
mod found_market_tests {
    /// What is agreed to is the address, so none of it may be cut off.
    #[test]
    fn the_question_shows_the_whole_address() {
        use crate::overlay::Overlay;
        let url =
            "https://atomgit.com/an-organisation-with-a-long-name/and-a-repository-with-one.git";
        let asked = super::add_found_market(url);
        let moment = crate::Moment::default();
        let room = crate::frame::Rect::sized(77, 20);
        let drawn: String = asked
            .render(&crate::Viewport::new(room, &moment))
            .iter()
            .map(|line| line.plain().trim().to_string())
            .collect();
        assert!(drawn.contains(url), "{drawn}");
    }
}
