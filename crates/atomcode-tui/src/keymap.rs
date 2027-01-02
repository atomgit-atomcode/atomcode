//! Keys produce **actions**, never side effects.
//!
//! Bindings are *data*, not a `resolve()` function, and that is load-bearing:
//! two rows claiming one key can be found the moment they mount rather than the
//! moment someone presses it.

use atomcode_i18n::product::{t, Msg};
use std::collections::HashMap;
use std::sync::RwLock;

use crate::surface::{Key, KeyPress, Mods};

/// Parse a portable terminal chord. Printable letters require Ctrl/Alt/Cmd;
/// capturing an ordinary letter must not accidentally replace text entry.
pub fn parse_chord(text: &str) -> Result<KeyPress, String> {
    let parts: Vec<_> = text.trim().split('+').map(str::trim).collect();
    let Some((last, modifiers)) = parts.split_last() else {
        return Err(t(Msg::TuiEmptyShortcut).into());
    };
    let mut mods = Mods::NONE;
    for modifier in modifiers {
        let flag = match modifier.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => &mut mods.ctrl,
            "alt" | "option" => &mut mods.alt,
            "shift" => &mut mods.shift,
            "cmd" | "super" | "meta" => &mut mods.cmd,
            _ => {
                return Err(t(Msg::TuiUnknownModifier {
                    modifier: &format!("{:?}", modifier),
                })
                .into_owned())
            }
        };
        if *flag {
            return Err(t(Msg::TuiDuplicateModifier {
                modifier: &format!("{:?}", modifier),
            })
            .into_owned());
        }
        *flag = true;
    }
    let name = last.to_ascii_lowercase();
    let function = name
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=24).contains(n));
    let key = match name.as_str() {
        "enter" | "return" => Key::Enter,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Esc,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "left" => Key::Left,
        "right" => Key::Right,
        "up" => Key::Up,
        "down" => Key::Down,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "space" => Key::Char(' '),
        _ if function.is_some() => Key::F(function.unwrap_or_default()),
        _ if name.len() == 1 && name.is_ascii() && name.as_bytes()[0].is_ascii_graphic() => {
            let c = name.chars().next().unwrap();
            Key::Char(if mods.shift {
                c.to_ascii_uppercase()
            } else {
                c
            })
        }
        _ => {
            return Err(t(Msg::TuiUnsupportedShortcut {
                text: &format!("{:?}", text),
            })
            .into_owned())
        }
    };
    if matches!(key, Key::Char(_)) && !(mods.ctrl || mods.alt || mods.cmd) {
        return Err(t(Msg::TuiTextShortcutNeedsCtrlAltCmd).into());
    }
    Ok(KeyPress::new(key, mods))
}

pub fn chord_name(press: KeyPress) -> String {
    let mut parts = Vec::new();
    if press.mods.ctrl {
        parts.push("ctrl".into());
    }
    if press.mods.alt {
        parts.push("alt".into());
    }
    if press.mods.shift || press.key == Key::BackTab {
        parts.push("shift".into());
    }
    if press.mods.cmd {
        parts.push("cmd".into());
    }
    parts.push(match press.key {
        Key::Char(' ') => "space".into(),
        Key::Char(c) => c.to_ascii_lowercase().to_string(),
        Key::Enter => "enter".into(),
        Key::Tab | Key::BackTab => "tab".into(),
        Key::Esc => "esc".into(),
        Key::Backspace => "backspace".into(),
        Key::Delete => "delete".into(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Home => "home".into(),
        Key::End => "end".into(),
        Key::PageUp => "pageup".into(),
        Key::PageDown => "pagedown".into(),
        Key::F(n) => format!("f{n}"),
    });
    parts.join("+")
}

/// Question editing is scoped to an option row. Preserve the panel's navigation,
/// submission and cancellation keys, including the chords handled before it.
pub fn parse_question_edit_key(text: &str) -> Result<KeyPress, String> {
    let key = parse_chord(text)?;
    if !matches!(key.key, Key::Char(_) | Key::F(_))
        || matches!(
            key,
            KeyPress {
                key: Key::Char('c' | 'j' | 'k' | 'z'),
                mods: Mods::CTRL
            }
        )
    {
        return Err(t(Msg::TuiReservedQuestions {
            key: &chord_name(key).to_string(),
        })
        .into_owned());
    }
    Ok(key)
}

pub fn parse_newline_bindings(text: &str) -> Result<Option<Vec<KeyPress>>, String> {
    if text.trim() == "default" {
        return Ok(None);
    }
    if text.trim().is_empty() {
        return Ok(Some(Vec::new()));
    }
    let mut keys = Vec::new();
    for name in text.split(',') {
        let key = parse_chord(name)?;
        if keys.contains(&key) {
            return Err(t(Msg::TuiDuplicateShortcut {
                key: &chord_name(key).to_string(),
            })
            .into_owned());
        }
        keys.push(key);
    }
    Ok(Some(keys))
}

pub fn validate_newline_bindings(text: &str) -> Result<(), String> {
    let keys = Keys::new();
    keys.add(&Default_)?;
    keys.set_newline_bindings(parse_newline_bindings(text)?)
}

pub fn default_newline_names() -> Vec<String> {
    Default_
        .bindings()
        .into_iter()
        .filter_map(|(key, action)| matches!(action, Action::Newline).then(|| chord_name(key)))
        .collect()
}

/// What a key or a command asks for. The one vocabulary a key and a slash
/// command share, so there is one implementation of each effect rather than
/// two.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send what is typed.
    Submit,
    Insert(char),
    Backspace,
    /// Take out the character the caret is on.
    ///
    /// The composer had no forward delete at all until this: `Delete` was
    /// unbound, so the key did nothing and the only way to remove the character
    /// ahead of the caret was to step over it and press backspace.
    DeleteForward,
    DeleteWord,
    /// Delete to the end of the current logical line, or its newline at the end.
    DeleteToEnd,
    /// Delete to the beginning of the current logical line.
    DeleteToStart,
    /// Delete forward in a draft; confirm exit only when idle and empty.
    EndOfInput,
    Clear,
    CaretLeft,
    CaretRight,
    /// Over the previous word — the same stretch [`Action::DeleteWord`] takes
    /// out (`crate::text::step_word`).
    CaretWordLeft,
    CaretWordRight,
    CaretHome,
    CaretEnd,
    /// Up a row inside what is being typed — or, at the top of it, back to the
    /// previous thing that was said.
    CaretUp,
    /// The mirror: down a row, or forward through the history and out the far
    /// side to the draft that was set aside.
    CaretDown,
    /// Back through what was said, wherever the caret is. `ctrl-p` bypasses
    /// vertical movement within a multiline draft; bare Up recalls history
    /// only at the top of the composer, including native mouse mode.
    HistoryBack,
    /// Forward through it, and out to the draft. `ctrl-n`.
    HistoryForward,
    /// Clear a nonempty composer; otherwise cooperatively stop or arm exit.
    Cancel,
    Quit,
    Scroll(i32),
    PageScroll(i32),
    ScrollToBottom,
    /// Put the previous (`-1`) or next (`1`) prompt at the top of the view.
    StepPrompt(i32),
    /// A click landed on this cell. What it means is decided by what is drawn
    /// there — a caret in the composer, a fold on a tool call, the way back
    /// down on the badge — because the alternative is three actions that all
    /// have to agree about the layout.
    ClickAt(u16, u16),
    /// Take the pointer, or hand it back to the terminal so click-drag selects
    /// text again.
    ToggleMouse,
    /// Ctrl+Z: give the terminal back to the shell and stop; `fg` returns.
    Suspend,
    /// `/raw`: the whole conversation on the terminal's own screen, for its
    /// own selection, scrolling and search; any key comes back.
    ShowTranscript,
    ReadTranscript,
    /// Forget what is believed to be on screen and paint all of it again.
    Redraw,
    /// A line break inside what is being typed, rather than sending it.
    Newline,
    /// Back out of the innermost thing: the selection, then what is typed, then
    /// the turn. While a turn runs this remains the direct stop gesture;
    /// [`Action::Cancel`] gives clearing a nonempty composer priority.
    Escape,
    /// 停掉这一轮,然后把排在它后面的话立刻发出去。
    ///
    /// 两步,而且顺序是必须的:取消是一次往返,没等到终态就提交的话
    /// 运行时会答 `Busy` —— 那正好是把话丢掉的另一种写法。所以这一键
    /// 先把排队的话收走存好,再发取消;取消落地那一刻才重新提交。
    InterruptAndSend,
    /// Start a selection at this cell.
    SelectFrom(u16, u16),
    /// Drag it out to here.
    SelectTo(u16, u16),
    /// A click that carries the held selection on to here — and copies it —
    /// instead of starting a new one.
    ExtendSelection(u16, u16),
    /// A double-click: select the word under this cell and copy it. The
    /// terminal's own word-select, which taking the mouse for drag disabled.
    SelectWord(u16, u16),
    /// A triple-click: select this whole row (its non-blank span) and copy it.
    SelectLine(u16, u16),
    /// Finish it: copy what it covers, and leave it up so it can be seen.
    CopySelection,
    /// Drop it.
    ClearSelection,
    /// Show more of every block of a kind, or put it away again: a one-line
    /// lid, then the whole thing, then — for a kind that may be hidden — off
    /// the screen.
    ToggleFold(&'static str),
    /// Put a kind in a named state, rather than stepping it on — what
    /// `/team show` and `/todo hide` are, for the same reason
    /// [`Action::SetToolOutput`] exists: a named state has to mean the same
    /// thing wherever it is typed, and a toggle means the opposite of itself
    /// every other time.
    SetFold(&'static str, crate::host::Showing),
    /// Set a tool call's output mode by name, rather than stepping to the next
    /// one. `/tools group` has to mean the same thing wherever it is typed;
    /// [`ToggleFold`](Self::ToggleFold) on `tool_call` means "the next one",
    /// which is not a thing a typed command can say.
    SetToolOutput(crate::host::ToolOutput),
    /// The same over several kinds at once, which is what `/showinject` with no
    /// argument is: one gesture over the environment's injections. The group is
    /// the unit a person has an opinion about — nobody wants to be told they may
    /// show the reminder but not the memory.
    ///
    /// A `Vec` rather than the `&'static [&'static str]` the group constant is,
    /// because `all` is built at dispatch time and leaking it to make the types
    /// match would be a leak per keystroke. The list is five strings long.
    ToggleFolds(Vec<&'static str>),
    /// Paste arrived as one event rather than N keystrokes.
    Paste(String),
    /// Continuation chunk of a paste split at [`crate::surface::BURST_CAP`].
    PasteContinuation(String),
    /// Paste from a forwarded key. The composer prefers a clipboard image
    /// and falls back to text. Password fields accept only text.
    AttachImage,
    /// `/paste`: put what is in the clipboard — or in the named file — into the
    /// composer, **as whatever it is**: a picture attaches, anything else goes
    /// in as text.
    ///
    /// A file is named by the path the command already placed (`~` expanded,
    /// a relative one under the session's working directory) — the handler
    /// holds only the session id, which is not a directory.
    PasteFrom(Option<String>),
    /// `/recap`: a `※ recap:` of the conversation, asked for now rather than
    /// waited for. The screen's to do: it draws the line and knows whether a
    /// turn is running.
    Recap,
    /// Pull the settings panel up over the composer, or put it away if it is
    /// already up.
    ///
    /// An action rather than something the command does itself, for the reason
    /// every other command that changes the screen is: `/config` and whatever
    /// key is bound to it later are one implementation, and the panel is
    /// screen state, which only the screen may write.
    ToggleSettings,
    /// Open the settings panel with a filter for the requested setting id.
    OpenSetting(&'static str),
    /// Open the settings panel on its Usage page, opening the panel if it is
    /// not already up. What `/usage` lands on: the allowance is drawn there,
    /// with the session's context and the plan beside it — one surface, not a
    /// second answer printed into the conversation. Opening, not toggling: a
    /// `/usage` typed while the panel is up moves it to the page.
    OpenUsage,
    /// Open the settings panel on Status without toggling it closed.
    OpenStatus,
    /// Pull the providers panel up over the composer, or put it away.
    ///
    /// Its own action rather than a parameter on [`Action::ToggleSettings`]:
    /// they are two panels with two ports behind them, and a build may mount
    /// either without the other.
    ToggleProviders,
    /// Open the providers panel on its 模型 (models) list, opening the panel if
    /// it is not already up. What `/model` with no argument lands on: the model
    /// list is where a person switches models, and it is the same panel
    /// `/provider` opens (which starts on the 账号 tab) — one surface, not a
    /// second popup that only lists models. `query` is what its search box
    /// starts with: empty, or a typed name several models answer to.
    OpenModels {
        query: String,
    },
    /// Put a sheet up at the foot of the screen: a list to pick a row from, or
    /// text to read (`crate::sheet`). What `/agents`, `/cd`, `/diff` and `/view`
    /// answer with — the panel every other working surface already is, rather
    /// than a modal over the conversation.
    OpenSheet(crate::sheet::Sheet),
    /// Ask in a disposable sheet, outside the lead's turn and history.
    SideQuestion {
        session: String,
        question: String,
    },
    /// Put the providers panel into its effort pick, for this model and these
    /// levels. What a model switch lands on when the model declares levels.
    ///
    /// Carries the levels rather than asking the panel to look them up: what a
    /// model offers is the configuration's answer, and the command that read it
    /// hands it over — the panel draws the rows, the command knows what they
    /// are.
    PickEffort {
        /// The selection id of the model the pick is for.
        model: String,
        /// The levels to offer, `default` last — the same words `/effort` takes.
        levels: Vec<String>,
        /// What the switch had to say before the pick opens — the host's note
        /// that the choice was not saved. Said, not dropped: the pick replaces
        /// the line the switch would otherwise have put on screen.
        note: Option<String>,
    },
    /// Step to the next configured model, or the previous one.
    ///
    /// The one-key form of `/model <id>`, and it runs exactly that — the panel
    /// switches the same way, so there is one road into a model change rather
    /// than a second that has to keep agreeing with it.
    ///
    /// It **says which model it landed on**, because a key that silently
    /// changes which model is answering is a key nobody can afford to press by
    /// accident. Reversible for the same reason: `Shift+F2` steps back.
    CycleModel {
        forward: bool,
    },
    /// Step the reasoning effort to the next declared level, or the previous.
    ///
    /// The one-key form of `/effort <level>`, and it runs exactly that — the
    /// closed set is whatever the selected model declares, `default` last, the
    /// same list `/effort` and the panel offer. A model that declares no levels
    /// has nothing to cycle, and `/effort` says so instead of the key
    /// pretending. Reversible: `Shift+F3` steps back.
    CycleEffort {
        forward: bool,
    },
    /// Open a reverse search over the input history (`Ctrl+R`).
    ///
    /// An action of its own rather than a mode the composer keeps, because what
    /// it opens takes every key for as long as it is up — see
    /// [`crate::search`]. Pressing it *while* a search is up is the search's
    /// own business ("one further back") and never reaches here.
    SearchHistory,
    /// Pull the plugins panel up over the composer, or put it away.
    ///
    /// Its own action for the reason [`Action::ToggleProviders`] is one: it has
    /// a port of its own, and a build may mount it without the others.
    TogglePlugins,
    /// Pull the tools panel up over the composer, or put it away.
    ///
    /// Its own action for the same reason: its port is its own, and a build may
    /// mount it without the others.
    ToggleTools,
    /// Pull the MCP panel up over the composer, or put it away.
    ///
    /// Its own action for the same reason: its port is its own, and a build may
    /// mount it without the others.
    ToggleMcp,
    /// The MCP panel, up on this server's page — `/mcp login <server>`: signing
    /// in is an action on that page, and the browser flow it starts belongs to
    /// the panel's port, not to a command.
    OpenMcpServer(String),
    /// Pull the rewind panel up, or put it away.
    ///
    /// Its own action for the same reason the other five are: its port is its
    /// own, and a build may mount it without the others. Two gestures ask for
    /// it — a double-tap on Esc and `/rewind` with nothing after it — and they
    /// are one implementation because they are one action.
    ToggleRewind,
    /// Bring the resume panel up on the sessions the host just answered.
    ///
    /// Carries its data, unlike the other panels, because that data is a disk
    /// read: `/resume` makes the trip itself (it is already an async command)
    /// and hands the answer in, rather than the screen holding a seam it would
    /// have to pump. One gesture asks for it — `/resume` with nothing after it.
    OpenResume(crate::resume::ResumeView),
    /// Bring the background panel up (`crate::bg`).
    ///
    /// `moved` is the session `/bg` just put in the background — Esc goes back
    /// to it — and `None` when the panel was only asked to show the list.
    OpenBg {
        moved: Option<String>,
        view: crate::bg::BgView,
    },
    /// Put this session — the lead, or a member of its team — on screen.
    ///
    /// An action, and the only one carrying a value, for the reason
    /// [`Action::ToggleSettings`] is: which session a screen is drawn from is
    /// screen state, so a command may ask for it but never do it. The team
    /// strip asks for this on a click and `Enter`; `/agents` asks for it for a
    /// member the strip no longer has a row for (`docs/adr/0023` §5), and both
    /// land in the same place.
    LookAt(String),
    /// `/queue <text>`: hand this to the runtime to run as its own turn after
    /// the current one, instead of steering it in (issue #1909).
    QueueAfterTurn(String),
    /// Step the execution mode on to the next one — the gesture behind
    /// Shift+Tab, and plain Tab where the configuration says so.
    ///
    /// An action rather than a binding because which key it is depends on a
    /// setting read live (`ui.mode_switch_key`), and a keymap is a fixed table:
    /// the predicate that asks the setting lives in the loop, and this is what
    /// it asks for. What it *does* is `/mode`'s business, so the key, the word
    /// and the command are one implementation.
    CycleMode,
}

/// A set of bindings contributed by one row.
pub trait Keymap: Send + Sync {
    fn id(&self) -> &'static str;
    fn bindings(&self) -> Vec<(KeyPress, Action)>;
    /// Presses this map takes over from whoever already has them.
    ///
    /// The one way a key may be bound twice, and it has to be said out loud —
    /// the same rule, for the same reason, as [`crate::command::CommandSet::overrides`].
    /// Without it a downstream build that wants ctrl-r for something else has
    /// to drop the whole shipped map and re-declare forty bindings to change
    /// one.
    fn overrides(&self) -> Vec<KeyPress> {
        Vec::new()
    }
}

/// Every binding mounted, with conflicts refused at mount time.
///
/// Behind a lock and reached through `KeysSvc`, because bindings arrive from
/// rows while the screen is already up: a capability that mounts brings its key
/// with it and takes it away again when it unloads.
#[derive(Default)]
pub struct Keys {
    map: RwLock<HashMap<KeyPress, (&'static str, Action)>>,
    newline: RwLock<Option<Vec<KeyPress>>>,
}

impl Keys {
    pub fn new() -> Self {
        Self::default()
    }

    /// Two rows claiming one key is an error, not last-write-wins: the user
    /// would get whichever row happened to mount second, and nothing would say
    /// so. Unless the second one says it is taking it ([`Keymap::overrides`]).
    pub fn add(&self, km: &dyn Keymap) -> Result<(), String> {
        let taken_over = km.overrides();
        let mut map = self.map.write().expect("keys poisoned");
        let newline = self.newline.read().expect("keys poisoned");
        let mut candidate = map.clone();
        for (press, action) in km.bindings() {
            if newline.as_ref().is_some_and(|keys| keys.contains(&press))
                && !yields_to_newline(press, &action)
            {
                return Err(t(Msg::TuiConflictsCustomNewline {
                    press: &chord_name(press).to_string(),
                })
                .into_owned());
            }
            if let Some((owner, _)) = candidate.get(&press) {
                if !taken_over.contains(&press) {
                    return Err(t(Msg::TuiBothBindDisableOne {
                        owner: &owner.to_string(),
                        id: &km.id().to_string(),
                        press: &format!("{:?}", press),
                    })
                    .into_owned());
                }
            }
            candidate.insert(press, (km.id(), action));
        }
        *map = candidate;
        Ok(())
    }

    fn check_newline(
        map: &HashMap<KeyPress, (&'static str, Action)>,
        keys: &Option<Vec<KeyPress>>,
    ) -> Result<(), String> {
        for key in keys.iter().flatten() {
            // These gestures are dispatched before the composer keymap.
            if matches!(key.key, Key::Tab | Key::BackTab | Key::Esc)
                || (key.mods == Mods::CTRL && matches!(key.key, Key::Char('i' | 'm' | '[')))
            {
                return Err(t(Msg::TuiReservedNavigationCancellation {
                    key: &chord_name(*key).to_string(),
                })
                .into_owned());
            }
            if let Some((_, action)) = map.get(key) {
                if !yields_to_newline(*key, action) {
                    return Err(t(Msg::TuiAlreadyAssignedAnotherAction {
                        key: &chord_name(*key).to_string(),
                    })
                    .into_owned());
                }
            }
        }
        Ok(())
    }

    pub fn validate_newline(&self, keys: &Option<Vec<KeyPress>>) -> Result<(), String> {
        Self::check_newline(&self.map.read().expect("keys poisoned"), keys)
    }

    /// Keep registration, validation, persistence and activation serialized.
    /// A rejected write leaves the effective bindings untouched.
    pub fn configure_newline(
        &self,
        keys: Option<Vec<KeyPress>>,
        persist: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let map = self.map.read().expect("keys poisoned");
        Self::check_newline(&map, &keys)?;
        let mut active = self.newline.write().expect("keys poisoned");
        persist()?;
        *active = keys;
        Ok(())
    }

    pub fn set_newline_bindings(&self, keys: Option<Vec<KeyPress>>) -> Result<(), String> {
        self.configure_newline(keys, || Ok(()))
    }

    pub fn newline_names(&self) -> Vec<String> {
        let map = self.map.read().expect("keys poisoned");
        let override_keys = self.newline.read().expect("keys poisoned");
        let mut names: Vec<_> = match override_keys.as_ref() {
            Some(keys) => keys.iter().copied().map(chord_name).collect(),
            None => map
                .iter()
                .filter_map(|(key, (_, action))| {
                    matches!(action, Action::Newline).then(|| chord_name(*key))
                })
                .collect(),
        };
        names.sort();
        names
    }

    pub fn remove(&self, id: &str) {
        self.map
            .write()
            .expect("keys poisoned")
            .retain(|_, (owner, _)| *owner != id);
    }

    pub fn resolve(&self, press: KeyPress) -> Option<Action> {
        let map = self.map.read().expect("keys poisoned");
        let newline = self.newline.read().expect("keys poisoned");
        if let Some(keys) = newline.as_ref() {
            if keys.contains(&press) {
                return Some(Action::Newline);
            }
            if map
                .get(&press)
                .is_some_and(|(_, action)| *action == Action::Newline)
            {
                return None;
            }
        }
        if let Some((_, action)) = map.get(&press) {
            return Some(action.clone());
        }
        match (press.key, press.mods) {
            (Key::Char(c), Mods::NONE) | (Key::Char(c), Mods::SHIFT) => Some(Action::Insert(c)),
            _ => None,
        }
    }

    pub fn len(&self) -> usize {
        self.map.read().expect("keys poisoned").len()
    }
    pub fn is_empty(&self) -> bool {
        self.map.read().expect("keys poisoned").is_empty()
    }
    /// For the help panel and for the model's view of what the keys do.
    pub fn describe(&self) -> Vec<(String, String)> {
        let map = self.map.read().expect("keys poisoned");
        let newline = self.newline.read().expect("keys poisoned");
        let mut out: Vec<_> = map
            .iter()
            .filter(|(key, (_, action))| {
                newline
                    .as_ref()
                    .is_none_or(|keys| *action != Action::Newline && !keys.contains(key))
            })
            .map(|(key, (_, action))| (format!("{key:?}"), format!("{action:?}")))
            .collect();
        if let Some(keys) = newline.as_ref() {
            out.extend(
                keys.iter()
                    .map(|key| (format!("{key:?}"), "Newline".into())),
            );
        }
        out.sort();
        out
    }
}

#[cfg(target_os = "macos")]
const CMD_V: KeyPress = KeyPress::new(
    Key::Char('v'),
    Mods {
        cmd: true,
        ..Mods::NONE
    },
);

/// Preserve newline shortcuts chosen before these extra default bindings
/// were added. The original shortcuts for those actions stay reserved.
fn yields_to_newline(press: KeyPress, action: &Action) -> bool {
    match action {
        Action::Newline | Action::CaretWordLeft | Action::CaretWordRight => true,
        Action::DeleteWord => press.key == Key::Backspace,
        #[cfg(target_os = "macos")]
        Action::AttachImage => press == CMD_V,
        _ => false,
    }
}

/// The bindings the shipped TUI comes with.
pub struct Default_;

impl Keymap for Default_ {
    fn id(&self) -> &'static str {
        "keys-default"
    }
    fn bindings(&self) -> Vec<(KeyPress, Action)> {
        vec![
            (KeyPress::plain(Key::Enter), Action::Submit),
            (KeyPress::plain(Key::Backspace), Action::Backspace),
            // Some terminal/IME paths retain Shift on the physical erase key.
            // It still removes the character before the caret.
            (
                KeyPress::new(Key::Backspace, Mods::SHIFT),
                Action::Backspace,
            ),
            (KeyPress::plain(Key::Esc), Action::Escape),
            (KeyPress::ctrl('c'), Action::Cancel),
            // 中断并把排队的话立刻发出去。这一下曾经是 `esc` 的承诺
            // (面板上就这么写着),而 `esc` 实际上取消之后把它们丢了 ——
            // 现在它自己一个键，`esc` 仍然是干净的「停下」。
            (KeyPress::ctrl('x'), Action::InterruptAndSend),
            // Three keys for one action, because only one of them can be
            // relied on. Shift-enter is what people reach for and needs the
            // keyboard protocol to arrive at all; alt-enter is what several
            // terminals send instead; ctrl-j is a literal line feed and works
            // everywhere, including through the terminals that pass none of
            // the modifiers on.
            (KeyPress::new(Key::Enter, Mods::SHIFT), Action::Newline),
            (KeyPress::new(Key::Enter, Mods::ALT), Action::Newline),
            (KeyPress::ctrl('j'), Action::Newline),
            (KeyPress::ctrl('d'), Action::EndOfInput),
            (KeyPress::ctrl('u'), Action::DeleteToStart),
            (KeyPress::ctrl('w'), Action::DeleteWord),
            (KeyPress::ctrl('b'), Action::CaretLeft),
            (KeyPress::ctrl('f'), Action::CaretRight),
            (KeyPress::ctrl('a'), Action::CaretHome),
            (KeyPress::ctrl('e'), Action::CaretEnd),
            (KeyPress::ctrl('k'), Action::DeleteToEnd),
            (KeyPress::plain(Key::Delete), Action::DeleteForward),
            // What SSH, PuTTY and a few terminal emulators send instead of the
            // keys above: the physical Backspace arrives as `^H` and Delete as
            // `^?`. Unbound, backspace simply stops working over those links —
            // and it is the key a person presses most. `^H` IS backspace in
            // ASCII, so this is the meaning of the chord rather than a guess at
            // one.
            (KeyPress::ctrl('h'), Action::Backspace),
            (KeyPress::ctrl('?'), Action::DeleteForward),
            // Stepping between configured models without leaving the keyboard.
            // `F2` because it is what the other front end used and nothing else
            // here claims it; the list it steps through is the same one
            // `/model` and the providers panel show.
            (
                KeyPress::plain(Key::F(2)),
                Action::CycleModel { forward: true },
            ),
            (
                KeyPress::new(Key::F(2), Mods::SHIFT),
                Action::CycleModel { forward: false },
            ),
            // Same idea one key over: `F3` steps the reasoning effort the way
            // `F2` steps models, through the closed list `/effort` offers.
            // Nothing else claims F3.
            (
                KeyPress::plain(Key::F(3)),
                Action::CycleEffort { forward: true },
            ),
            (
                KeyPress::new(Key::F(3), Mods::SHIFT),
                Action::CycleEffort { forward: false },
            ),
            (KeyPress::plain(Key::Left), Action::CaretLeft),
            (KeyPress::plain(Key::Right), Action::CaretRight),
            // By word. Ctrl+arrow is what Windows and Linux terminals send,
            // Alt+arrow and `ESC b` / `ESC f` what the ones on a Mac do.
            (KeyPress::new(Key::Left, Mods::CTRL), Action::CaretWordLeft),
            (KeyPress::new(Key::Left, Mods::ALT), Action::CaretWordLeft),
            (
                KeyPress::new(Key::Char('b'), Mods::ALT),
                Action::CaretWordLeft,
            ),
            (
                KeyPress::new(Key::Right, Mods::CTRL),
                Action::CaretWordRight,
            ),
            (KeyPress::new(Key::Right, Mods::ALT), Action::CaretWordRight),
            (
                KeyPress::new(Key::Char('f'), Mods::ALT),
                Action::CaretWordRight,
            ),
            // Only where the terminal reports the modifier. One that sends `^H`
            // for Ctrl+Backspace cannot be told from one whose plain Backspace
            // is `^H`, so that byte stays one character (see `ctrl('h')`).
            (
                KeyPress::new(Key::Backspace, Mods::CTRL),
                Action::DeleteWord,
            ),
            (KeyPress::new(Key::Backspace, Mods::ALT), Action::DeleteWord),
            (KeyPress::plain(Key::Home), Action::CaretHome),
            (KeyPress::plain(Key::End), Action::CaretEnd),
            (KeyPress::plain(Key::PageUp), Action::PageScroll(-1)),
            (KeyPress::plain(Key::PageDown), Action::PageScroll(1)),
            // From prompt to prompt, for a terminal whose mouse is not ours.
            (KeyPress::new(Key::Up, Mods::ALT), Action::StepPrompt(-1)),
            (KeyPress::new(Key::Down, Mods::ALT), Action::StepPrompt(1)),
            // The arrows belong to the field, the way they do in every other
            // text input. Scrolling the conversation is pgup/pgdn and the
            // wheel — which now moves a line a notch, so nothing was lost.
            (KeyPress::plain(Key::Up), Action::CaretUp),
            (KeyPress::plain(Key::Down), Action::CaretDown),
            // `Ctrl+R` is the reverse-search chord in every shell there has
            // ever been, and the history it searches is now project-wide — so
            // it goes where the reflex already points. The reasoning fold keeps
            // its mnemonic letter and moves one modifier over: `Alt+R`. A
            // person who learned the old chord finds the new one by the same
            // letter, which is the cheapest a moved binding gets.
            //
            // `Ctrl+O` does the same, and is the one most people will press:
            // on a Mac, Option is a character key unless the terminal is told
            // otherwise, so `Option+R` types a symbol (`®`, or `@`, by layout)
            // and never arrives as `Alt+R`. `Ctrl+O` arrives on every terminal,
            // and it is the key the classic screen and other agents' screens use
            // for "show me the details".
            (KeyPress::ctrl('r'), Action::SearchHistory),
            (KeyPress::ctrl('o'), Action::ToggleFold("reasoning")),
            (
                KeyPress::new(
                    Key::Char('r'),
                    Mods {
                        ctrl: false,
                        alt: true,
                        shift: false,
                        cmd: false,
                    },
                ),
                Action::ToggleFold("reasoning"),
            ),
            (KeyPress::ctrl('t'), Action::ToggleFold("tool_call")),
            // Ctrl+V, and the alternate Windows Terminal sends instead. A
            // terminal with no bracketed-paste support delivers a screenshot
            // paste as a literal `\x16` — which is exactly why the chord is
            // bound rather than left to `Input::Paste`: the byte that arrives
            // is a key, and a key that nothing binds is a keystroke that
            // vanishes. Ctrl+Shift+V stays unbound, so a terminal's own
            // "paste as plain text" still gets through.
            (KeyPress::ctrl('v'), Action::AttachImage),
            // Some Mac terminals forward Cmd+V as a key. Terminals that
            // handle it themselves may send a paste event or nothing at all.
            #[cfg(target_os = "macos")]
            (CMD_V, Action::AttachImage),
            (
                KeyPress::new(
                    Key::Char('v'),
                    Mods {
                        ctrl: true,
                        alt: true,
                        shift: false,
                        cmd: false,
                    },
                ),
                Action::AttachImage,
            ),
            // Hand the mouse back, and take it again (`/mouse` does the same).
            // `Ctrl+G` because `Ctrl+O` went to reasoning (see above) and this is
            // one of the few control keys neither a terminal nor a shell's line
            // editor claims.
            (KeyPress::ctrl('g'), Action::ToggleMouse),
            // What Ctrl+Z does in every program a shell runs — taken back from
            // raw mode, which turns the key into a keystroke. `!cmd` runs one
            // command; this is the shell itself, all of it, with `fg` to return.
            (KeyPress::ctrl('z'), Action::Suspend),
            (KeyPress::ctrl('p'), Action::HistoryBack),
            (KeyPress::ctrl('n'), Action::HistoryForward),
            // ctrl-l is "redraw" in every terminal there has ever been, and
            // that is the reflex to serve: it is the key a person reaches for
            // when the screen is wrong.
            (KeyPress::ctrl('l'), Action::Redraw),
            // The copy reflex, bound to the OS chords rather than left to the
            // Insert fallthrough — so `Cmd+C`/`Ctrl+Shift+C` copy the selection
            // (as a mouse drag-release does) instead of typing a `c`. A no-op
            // when nothing is selected, but still consumed. Both the lowercase
            // and the shifted-uppercase char the enhanced protocol may report
            // for Ctrl+Shift+C are bound. Only fires on terminals that pass the
            // chord through; many handle their own copy and never send it.
            (
                KeyPress::new(
                    Key::Char('c'),
                    Mods {
                        cmd: true,
                        ..Mods::NONE
                    },
                ),
                Action::CopySelection,
            ),
            (
                KeyPress::new(
                    Key::Char('c'),
                    Mods {
                        ctrl: true,
                        shift: true,
                        ..Mods::NONE
                    },
                ),
                Action::CopySelection,
            ),
            (
                KeyPress::new(
                    Key::Char('C'),
                    Mods {
                        ctrl: true,
                        shift: true,
                        ..Mods::NONE
                    },
                ),
                Action::CopySelection,
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_keys_can_be_bound_except_when_an_existing_action_owns_them() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        for n in 1..=24 {
            let configured = parse_newline_bindings(&format!("f{n}")).unwrap();
            let result = keys.set_newline_bindings(configured);
            if n == 2 {
                assert!(result.is_err(), "F2 switches models");
                assert_eq!(
                    keys.resolve(KeyPress::plain(Key::F(2))),
                    Some(Action::CycleModel { forward: true })
                );
            } else if n == 3 {
                assert!(result.is_err(), "F3 steps the reasoning effort");
                assert_eq!(
                    keys.resolve(KeyPress::plain(Key::F(3))),
                    Some(Action::CycleEffort { forward: true })
                );
            } else {
                result.unwrap();
                assert_eq!(
                    keys.resolve(KeyPress::plain(Key::F(n))),
                    Some(Action::Newline)
                );
            }
        }
    }

    #[test]
    fn a_custom_newline_can_keep_a_later_default_shortcut() {
        for chord in ["alt+b", "alt+f", "ctrl+left", "alt+backspace", "cmd+v"] {
            let press = parse_chord(chord).unwrap();
            let custom = parse_newline_bindings(chord).unwrap();
            let keys = Keys::new();
            keys.add(&Default_).unwrap();
            keys.set_newline_bindings(custom.clone()).unwrap();
            assert_eq!(keys.resolve(press), Some(Action::Newline), "{chord}");
            let described = keys.describe();
            let active: Vec<_> = described
                .iter()
                .filter(|(key, _)| key == &format!("{press:?}"))
                .map(|(_, action)| action.as_str())
                .collect();
            assert_eq!(active, ["Newline"], "{chord}");
            // The setting read before the bindings mount answers the same.
            let keys = Keys::new();
            keys.set_newline_bindings(custom).unwrap();
            keys.add(&Default_).unwrap();
            assert_eq!(keys.resolve(press), Some(Action::Newline), "{chord}");
        }
        assert!(validate_newline_bindings("ctrl+w").is_err());
        assert!(validate_newline_bindings("ctrl+v").is_err());
        assert!(validate_newline_bindings("ctrl+alt+v").is_err());
    }

    #[test]
    fn custom_newline_is_transactional_and_can_be_reset() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        let custom = parse_newline_bindings("Alt+J, ctrl+j").unwrap();
        keys.set_newline_bindings(custom).unwrap();
        assert_eq!(
            keys.resolve(parse_chord("alt+j").unwrap()),
            Some(Action::Newline)
        );
        assert_eq!(keys.resolve(parse_chord("alt+enter").unwrap()), None);
        assert_eq!(
            keys.resolve(KeyPress::plain(Key::Enter)),
            Some(Action::Submit)
        );
        let before = keys.describe();
        for name in [
            "enter",
            "ctrl+c",
            "ctrl+u",
            "tab",
            "shift+tab",
            "esc",
            "ctrl+m",
            "ctrl+i",
            "ctrl+[",
        ] {
            assert!(
                keys.set_newline_bindings(parse_newline_bindings(name).unwrap())
                    .is_err(),
                "{name}"
            );
            assert_eq!(keys.describe(), before);
        }
        assert!(keys
            .configure_newline(Some(vec![]), || Err("disk full".into()))
            .is_err());
        assert_eq!(keys.describe(), before);
        keys.set_newline_bindings(Some(vec![])).unwrap();
        assert!(keys.newline_names().is_empty());
        keys.set_newline_bindings(None).unwrap();
        assert_eq!(
            keys.resolve(parse_chord("alt+enter").unwrap()),
            Some(Action::Newline)
        );
    }

    #[test]
    fn chord_parser_rejects_ambiguous_names_and_duplicates() {
        for name in ["alt+j", "CTRL+SHIFT+j", "alt+enter", "ctrl+space", "f12"] {
            let key = parse_chord(name).unwrap();
            assert_eq!(parse_chord(&chord_name(key)).unwrap(), key);
        }
        for name in [
            "j",
            "shift+j",
            "alt+",
            "ctrl+ctrl+j",
            "hyper+j",
            "f25",
            "中文",
        ] {
            assert!(parse_chord(name).is_err(), "{name}");
        }
        assert!(parse_newline_bindings("alt+j, option+J").is_err());
        assert!(parse_newline_bindings("alt+j,").is_err());
    }

    #[test]
    fn a_later_row_cannot_silently_take_a_custom_shortcut() {
        struct Late;
        impl Keymap for Late {
            fn id(&self) -> &'static str {
                "late"
            }
            fn bindings(&self) -> Vec<(KeyPress, Action)> {
                vec![
                    (parse_chord("alt+k").unwrap(), Action::Submit),
                    (parse_chord("alt+j").unwrap(), Action::Submit),
                ]
            }
        }
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        keys.set_newline_bindings(parse_newline_bindings("alt+j").unwrap())
            .unwrap();
        let before = keys.describe();
        assert!(keys.add(&Late).is_err());
        assert_eq!(keys.describe(), before);
    }

    #[test]
    fn the_default_bindings_mount_without_conflicting_with_themselves() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(keys.len(), Default_.bindings().len());
    }

    /// The line-editing reflexes every shell answers to.
    ///
    /// `ctrl-a` / `ctrl-e` are asserted to resolve to the **same** actions
    /// `Home` / `End` do, rather than to actions of their own: two ways to ask
    /// where the caret goes is how the two answers start to differ.
    #[test]
    fn the_shell_line_editing_chords_are_bound() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();

        assert_eq!(keys.resolve(KeyPress::ctrl('d')), Some(Action::EndOfInput));
        assert_eq!(keys.resolve(KeyPress::ctrl('b')), Some(Action::CaretLeft));
        assert_eq!(keys.resolve(KeyPress::ctrl('f')), Some(Action::CaretRight));
        assert_eq!(
            keys.resolve(KeyPress::ctrl('u')),
            Some(Action::DeleteToStart)
        );
        let home = keys.resolve(KeyPress::plain(Key::Home));
        let end = keys.resolve(KeyPress::plain(Key::End));
        assert_eq!(keys.resolve(KeyPress::ctrl('a')), home, "ctrl-a is Home");
        assert_eq!(keys.resolve(KeyPress::ctrl('e')), end, "ctrl-e is End");
        assert_eq!(
            keys.resolve(KeyPress::ctrl('k')),
            Some(Action::DeleteToEnd),
            "ctrl-k cuts the rest of the line"
        );
        assert_eq!(
            keys.resolve(KeyPress::plain(Key::Delete)),
            Some(Action::DeleteForward),
            "the composer had no forward delete at all: Delete was unbound"
        );
    }

    /// One key steps to the next model, shifted steps back.
    ///
    /// Both directions asserted: a cycle you cannot walk back is one a person
    /// has to walk all the way round, and on a list of two that is the same
    /// key twice.
    /// Reasoning is on a key every terminal delivers. `Alt+R` stays, but on a
    /// Mac `Option+R` types a symbol unless the terminal is set up otherwise,
    /// so `Ctrl+O` is the one that has to work; the mouse moved to `Ctrl+G`.
    #[test]
    fn reasoning_is_ctrl_o_and_the_mouse_is_ctrl_g() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        let reasoning = Some(Action::ToggleFold("reasoning"));
        assert_eq!(keys.resolve(KeyPress::ctrl('o')), reasoning);
        assert_eq!(
            keys.resolve(KeyPress::new(
                Key::Char('r'),
                Mods {
                    ctrl: false,
                    alt: true,
                    shift: false,
                    cmd: false,
                },
            )),
            reasoning,
            "alt-r still works where the terminal sends it"
        );
        assert_eq!(keys.resolve(KeyPress::ctrl('g')), Some(Action::ToggleMouse));
    }

    #[test]
    fn f2_steps_between_models_and_shift_f2_steps_back() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(
            keys.resolve(KeyPress::plain(Key::F(2))),
            Some(Action::CycleModel { forward: true })
        );
        assert_eq!(
            keys.resolve(KeyPress::new(Key::F(2), Mods::SHIFT)),
            Some(Action::CycleModel { forward: false })
        );
    }

    #[test]
    fn f3_steps_effort_and_shift_f3_steps_back() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(
            keys.resolve(KeyPress::plain(Key::F(3))),
            Some(Action::CycleEffort { forward: true })
        );
        assert_eq!(
            keys.resolve(KeyPress::new(Key::F(3), Mods::SHIFT)),
            Some(Action::CycleEffort { forward: false })
        );
    }

    /// 「中断并立即发送」是自己一个键,不是 `esc`。
    ///
    /// 面板一直写着有这么一下,只是写的是 `esc` —— 而 `esc` 取消之后把
    /// 排队的话丢了。两个动作分开:`esc` 仍然是干净的「停下」,
    /// `Ctrl+X` 是那句承诺。
    ///
    /// 并列钉住 `esc` 没被改掉:把两个意思压回一个键上,正是这条要修的
    /// 毛病。
    #[test]
    fn interrupt_and_send_is_its_own_key() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(
            keys.resolve(KeyPress::ctrl('x')),
            Some(Action::InterruptAndSend)
        );
        assert_eq!(
            keys.resolve(KeyPress::plain(Key::Esc)),
            Some(Action::Escape)
        );
        assert_eq!(keys.resolve(KeyPress::ctrl('c')), Some(Action::Cancel));
    }

    #[test]
    fn shift_backspace_erases_instead_of_becoming_an_unbound_chord() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(
            keys.resolve(KeyPress::new(Key::Backspace, Mods::SHIFT)),
            Some(Action::Backspace)
        );
    }

    /// What SSH and PuTTY send instead. Unbound, backspace stops working over
    /// those links — and it is the key pressed most.
    #[test]
    fn the_ascii_control_forms_of_backspace_and_delete_still_work() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(
            keys.resolve(KeyPress::ctrl('h')),
            Some(Action::Backspace),
            "^H is backspace in ASCII, and is what some terminals send for it"
        );
        assert_eq!(
            keys.resolve(KeyPress::ctrl('?')),
            Some(Action::DeleteForward),
            "^? is what they send for Delete"
        );
    }

    #[test]
    fn paste_keeps_control_shortcuts_and_accepts_forwarded_cmd_v_on_macos() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        for chord in ["ctrl+v", "ctrl+alt+v"] {
            assert_eq!(
                keys.resolve(parse_chord(chord).unwrap()),
                Some(Action::AttachImage),
                "{chord}"
            );
        }
        assert_eq!(
            keys.resolve(parse_chord("cmd+v").unwrap()),
            cfg!(target_os = "macos").then_some(Action::AttachImage)
        );
        assert_eq!(keys.resolve(parse_chord("ctrl+shift+v").unwrap()), None);
        assert_eq!(keys.resolve(KeyPress::ch('v')), Some(Action::Insert('v')));
    }

    #[test]
    fn cmd_c_and_ctrl_shift_c_copy_rather_than_type_a_c() {
        // The copy reflex: a person who selects text and reaches for the OS copy
        // chord must not have a literal `c` land in the field. Both forms map to
        // the same copy the mouse drag already performs.
        let keys = Keys::new();
        keys.add(&Default_).unwrap();

        let cmd_c = KeyPress::new(
            Key::Char('c'),
            Mods {
                cmd: true,
                ..Mods::NONE
            },
        );
        assert_eq!(
            keys.resolve(cmd_c),
            Some(Action::CopySelection),
            "Cmd+C copies, it does not type a c"
        );

        let ctrl_shift_c = KeyPress::new(
            Key::Char('c'),
            Mods {
                ctrl: true,
                shift: true,
                ..Mods::NONE
            },
        );
        assert_eq!(
            keys.resolve(ctrl_shift_c),
            Some(Action::CopySelection),
            "Ctrl+Shift+C copies, it does not type a c"
        );

        // The shifted char some terminals report for the same chord.
        let ctrl_shift_upper = KeyPress::new(
            Key::Char('C'),
            Mods {
                ctrl: true,
                shift: true,
                ..Mods::NONE
            },
        );
        assert_eq!(
            keys.resolve(ctrl_shift_upper),
            Some(Action::CopySelection),
            "the uppercase form the enhanced protocol may send also copies"
        );
    }

    #[test]
    fn two_rows_claiming_one_key_is_caught_at_mount_not_at_press() {
        struct Rival;
        impl Keymap for Rival {
            fn id(&self) -> &'static str {
                "rival"
            }
            fn bindings(&self) -> Vec<(KeyPress, Action)> {
                vec![(KeyPress::ctrl('d'), Action::Clear)]
            }
        }
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        let err = keys.add(&Rival).unwrap_err();
        assert!(err.contains("都绑定了"), "{err}");
        assert!(err.contains("rival"), "it names the newcomer: {err}");
    }

    #[test]
    fn typing_falls_through_rather_than_being_bound_per_character() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        assert_eq!(keys.resolve(KeyPress::ch('x')), Some(Action::Insert('x')));
        assert_eq!(keys.resolve(KeyPress::ch('中')), Some(Action::Insert('中')));
        // A bound char still wins.
        assert_eq!(keys.resolve(KeyPress::ctrl('d')), Some(Action::EndOfInput));
    }

    /// A downstream build can rebind one press without re-declaring the other
    /// forty. The clash test above is this one's negative control: the same
    /// collision without the declaration is still refused.
    #[test]
    fn a_row_takes_over_one_press_only_by_saying_so() {
        struct Mine;
        impl Keymap for Mine {
            fn id(&self) -> &'static str {
                "mine"
            }
            fn bindings(&self) -> Vec<(KeyPress, Action)> {
                vec![(KeyPress::ctrl('d'), Action::Clear)]
            }
            fn overrides(&self) -> Vec<KeyPress> {
                vec![KeyPress::ctrl('d')]
            }
        }
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        keys.add(&Mine).unwrap();
        assert_eq!(keys.resolve(KeyPress::ctrl('d')), Some(Action::Clear));
        // Everything else the shipped map bound is still bound.
        assert_eq!(keys.resolve(KeyPress::ctrl('w')), Some(Action::DeleteWord));
        // Unloading the row that took it leaves the press unbound rather than
        // restoring what it displaced: an override is a replacement, not a
        // stack, and a screen that quietly resurrected an old binding would be
        // a third answer to "what does ctrl-d do".

        keys.remove("mine");
        assert_eq!(keys.resolve(KeyPress::ctrl('d')), None);
    }

    #[test]
    fn unmounting_a_row_takes_its_bindings_with_it() {
        let keys = Keys::new();
        keys.add(&Default_).unwrap();
        keys.remove("keys-default");
        assert!(keys.is_empty());
        assert_eq!(keys.resolve(KeyPress::ctrl('d')), None);
    }
}
