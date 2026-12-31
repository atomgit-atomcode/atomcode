//! The one-line header: what is running, on what, at what cost.

use crate::i18n::{t, Msg};
use atomcode_harness::session::SessionEvent;

use crate::footer::Field;
// One frame per tick, shared with the live line above the composer: two panels
// cycling two different sets, or the same set out of phase, is two front ends
// on one screen. Which set is the terminal's answer, so it comes from `caps`.
use crate::frame::{Color, Line, Span, Style};
use crate::module::{Height, View};
use crate::moment::{Activity, Moment, Viewport};
use crate::theme::{self, Role};
use crate::width;

pub const ID: &str = "status";

#[derive(Default)]
pub struct State {
    pub turns: u64,
    pub model: String,
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    /// The cached part of the last request's context, read off the same reading
    /// as `prompt_tokens`. The row's `cache NN%` is the session's rate
    /// (`session_cached` over `session_prompt`), not this one request's.
    pub cached_tokens: u32,
    /// Every request's prompt and cached tokens, summed over the session — what
    /// the row's `cache NN%` is a share of, the way the classic screen's footer
    /// reads it: how well the cache is doing for this conversation, not for the
    /// last request (which the turn's own summary line already says). A resumed
    /// session's log is replayed through `absorb`, so its history counts too.
    pub session_prompt: u64,
    pub session_cached: u64,
    pub tool_calls: u32,
    pub last_stop: Option<String>,
    /// The model has answered, so a context still at zero is one the provider
    /// does not report rather than an empty one.
    pub answered: bool,
}

pub struct Status;

/// The provider label to put in front of the model name, or `""`.
///
/// Only when the wire name is ambiguous. Two configured accounts sending the
/// same name is the one case where the bare name cannot say which budget or
/// channel is live — so it reads `AtomGit/deepseek-flash` there, and
/// `deepseek-flash` everywhere else. The same rule tuix applies to its
/// `(Channel)` suffix, asked of the same list.
///
/// The row asked is the one the session was resolved to, not the one marked
/// `current`: where the name alone is ambiguous the file's own mark stays up,
/// and that says which account the *next* session starts on. A session no row
/// was resolved for, or a name that is unique, says nothing and the bare model
/// name stands.
fn provider_prefix(providers: &crate::providers::ProvidersView, model: &str) -> String {
    let Some(row) = providers.live_row() else {
        return String::new();
    };
    if row.model != model
        || providers
            .models()
            .iter()
            .filter(|m| m.model == model)
            .count()
            < 2
    {
        return String::new();
    }
    let label = providers
        .account(&row.account)
        .map(|a| a.label.as_str())
        .unwrap_or(row.account.as_str());
    if label.is_empty() {
        return String::new();
    }
    format!("{label}/")
}

impl View for Status {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(state: &mut State, fact: &SessionEvent) {
        match fact {
            SessionEvent::TurnStart { turn } => {
                state.turns = *turn;
                state.last_stop = None;
            }
            SessionEvent::RequestHeader { model, .. } => state.model = model.clone(),
            SessionEvent::Usage { usage, .. } => {
                // The LATEST request's prompt, not a session-wide max: the gauge
                // answers "how full is the window NOW". Within a turn the prompt only
                // grows, so overwriting reads the same as a max — but when compaction
                // cuts the history the next request is smaller, and the gauge must drop
                // with it. A max would stay pinned at the pre-compaction peak, a stale
                // over-100% red long after the context came back down. This mirrors the
                // live line (`modules::live`), which already tracks the latest request.
                // A prompt of zero is a provider that sent the report without the
                // figure, so what the row knows stands.
                if usage.prompt > 0 {
                    state.prompt_tokens = usage.prompt;
                }
                state.completion_tokens += usage.completion;
                // The cached share belongs to one request, so it is the last
                // reading rather than a max: a hit rate is only meaningful against
                // the context it was measured on.
                state.cached_tokens = usage.cached;
                state.session_prompt += u64::from(usage.prompt);
                state.session_cached += u64::from(usage.cached);
            }
            SessionEvent::AssistantMessage { .. } => state.answered = true,
            SessionEvent::StepEnd { tool_calls, .. } => state.tool_calls += tool_calls,
            SessionEvent::TurnEnd { stop, .. } => state.last_stop = Some(format!("{stop:?}")),
            _ => {}
        }
    }

    /// The bottom line: what model, where, how full the context is, how much of
    /// it was cached — `model │ cwd │ 49.0K/512K tok (10%) │ cache 96%`, with the
    /// home directory collapsed to `~`.
    ///
    /// Each part carries its own colour: the model in the theme accent, the cwd
    /// muted grey, the context usage green (shifting to yellow then red as the
    /// window fills toward the auto-compaction threshold), the cache ratio gold,
    /// the separators muted. It puts this last and lets it end where its text ends
    /// — the thing you glance at, not the thing you read. A reverse-video bar
    /// across the top is what an editor does; a coding agent's screen belongs to
    /// the conversation.
    ///
    /// On a narrow terminal the parts drop in tuix's order rather than the whole
    /// row truncating: the cwd shrinks to its project name, then the usage goes,
    /// then the cache, so the model — the one thing you always need — is the last
    /// to be squeezed.
    fn render(state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        use crate::el::El;

        let w = vp.rect.w;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        // The `再按 Ctrl+C 退出` hint takes the whole row while it is up — this is
        // the footer below the box, where tuix and Claude Code put their exit
        // prompt. It rides `notice.below` rather than a flag of its own so its
        // expiry (the two-second exit window) is the one thing that decides both
        // that it shows and that a second Ctrl+C quits. Left-aligned and muted:
        // it is a prompt, not a report, and it is gone in two seconds.
        if let Some(hint) = vp
            .moment
            .notice
            .as_ref()
            .filter(|n| n.below && n.is_live(vp.moment.now))
        {
            return El::styled(hint.text.clone(), theme::fg(Role::Muted)).lay(w);
        }
        let caps = vp.moment.caps;
        let dim = theme::fg(Role::Muted);
        // The status row separates its fields with a vertical bar the way tuix's
        // does (`model │ cwd │ …`), not the middle dot the rest of the screen uses
        // between inline figures — so the fields read as columns. ASCII `|` where
        // the terminal cannot draw box-drawing. Its measured width feeds
        // `fit_parts`, so the fitting counts the same gaps the row draws.
        let sep_text = format!(" {} ", caps.g(crate::caps::Glyph::Vertical));
        let sep_w = width::str_width(&sep_text);

        let footer = &vp.moment.footer;
        let sep_style = footer.separator.map_or(dim, |c| Style::new().fg(c));

        // The mode leads the default row unless a directory restriction takes
        // precedence. The default mode (ask) needs no badge.
        let mode = footer
            .shows(Field::Mode)
            .then(|| mode_badge(vp.moment.mode, caps))
            .flatten()
            .map(|(text, style)| Part::kept(text, style));

        // Whose screen this is, when it is a team member's rather than the
        // lead's: everything below and everything typed is that member's.
        let viewing = &vp.moment.viewing;
        let member =
            (footer.shows(Field::Member) && !viewing.is_empty() && *viewing != vp.moment.lead)
                .then(|| {
                    let name = t(Msg::StatusMember {
                        name: viewing.rsplit('/').next().unwrap_or(viewing),
                    })
                    .into_owned();
                    Part::kept(name, theme::fg(Role::Accent))
                });

        // The cat while a turn runs, or a goal is judged after one, in the
        // warning gold so "it is still going" reads at a glance. The phase comes
        // from the injected tick, never a clock (docs/adr/0008). The live line
        // already says a turn is stopping.
        let activity = cat_running(vp.moment)
            .then(|| Part::kept(working_indicator(vp.moment), theme::fg(Role::Warning)));
        // A repeating `/loop` still reports here. `/goal` deliberately does not:
        // its compact `Goal active` badge lives on the tip row above the
        // composer, where autonomous goal state is visible without squeezing
        // model, cwd, context and cache out of this row.
        let autonomy = vp
            .moment
            .autonomy
            .as_ref()
            .filter(|running| running.kind != "goal")
            .map(|running| Part::kept(autonomy_badge(running), theme::fg(Role::Accent)));
        // No block for background sessions (2026-09-29, the user's call): the
        // row is for this conversation. What runs out of view is said where it
        // needs the person — the tip row, the live line — and the rest is one
        // ← (or `/bg`) away in the panel.
        //
        // `!` shell mode, said on the row while the line starts with `!` — the
        // same words tuix puts in its footer: what the bare `!` did, then what
        // Enter will do once there is a command after it. Not a configurable
        // field: it is about the very next key, so it is always said.
        let shell_hint = (vp.moment.secret.is_none()
            && crate::shell::in_shell_mode(&vp.moment.input))
        .then(|| {
            use crate::i18n::product::{t as pt, Msg as PMsg};
            let msg = if crate::shell::asks_for_shell(&vp.moment.input).is_some() {
                PMsg::BashInputHint
            } else {
                PMsg::ShellModeHint
            };
            Part {
                full: vec![(pt(msg).into_owned(), theme::fg(Role::Brand))],
                short: None,
                fit: Fit::Keep,
            }
        });
        // How much allowance is left, but only once it is close enough to
        // change what a person does. Warning while there is still room to
        // change course; error once there is not — the same two steps the usage
        // page's bar takes, so one glance and the other agree.
        let allowance = vp.moment.allowance.as_ref().and_then(|left| {
            allowance_badge(left, vp.moment.now).map(|text| {
                let role = if left.percent >= ALLOWANCE_SPENT {
                    Role::Error
                } else {
                    Role::Warning
                };
                Part::kept(text, theme::fg(role))
            })
        });

        // Prefer the description's model — the configured name the welcome shows
        // — over the folded one from the last `RequestHeader`. The description is
        // moved the instant a model is switched (`AgentEvent::Described` writes
        // `moment.model`), so the row follows a switch straight away; the folded
        // name only refreshes when the next request actually goes out. Trusting
        // the folded one as primary left the row a model behind after a switch —
        // and stuck there when the next turn errored (e.g. a bad key) before its
        // header ever went out. The folded name is the fallback for before the
        // first description arrives, and the brand is the last resort.
        //
        // The thinking level rides on the model, as `model [high]`, the shape
        // tuix draws: it is a property of how *this* model is driven, not a
        // field of its own, and a level with no model named would be a badge
        // about nothing. Nothing is appended when the session has no opinion —
        // the endpoint's default stands, and the row does not invent a level
        // nobody configured.
        let mut model_str = if !vp.moment.model.is_empty() {
            vp.moment.model.clone()
        } else if !state.model.is_empty() {
            state.model.clone()
        } else if vp.moment.unready.is_some() {
            // No model because no turn can be taken: say so where the model
            // goes, as tuix does, rather than a name that reads as a model.
            crate::i18n::product::t(crate::i18n::product::Msg::StatusModelNotConfigured)
                .into_owned()
        } else {
            "atomcode".to_string()
        };
        // The gateway's display alias wins when the live model has one: the
        // footer names the model the way the picker does, by the alias the
        // server advertises, not the wire id. The prefix match below still
        // asks about the wire name — aliases do not disambiguate accounts.
        let wire_name = model_str.clone();
        if let Some(alias) = vp
            .moment
            .providers
            .models()
            .iter()
            .find(|m| m.model == model_str || m.id == model_str)
            .and_then(|m| m.localized_alias().map(str::to_string))
        {
            model_str = alias;
        }
        // Which account is answering, said only where the bare name cannot: the
        // name goes in front, so it reads as the qualified name the way the
        // model picker lists it. Asked of the name alone — the level is not
        // part of what any row carries, so it must not be in what is matched.
        let prefix = provider_prefix(&vp.moment.providers, &wire_name);
        if !prefix.is_empty() {
            model_str.insert_str(0, &prefix);
        }
        if let Some(level) = vp.moment.effort {
            model_str.push_str(&format!(" [{}]", level.as_str()));
        }

        // Where: the directory, shrinking to its project name on a narrow row.
        //
        // The built-in row says it the way it always has — `project [branch]`,
        // the branch in the brand colour, inside the one directory field. Once a
        // person has chosen their own fields the two are separate: the
        // directory is its path, and the branch is a field of its own that
        // they placed (or left out) themselves. Asked of git only when a field
        // that says it is shown.
        let merged = footer.is_built_in();
        let branch_style = footer
            .color(Field::Branch)
            .map_or(theme::fg(Role::Brand), |c| Style::new().fg(c));
        let cwd_style = footer.color(Field::Cwd).map_or(dim, |c| Style::new().fg(c));
        let place = (footer.shows(Field::Cwd)
            || footer.shows(Field::Project)
            || footer.shows(Field::Branch))
        .then(|| {
            let cwd = vp.moment.member_cwd.as_deref().unwrap_or(&vp.moment.cwd);
            let cwd_full = crate::text::collapse_home(cwd);
            match crate::git_branch::worktree_branch(cwd) {
                Some((root, branch)) => {
                    let project = root
                        .file_name()
                        .unwrap_or(root.as_os_str())
                        .to_string_lossy()
                        .into_owned();
                    if merged {
                        let label = format!("{project} [{branch}]");
                        (label, project.clone(), project, Some(branch))
                    } else {
                        let base = path_basename(&cwd_full).to_owned();
                        (cwd_full, base, project, Some(branch))
                    }
                }
                None => {
                    let base = path_basename(&cwd_full).to_owned();
                    (cwd_full, base.clone(), base, None)
                }
            }
        });
        let cwd_spans = |text: &str, branch: Option<&String>| {
            let suffix = branch
                .filter(|_| merged)
                .map(|b| format!(" [{b}]"))
                .unwrap_or_default();
            match text.strip_suffix(&suffix).filter(|_| !suffix.is_empty()) {
                Some(path) => vec![
                    (path.to_string(), cwd_style),
                    (suffix.clone(), branch_style),
                ],
                None => vec![(text.to_string(), cwd_style)],
            }
        };

        // What the model is carrying now: the last request's prompt, or — once a
        // compaction or an undo took history out and before the next request
        // reports — what the host says is left.
        // Green, shifting to yellow then red as the window fills toward the
        // auto-compaction threshold. Only what means something: it appears once
        // there are tokens or a window to report, never as a bare zero, and not
        // as an empty context after answers nobody reported the size of.
        let used = vp.moment.ctx_left.unwrap_or(state.prompt_tokens);
        let ctx_style = match ctx_fill_pct(used, vp.moment.ctx_window) {
            p if p >= 90 => theme::fg(Role::Error),
            p if p >= 70 => theme::fg(Role::Warning),
            _ => theme::fg(Role::Success),
        };

        let mut parts: Vec<Part> = Vec::new();
        // The lead's directory can require approval even in auto mode. Put
        // that warning first so it outlasts the mode on narrow terminals.
        if merged
            && vp.moment.member_cwd.is_none()
            && vp.moment.project_trusted == Some(false)
            && !(vp.moment.mode == Some(atomcode_host_api::Mode::Auto)
                && vp.moment.temporary_project_access)
        {
            parts.push(Part::kept(
                t(Msg::TrustStatusRestricted).into_owned(),
                theme::fg(Role::Warning),
            ));
        }
        let mut shell_hint = shell_hint;
        let (mut mode, mut member, mut activity, mut autonomy, mut allowance) =
            (mode, member, activity, autonomy, allowance);
        for &field in &footer.fields {
            // The shell hint goes where the info group ends: before the first
            // of the status badges, or at the end of a row that has none.
            if matches!(
                field,
                Field::Loop | Field::Allowance | Field::Activity | Field::Update | Field::Jobs
            ) {
                parts.extend(shell_hint.take());
            }
            let part = match field {
                Field::Mode => mode.take(),
                Field::Member => member.take(),
                Field::Activity => activity.take(),
                Field::Loop => autonomy.take(),
                Field::Allowance => allowance.take(),
                Field::Model => Some(Part {
                    full: vec![(model_str.clone(), theme::fg(Role::Accent))],
                    short: None,
                    fit: Fit::Essential,
                }),
                Field::Cwd => place.as_ref().filter(|(full, ..)| !full.is_empty()).map(
                    |(full, base, _, branch)| Part {
                        full: cwd_spans(full, branch.as_ref()),
                        short: Some(cwd_spans(base, branch.as_ref())),
                        fit: Fit::Keep,
                    },
                ),
                Field::Project => place
                    .as_ref()
                    .map(|(_, _, project, _)| Part::extra(project.clone(), dim)),
                // In the built-in row the branch rides on the directory.
                Field::Branch if merged => None,
                Field::Branch => place
                    .as_ref()
                    .and_then(|(_, _, _, branch)| branch.clone())
                    .map(|branch| Part::extra(branch, branch_style)),
                Field::Quota => quota_part(&vp.moment.quota),
                Field::Ctx => {
                    (used > 0 || (vp.moment.ctx_window > 0 && !state.answered)).then(|| {
                        let text = format_ctx_usage(used as usize, vp.moment.ctx_window as usize);
                        let full = match text.split_once(" · ") {
                            Some((usage, count)) => {
                                vec![(usage.to_string(), ctx_style), (format!(" · {count}"), dim)]
                            }
                            None => vec![(text, ctx_style)],
                        };
                        Part {
                            full,
                            short: None,
                            fit: Fit::Drop(1),
                        }
                    })
                }
                Field::Cache => {
                    cache_indicator(state.session_cached, state.session_prompt).map(|text| Part {
                        full: vec![(text, theme::fg(Role::Warning))],
                        short: None,
                        fit: Fit::Drop(2),
                    })
                }
                Field::Tokens => {
                    (state.session_prompt > 0 || state.completion_tokens > 0).then(|| {
                        let text = t(Msg::StatusTokens {
                            input: &format_tok_count(state.session_prompt as usize, false),
                            output: &format_tok_count(state.completion_tokens as usize, false),
                        })
                        .into_owned();
                        Part::extra(text, dim)
                    })
                }
                Field::Turns => (state.turns > 0).then(|| {
                    let text = t(Msg::StatusTurns { turns: state.turns }).into_owned();
                    Part::extra(text, dim)
                }),
                Field::Tools => (state.tool_calls > 0).then(|| {
                    let text = t(Msg::TurnTools {
                        tools: state.tool_calls,
                    })
                    .into_owned();
                    Part::extra(text, dim)
                }),
                Field::Elapsed => turn_elapsed(vp.moment)
                    .map(|ms| Part::extra(crate::text::compact_duration(ms), dim)),
                Field::Clock => vp
                    .moment
                    .unix_ms
                    .and_then(crate::content::clock_of)
                    .map(|clock| Part::extra(clock, dim)),
                Field::Session => vp
                    .moment
                    .title
                    .as_ref()
                    .filter(|title| !title.trim().is_empty())
                    .map(|title| Part::extra(title.clone(), dim)),
                Field::Version => Some(Part::extra(format!("v{}", env!("CARGO_PKG_VERSION")), dim)),
                // A newer build: a nudge, so only in the room left over — the
                // way tuix gives it the lowest place in its footer. Never pushes
                // the model or the directory off the row.
                Field::Update => vp.moment.update.as_ref().map(|text| Part {
                    full: vec![(text.clone(), dim)],
                    short: None,
                    fit: Fit::IfRoom,
                }),
                // Drawn at the right edge below, wherever it is listed.
                Field::Jobs => None,
            };
            if let Some(mut part) = part {
                // A row a person ordered gives way in their order: the last
                // field they listed goes first. Only the model always stays,
                // and the update nudge still takes only the room left over.
                if !footer.is_built_in() && matches!(part.fit, Fit::Keep | Fit::Drop(_)) {
                    part.fit = Fit::Drop(0);
                }
                // The directory took its own colours (and the branch's) above.
                if let Some(color) = footer.color(field).filter(|_| field != Field::Cwd) {
                    for (_, style) in &mut part.full {
                        *style = Style::new().fg(color);
                    }
                    for (_, style) in part.short.iter_mut().flatten() {
                        *style = Style::new().fg(color);
                    }
                }
                parts.push(part);
            }
        }
        parts.extend(shell_hint);

        let (on, short) = fit_parts(&parts, w as usize, sep_w);
        let mut row: Vec<El> = Vec::new();
        for (part, _) in parts.iter().zip(&on).filter(|(_, on)| **on) {
            if !row.is_empty() {
                row.push(El::styled(sep_text.clone(), sep_style));
            }
            for (text, style) in part.spans(short) {
                row.push(El::styled(text.clone(), *style));
            }
        }
        let mut lines = El::row(row).lay(w);
        let count = vp.moment.running_shell_jobs;
        if let Some(line) = lines
            .first_mut()
            .filter(|_| count > 0 && footer.shows(Field::Jobs))
        {
            let badge = t(Msg::WorkRunningStatus { count }).into_owned();
            let style = footer
                .color(Field::Jobs)
                .map_or(theme::fg(Role::Warning), |c| Style::new().fg(c));
            // Leave one cell at the edge and a gap after the existing status.
            // Measure the laid-out line so the badge never pushes anything off.
            let gap = (w as usize).saturating_sub(line.width() + width::str_width(&badge) + 1);
            if gap >= 2 {
                line.push(Span::raw(" ".repeat(gap)).decoration());
                line.push(Span::styled(badge, style));
                line.push(Span::raw(" ").decoration());
            }
        }
        lines
    }

    fn height(_: &State, _: &Moment, _: u16) -> Height {
        Height::Fixed(1)
    }

    /// The cat needs frames while it runs; nothing else here does.
    fn tick(_: &State, moment: &Moment) -> Option<std::time::Duration> {
        cat_running(moment).then_some(crate::module::SPINNER_FRAME)
    }
}

/// Last non-empty path segment — the project name shown when a narrow row cannot
/// fit the whole cwd. Splits on both `/` and `\` so a Windows path outside the
/// home dir (which arrives with backslashes) still shrinks to its last segment.
fn path_basename(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|seg| !seg.is_empty())
        .unwrap_or(path)
}

/// A token count in the status row's units, `atomcode-tuix`'s `format_tok_count`:
/// `K` below a million and `M` at/above it. `round_clean` keeps a round value
/// clean (`512K`, `1M`) for the window; the used count keeps one decimal
/// (`49.0k`) so it is visibly moving.
fn format_tok_count(n: usize, round_clean: bool) -> String {
    if n >= 1_000_000 {
        if round_clean && n.is_multiple_of(1_000_000) {
            format!("{}M", n / 1_000_000)
        } else {
            format!("{:.1}M", n as f64 / 1_000_000.0)
        }
    } else if n >= 1000 {
        if round_clean && n.is_multiple_of(1000) {
            format!("{}K", n / 1000)
        } else if round_clean {
            format!("{:.0}K", n as f64 / 1000.0)
        } else {
            format!("{:.1}K", n as f64 / 1000.0)
        }
    } else {
        format!("{n}")
    }
}

/// Context usage as `49.0K/512K tok (10%)` when the window is known, or a bare
/// `49.0K tok` when the provider has not reported one yet.
fn format_ctx_usage(used: usize, window: usize) -> String {
    let used_label = format_tok_count(used, false);
    if window == 0 {
        format!("{used_label} tok")
    } else {
        let window_label = format_tok_count(window, true);
        let pct = (used as f64 / window as f64 * 100.0).round() as u64;
        format!("{used_label}/{window_label} tok ({pct}%)")
    }
}

/// How full the window is, as a whole percent, or `0` when the window is unknown.
fn ctx_fill_pct(used: u32, window: u32) -> u64 {
    if window == 0 {
        0
    } else {
        (used as u64).saturating_mul(100) / window as u64
    }
}

/// The cache-hit segment (`cache 96%`), or `None` when the provider reported no
/// caching — a `cache 0%` would state a fact we do not have, the same rule the
/// zero token counter follows.
fn cache_indicator(cached: u64, prompt: u64) -> Option<String> {
    (cached > 0 && prompt > 0).then(|| {
        let pct = (cached * 100 / prompt).min(100);
        crate::i18n::t(crate::i18n::Msg::SessionCached { pct }).into_owned()
    })
}

/// How a part gives way on a narrow row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    /// The model: never let go of. `El` truncates it only when it alone is
    /// wider than the screen.
    Essential,
    /// Stays while anything else can give way; the cwd shrinks to its `short`
    /// form first. Let go of, last listed first, only when the row still does
    /// not fit — a field is drawn whole or not at all.
    Keep,
    /// Leaves, lowest rank first: the fields a person added (0), then the
    /// context usage (1), then the cache ratio (2).
    Drop(u8),
    /// Only in the room left once everything else is placed.
    IfRoom,
}

/// One field of the row, as coloured spans.
struct Part {
    full: Vec<(String, Style)>,
    /// The narrower form a crowded row uses (the cwd's project name).
    short: Option<Vec<(String, Style)>>,
    fit: Fit,
}

impl Part {
    fn kept(text: String, style: Style) -> Part {
        Part {
            full: vec![(text, style)],
            short: None,
            fit: Fit::Keep,
        }
    }

    /// A field beyond the built-in row: the first to go when space is short.
    fn extra(text: String, style: Style) -> Part {
        Part {
            full: vec![(text, style)],
            short: None,
            fit: Fit::Drop(0),
        }
    }

    fn spans(&self, short: bool) -> &[(String, Style)] {
        match (&self.short, short) {
            (Some(spans), true) => spans,
            _ => &self.full,
        }
    }

    fn width(&self, short: bool) -> usize {
        self.spans(short)
            .iter()
            .map(|(text, _)| width::str_width(text))
            .sum()
    }
}

/// Which parts fit in `w`, and whether the cwd is shortened.
///
/// A part is drawn whole or not at all: a field cut off at the edge (`ctx 9…`)
/// reads as a different figure. Degrades in tuix's order for a narrow
/// terminal, after first letting go of any field a person added, last listed
/// first: shorten the cwd to its project name, then drop the context usage,
/// then the cache ratio, and then whatever is still too much, last first. Only
/// the model stays regardless — `El` truncates it when it alone is wider than
/// the screen. A part that only takes the room left over is placed last, the
/// way the update nudge always was.
/// `sep_w` is the separator `render` draws between parts, so the fitting counts
/// the same gaps the row will.
fn fit_parts(parts: &[Part], w: usize, sep_w: usize) -> (Vec<bool>, bool) {
    let taken = |on: &[bool], short: bool| {
        let placed: Vec<usize> = parts
            .iter()
            .zip(on)
            .filter(|(part, on)| **on && part.fit != Fit::IfRoom)
            .map(|(part, _)| part.width(short))
            .collect();
        placed.iter().sum::<usize>() + sep_w * placed.len().saturating_sub(1)
    };
    let mut on = vec![true; parts.len()];
    let mut short = false;
    for i in (0..parts.len()).rev() {
        if taken(&on, short) <= w {
            break;
        }
        if parts[i].fit == Fit::Drop(0) {
            on[i] = false;
        }
    }
    if taken(&on, short) > w {
        short = true;
    }
    for rank in [1, 2] {
        if taken(&on, short) <= w {
            break;
        }
        for (part, on) in parts.iter().zip(on.iter_mut()) {
            if part.fit == Fit::Drop(rank) {
                *on = false;
            }
        }
    }
    for i in (0..parts.len()).rev() {
        if taken(&on, short) <= w {
            break;
        }
        if parts[i].fit == Fit::Keep {
            on[i] = false;
        }
    }
    let mut used = taken(&on, short);
    for (part, on) in parts.iter().zip(on.iter_mut()) {
        if part.fit == Fit::IfRoom {
            let need = sep_w + part.width(short);
            if used + need <= w {
                used += need;
            } else {
                *on = false;
            }
        }
    }
    (on, short)
}

/// Every allowance window the host reported, `5 小时 32% · 每周 10%`, or
/// `None` when it reported none (not a CodingPlan account, or not asked yet).
///
/// Quiet until a window gets close, then the allowance badge's two steps:
/// warning from [`ALLOWANCE_NEAR`], error from [`ALLOWANCE_SPENT`], judged on
/// the fullest window.
fn quota_part(windows: &[crate::moment::Allowance]) -> Option<Part> {
    let fullest = windows.iter().map(|w| w.percent).max()?;
    let text = windows
        .iter()
        .map(|w| format!("{} {}%", w.label, w.percent))
        .collect::<Vec<_>>()
        .join(" · ");
    let role = match fullest {
        p if p >= ALLOWANCE_SPENT => Role::Error,
        p if p >= ALLOWANCE_NEAR => Role::Warning,
        _ => Role::Muted,
    };
    Some(Part::extra(text, theme::fg(role)))
}

/// How long the turn in flight has run, from the committed start when there
/// is one — the same reading the live line takes, without the goal clock.
fn turn_elapsed(moment: &Moment) -> Option<u64> {
    if moment.activity != Activity::Working {
        return None;
    }
    if let (Some(now), Some(started)) = (moment.unix_ms, moment.turn_started_unix_ms) {
        return Some(now.saturating_sub(started));
    }
    let started = moment.turn_started?;
    Some(moment.now.as_millis().saturating_sub(started.as_millis()))
}

/// What the status line says about how much this session may do without asking.
///
/// `None` for a mode that needs no badge — `ask`, where every session starts, so
/// a badge for it would be permanent chrome that stopped meaning "somebody
/// changed something" — **and for a mode the host has not reported at all**.
/// The two are the same drawing and different facts: this function answers the
/// second without knowing which it was, and [`Moment::mode`] keeps the
/// distinction for whoever needs it.
///
/// The four modes are drawn as a glyph plus the word the `/mode` list uses,
/// because that is the word a person typed to get here and the one they will
/// type to get out. The glyph carries the meaning at a glance (`⏸` paused, `⏵`
/// going ahead, `⏵⏵` asking nothing at all) and downgrades to ASCII where the
/// terminal cannot draw it. The pair is deliberate: a badge with only a glyph
/// would be a symbol a reader has to learn, and one with only a word would not
/// stand out from the model and directory beside it.
fn mode_badge(
    mode: Option<atomcode_host_api::Mode>,
    caps: crate::caps::Caps,
) -> Option<(String, Style)> {
    use atomcode_host_api::Mode;
    let (glyphs, word, role) = match mode? {
        Mode::Ask => return None,
        Mode::Plan => (caps.g(crate::caps::Glyph::Pause), "plan", Role::Mode),
        Mode::AcceptEdits => (caps.g(crate::caps::Glyph::Play), "edits", Role::Mode),
        // Two glyphs, the way tuix draws it: the one mode that asks nothing is
        // louder than the one that only stops asking about edits, and a colour
        // alone would not say that on a terminal whose palette is thin.
        Mode::Auto => {
            let play = caps.g(crate::caps::Glyph::Play);
            return Some((format!("{play}{play} auto"), theme::fg(Role::Warning)));
        }
    };
    Some((format!("{glyphs} {word}"), theme::fg(role)))
}

/// What the status line says about a session running on its own.
///
/// Short on purpose — it shares a row with the model, the directory and the
/// context figure, and the long form is what `/autonomy` is for. The kind is
/// named rather than assumed (`goal` vs `loop`), because which one is running
/// is the first thing a person wants to know and the host is free to add a
/// third.
/// From here on, how much allowance is left is worth a place on the row.
///
/// Below it the figure is one nobody acts on — the work is not going to stop
/// today — and the row's space is better spent on what changes. The two steps
/// are the ones `atomcode-tuix` settled on.
const ALLOWANCE_NEAR: u8 = 80;
/// From here on it is not a warning any more.
const ALLOWANCE_SPENT: u8 = 95;

/// Whether the badge is on the row right now — the cheap form of
/// [`allowance_badge`], for callers that only need the visibility judgment
/// and would otherwise build a string every heartbeat just to ask. The row's
/// render draws through [`allowance_badge`], which keys on this exact
/// predicate, so "visible here" and "drawn there" cannot disagree.
pub(crate) fn badge_visible(
    left: &crate::moment::Allowance,
    now: crate::moment::Timestamp,
) -> bool {
    left.percent >= ALLOWANCE_NEAR && !left.resets_by.is_some_and(|by| by <= now)
}

/// What the row says about the allowance, or `None` when it says nothing.
///
/// Its own function, and pure, so the whole decision — *whether* to speak, and
/// what with — is judged without a host, a network or a frame.
///
/// `now` is the screen's clock: a countdown is what is left of it now, not what
/// was left when the host answered. Past it the window has turned over and the
/// figure is about a window that no longer exists, so the row says nothing
/// rather than "90%" of an allowance that is back to full.
pub(crate) fn allowance_badge(
    left: &crate::moment::Allowance,
    now: crate::moment::Timestamp,
) -> Option<String> {
    if !badge_visible(left, now) {
        return None;
    }
    let remaining = match left.resets_by {
        Some(by) => (by.as_millis() - now.as_millis()).div_ceil(1000),
        None => 0,
    };
    // When it comes back. The host's own clock first — "19:41" is what a person
    // can act on; failing that its countdown, the same fallback `/usage` and the
    // settings page use, so the row and the page agree about one window. A window
    // with nothing waiting says nothing about when: "comes back in 0 seconds" is
    // the opposite of what that means.
    let line = if !left.resets_at.is_empty() {
        t(Msg::AllowanceNearWithReset {
            label: &left.label,
            percent: left.percent,
            resets_at: &left.resets_at,
        })
    } else if remaining > 0 {
        t(Msg::AllowanceNearWithCountdown {
            label: &left.label,
            percent: left.percent,
            duration: &crate::text::spoken_duration(remaining),
        })
    } else {
        t(Msg::AllowanceNear {
            label: &left.label,
            percent: left.percent,
        })
    };
    Some(line.into_owned())
}

fn autonomy_badge(running: &atomcode_host_api::Running) -> String {
    let kind = if running.kind == "goal" {
        t(Msg::StatusGoal)
    } else {
        t(Msg::StatusLoop)
    };
    let rounds = match running.of {
        Some(of) => format!("{}/{of}", running.round),
        None => running.round.to_string(),
    };
    match running.paused.as_deref() {
        // Registered but not moving is the state a person would otherwise sit
        // and wait through, so it is said rather than drawn as "running".
        Some(why) => t(Msg::StatusRoundsHeld {
            kind: &kind,
            rounds: &rounds,
            why,
        })
        .into_owned(),
        None => t(Msg::StatusRounds {
            kind: &kind,
            rounds: &rounds,
        })
        .into_owned(),
    }
}

/// The cat's working animation.
///
/// One table, because both the strip and the status line draw it: the status
/// line took the cat where `{spinner} 运行中` used to be, and a second copy of
/// the frames is exactly how the two would come to disagree about what the
/// product's cat does while it works.
///
pub const WORKING_FRAMES: [&str; 4] = ["(=^·^=)", "(=^-^=)", "(=^ω^=)", "(=^-^=)"];

/// The same four phases for a terminal that cannot draw `·` or `ω`.
///
/// A **second set** rather than a rewrite, for the reason
/// [`crate::caps::SPINNER`] gives: a frame is not a string a downgrade table
/// can take apart, so a terminal that cannot draw one has to be handed a
/// different frame. What it used to be handed instead was the word `running`
/// and a spinner — that is, no cat at all — over a gap of two characters, when
/// two of the four frames are already pure ASCII.
///
/// Every frame here is the same seven columns as the one it stands in for, so
/// the row does not shift while the animation runs. `open`/`shut`/`mouth` are
/// the same three phases, not a second cat: `·` becomes `.`, `ω` becomes `o`.
pub const ASCII_WORKING_FRAMES: [&str; 4] = ["(=^.^=)", "(=^-^=)", "(=^o^=)", "(=^-^=)"];

/// The frame for this tick. The phase is the injected tick and never a clock
/// read in `render` — the same rule the strip follows (`docs/adr/0008`).
///
/// The one way to take a frame, for the reason [`crate::caps::SPINNER`] gives
/// for [`crate::caps::ASCII_SPINNER`]: a module that indexed
/// [`WORKING_FRAMES`] itself would hand a kaomoji to a terminal that has already
/// said it stays inside ASCII, and it would arrive as tofu on the one row that
/// is *all* motion.
fn working_frame(unicode: bool, tick: u64) -> &'static str {
    let frames = if unicode {
        &WORKING_FRAMES[..]
    } else {
        &ASCII_WORKING_FRAMES[..]
    };
    frames[(tick as usize) % frames.len()]
}

/// Whether the cat is on the row. `render` and `tick` both ask this, so a cat
/// that is drawn is a cat that moves.
fn cat_running(m: &Moment) -> bool {
    match m.activity {
        Activity::Working => true,
        Activity::Idle => m.goal_evaluating(),
        Activity::Stopping => false,
    }
}

/// What the status line says while a turn is in flight.
///
/// The cat, not the words: it replaced `{spinner} 运行中` wholesale on this row,
/// on every terminal. Where `·` or `ω` cannot be drawn it is still the cat, one
/// [`ASCII_WORKING_FRAMES`] frame narrower in glyphs and no narrower in columns
/// — this row is on every screen, unlike the strip, and a word where the animal
/// was says less than the animal did.
fn working_indicator(m: &Moment) -> String {
    working_frame(m.caps.unicode, m.tick).to_string()
}

/// A cat that reacts to what the agent is doing.
///
/// Its state is a *mood* folded from facts; its *phase* comes from
/// `moment.tick`. `render` stays pure — animation is an input, not a clock
/// read. See `docs/adr/0008`.
pub struct Mascot;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mood {
    #[default]
    Idle,
    Thinking,
    Happy,
    Sad,
}

/// The frames for one mood, in a set the terminal can draw.
///
/// [`Mood::Thinking`] is [`WORKING_FRAMES`] and not a second table: the status
/// line and this view draw the same animal, and two copies of its frames are
/// exactly how the two would come to disagree about what it does while it
/// works.
///
/// Every ASCII frame is seven columns — `(=^v^=)` for `▽`, `(=;o;=)` for the two
/// `；` and the `ω`. That is the width of the rich frame beside it in every mood
/// but one: `Sad` is **nine** columns rich, because `；` is a fullwidth U+FF1B at
/// two columns each. The two sets are not obliged to agree and these do not.
/// Nothing shifts, because `Sad` has one frame and never changes phase.
///
/// `Idle` is one frame too, which is why `tick` changes nothing for it and an
/// idle screen does not repaint — see [`Mascot::tick`].
fn mood_frames(mood: Mood, unicode: bool) -> &'static [&'static str] {
    match (mood, unicode) {
        (Mood::Idle, true) => &["(=^·^=)"],
        (Mood::Idle, false) => &["(=^.^=)"],
        (Mood::Thinking, true) => &WORKING_FRAMES,
        (Mood::Thinking, false) => &ASCII_WORKING_FRAMES,
        (Mood::Happy, true) => &["(=^▽^=)"],
        (Mood::Happy, false) => &["(=^v^=)"],
        (Mood::Sad, true) => &["(=；ω；=)"],
        (Mood::Sad, false) => &["(=;o;=)"],
    }
}

impl View for Mascot {
    type State = Mood;

    fn id() -> &'static str {
        "mascot"
    }

    fn absorb(mood: &mut Mood, fact: &SessionEvent) {
        *mood = match fact {
            SessionEvent::TurnStart { .. } => Mood::Thinking,
            SessionEvent::ToolResultLogged { is_error: true, .. } => Mood::Sad,
            SessionEvent::TurnEnd { error: Some(_), .. } => Mood::Sad,
            SessionEvent::TurnEnd { .. } => Mood::Happy,
            _ => *mood,
        };
    }

    fn render(mood: &Mood, vp: &Viewport<'_>) -> Vec<Line> {
        let frames = mood_frames(*mood, vp.moment.caps.unicode);
        let f = frames[(vp.moment.tick as usize) % frames.len()];
        vec![Line::styled(
            width::take_width(f, vp.rect.w as usize),
            Style::new().fg(Color::role(Role::Brand)),
        )]
    }

    fn height(_: &Mood, _: &Moment, _: u16) -> Height {
        Height::Fixed(1)
    }

    fn tick(mood: &Mood, moment: &Moment) -> Option<std::time::Duration> {
        (mood_frames(*mood, moment.caps.unicode).len() > 1)
            .then_some(std::time::Duration::from_millis(180))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Rect;
    use crate::moment::Moment;

    #[test]
    fn the_row_asks_for_frames_only_while_its_cat_runs() {
        for (activity, moves) in [
            (Activity::Idle, false),
            (Activity::Working, true),
            (Activity::Stopping, false),
        ] {
            let moment = Moment {
                activity,
                ..Moment::default()
            };
            let tick = <Status as crate::module::View>::tick(&Default::default(), &moment);
            assert_eq!(tick.is_some(), moves, "{activity:?}");
        }
    }

    #[test]
    fn summary_count_does_not_occupy_the_status_token_segment() {
        let _locale = crate::i18n::test_lock();
        let mut state = State::default();
        let moment = Moment {
            model: "deepseek-flash".into(),
            cwd: "~/project".into(),
            ctx_window: 1_000_000,
            ..Default::default()
        };
        let label = atomcode_i18n::product::t(atomcode_i18n::product::Msg::ContextSummaryCount {
            count: 1,
        });
        assert!(!draw::<Status>(&state, 160, &moment).contains(label.as_ref()));
        Status::absorb(
            &mut state,
            &SessionEvent::MessagesRewritten {
                turn: 1,
                texts: vec![],
            },
        );
        Status::absorb(
            &mut state,
            &SessionEvent::Compacted {
                turn: 1,
                through: 7,
                from: 1,
                summary: "decisions".into(),
            },
        );
        let line = draw::<Status>(&state, 160, &moment);
        assert!(!line.contains(label.as_ref()), "{line}");
        assert_eq!(line.matches("tok").count(), 1, "{line}");
        assert!(!line.contains("正在") && !line.contains("Summarizing"));
        for width in [20, 40, 80] {
            assert!(
                crate::width::str_width(&draw::<Status>(&state, width, &moment)) <= width as usize
            );
        }
    }

    crate::tui_conformance!(view Status as status_conformance);
    crate::tui_conformance!(view Mascot as mascot_conformance);

    fn draw<V: View>(state: &V::State, w: u16, moment: &Moment) -> String {
        let vp = Viewport::new(Rect::sized(w, 1), moment);
        V::render(state, &vp)
            .first()
            .map(|l| l.plain())
            .unwrap_or_default()
    }

    #[test]
    fn shell_jobs_use_only_the_free_space_at_the_right() {
        let state = State::default();
        let mut moment = Moment {
            model: "test-model".into(),
            cwd: "/projects/wide-worktree".into(),
            ctx_window: 512_000,
            ..Default::default()
        };
        let wide_idle = draw::<Status>(&state, 120, &moment);
        let narrow_idle = draw::<Status>(&state, 50, &moment);
        moment.running_shell_jobs = 1;
        let wide = draw::<Status>(&state, 120, &moment);
        let badge = t(Msg::WorkRunningStatus { count: 1 });
        assert!(wide.starts_with(&wide_idle), "{wide:?}");
        assert!(wide.ends_with(&format!("{badge} ")), "{wide:?}");
        assert_eq!(width::str_width(&wide), 120);
        assert_eq!(draw::<Status>(&state, 50, &moment), narrow_idle);

        moment.running_shell_jobs = 0;
        assert_eq!(draw::<Status>(&state, 120, &moment), wide_idle);
    }

    /// The recovery tip has its own row above the composer.
    #[test]
    fn the_model_slot_reports_unconfigured_without_repeating_the_tip() {
        let why =
            "还没有可用的 provider——在 atomcode 终端里用 /login 登录，或用 /provider 添加一个";
        let unready = Moment {
            cwd: "~/work/project".into(),
            unready: Some(why.into()),
            ..Moment::default()
        };
        let row = draw::<Status>(&State::default(), 160, &unready);
        assert!(!row.contains(why), "{row}");
        let not_configured =
            crate::i18n::product::t(crate::i18n::product::Msg::StatusModelNotConfigured)
                .into_owned();
        assert!(row.contains(&not_configured), "{row}");
        assert!(
            !row.contains("atomcode │"),
            "no name standing in for a model: {row}"
        );

        let ready = Moment {
            cwd: "~/work/project".into(),
            model: "glm-5".into(),
            ..Moment::default()
        };
        let row = draw::<Status>(&State::default(), 160, &ready);
        assert!(!row.contains("provider"), "{row}");
        assert!(!row.contains(&not_configured), "{row}");
    }

    /// A line that starts with `!` says on the row what it is: the bare `!` that
    /// it is shell mode, a command after it that Enter runs it. Anything else,
    /// nothing — and never over a password.
    #[test]
    fn a_leading_bang_is_said_on_the_row() {
        use crate::i18n::product::{t as pt, Msg as PMsg};
        let armed = pt(PMsg::ShellModeHint).into_owned();
        let runs = pt(PMsg::BashInputHint).into_owned();
        let with = |input: &str| Moment {
            cwd: "~/work/project".into(),
            model: "glm-5".into(),
            input: input.into(),
            ..Moment::default()
        };
        let row = draw::<Status>(&State::default(), 160, &with("!"));
        assert!(row.contains(&armed) && !row.contains(&runs), "{row}");
        let row = draw::<Status>(&State::default(), 160, &with("!git status"));
        assert!(row.contains(&runs) && !row.contains(&armed), "{row}");
        for plain in ["", "git status", " !git status"] {
            let row = draw::<Status>(&State::default(), 160, &with(plain));
            assert!(
                !row.contains(&armed) && !row.contains(&runs),
                "{plain:?}: {row}"
            );
        }
    }

    /// A newer build is a nudge: said at the end where there is room, and never
    /// at the cost of the model or the directory on a narrow row.
    #[test]
    fn a_newer_build_is_said_only_in_the_room_left_over() {
        let hint = "↑ v9.9.9 可用 · 使用 /upgrade 升级";
        let moment = Moment {
            cwd: "~/work/project".into(),
            model: "glm-5".into(),
            update: Some(hint.into()),
            ..Moment::default()
        };
        let wide = draw::<Status>(&State::default(), 160, &moment);
        assert!(wide.contains(hint), "{wide}");
        let narrow = draw::<Status>(&State::default(), 40, &moment);
        assert!(!narrow.contains("v9.9.9"), "{narrow}");
        assert!(narrow.contains("glm-5"), "the model stays: {narrow}");
    }

    /// Where the pointer is, is not the row's to say (2026-09-30, the user's
    /// call): handing it back is said once, on the tip row, and fades.
    #[test]
    fn a_mouse_handed_back_leaves_the_row_alone() {
        let moment = |back: bool| Moment {
            cwd: "~/work/project".into(),
            model: "glm-5".into(),
            mouse_handed_back: back,
            ..Moment::default()
        };
        assert_eq!(
            draw::<Status>(&State::default(), 120, &moment(true)),
            draw::<Status>(&State::default(), 120, &moment(false))
        );
    }

    /// Background sessions add nothing to the row, running or waiting: the row
    /// is this conversation's, and the tip row and the panel say the rest.
    #[test]
    fn background_sessions_leave_the_row_alone() {
        use crate::bg::{BgView, Group, Session};
        let session = |id: &str, group: Group, waiting: bool| Session {
            id: id.into(),
            title: id.into(),
            group,
            last: None,
            waiting,
            failed: false,
            origin: None,
            stats: None,
        };
        let with = |sessions: Vec<Session>| Moment {
            cwd: "~/w".into(),
            bg: BgView::new(sessions),
            ..Default::default()
        };
        let none = draw::<Status>(&State::default(), 120, &with(Vec::new()));
        let busy = draw::<Status>(
            &State::default(),
            120,
            &with(vec![
                session("a", Group::Working, false),
                session("b", Group::NeedsInput, true),
            ]),
        );
        assert_eq!(none, busy);
    }

    /// The allowance is only spoken about once it is close to spent.
    ///
    /// The whole point is that it is silent the rest of the time: a row that
    /// always carried the figure would be one more thing to read past, and it
    /// would stop meaning anything when it mattered.
    #[test]
    fn the_allowance_is_only_said_once_it_is_worth_saying() {
        let now = crate::moment::Timestamp::millis(0);
        let left = |percent, resets_at: &str| crate::moment::Allowance {
            label: "当前窗口结束即重置额度（每 5 小时一个窗口）".into(),
            percent,
            resets_at: resets_at.into(),
            resets_by: None,
        };
        assert_eq!(
            allowance_badge(&left(0, ""), now),
            None,
            "fresh: nothing to say"
        );
        assert_eq!(
            allowance_badge(&left(ALLOWANCE_NEAR - 1, ""), now),
            None,
            "one short of the step is still nothing to say"
        );

        let near = allowance_badge(&left(ALLOWANCE_NEAR, ""), now).expect("at the step it speaks");
        assert!(near.contains("80"), "it says how much: {near}");
        assert_eq!(near, "额度已用 80%", "window explanations stay in /usage");

        // With a reset to report it says when it comes back; without one it must
        // not, or it reads as "back in 0 seconds".
        let waiting = allowance_badge(&left(90, "19:41"), now).expect("speaks");
        assert!(
            waiting.contains("90") && waiting.contains("19:41"),
            "it adds when the window comes back: {waiting}"
        );

        // A host that reports the countdown and no clock still gets a "when":
        // the same fallback `/usage` and the settings page use.
        let counted = allowance_badge(
            &crate::moment::Allowance {
                label: "5 小时".into(),
                percent: 90,
                resets_at: String::new(),
                resets_by: Some(crate::moment::Timestamp::millis(3_600_000)),
            },
            now,
        )
        .expect("speaks");
        assert!(counted.contains("90"), "{counted}");
        assert!(
            Some(counted) != allowance_badge(&left(90, ""), now),
            "a countdown is still something to say about when"
        );

        // The boundary: the instant the window turns over the figure is about
        // a window that no longer exists, so the row says nothing — exactly
        // `resets_by == now`, not just past it.
        let boundary = crate::moment::Allowance {
            label: "5 小时".into(),
            percent: 90,
            resets_at: String::new(),
            resets_by: Some(crate::moment::Timestamp::millis(3_600_000)),
        };
        let at_the_instant = crate::moment::Timestamp::millis(3_600_000);
        assert_eq!(
            allowance_badge(&boundary, at_the_instant),
            None,
            "resets_by == now is a window already gone"
        );
        let one_milli_left = crate::moment::Timestamp::millis(3_599_999);
        assert!(
            allowance_badge(&boundary, one_milli_left).is_some(),
            "one milli before the boundary the badge is still on the row"
        );

        // Spent is still said — it is the one figure that changes what happens
        // next. The colour is the row's business; the words are the same.
        assert_eq!(
            allowance_badge(&left(100, "01:45"), now).as_deref(),
            Some("额度已用 100% · 01:45 重置")
        );
        let moment = Moment {
            model: "deepseek-flash".into(),
            cwd: "~/work/demo".into(),
            allowance: Some(left(100, "01:45")),
            ..Moment::default()
        };
        let row = draw::<Status>(&State::default(), 100, &moment);
        assert!(
            row.contains("deepseek-flash") && row.contains("demo") && row.contains("01:45"),
            "quota must leave room for the model and directory: {row}"
        );
        assert!(
            !row.contains("滚动窗口") && !row.contains("窗口结束"),
            "{row}"
        );
    }

    /// The cheap visibility judgment and the badge it feeds must agree on
    /// every input: the heartbeat asks `badge_visible`, the draw asks
    /// `allowance_badge` — if the two ever disagreed, the row would say
    /// "nothing to see" while drawing a badge, or the other way round.
    #[test]
    fn badge_visible_and_allowance_badge_never_disagree() {
        let now = crate::moment::Timestamp::millis(0);
        let left = |percent, resets_at: &str| crate::moment::Allowance {
            label: "当前窗口结束即重置额度（每 5 小时一个窗口）".into(),
            percent,
            resets_at: resets_at.into(),
            resets_by: None,
        };
        for percent in [0, 1, ALLOWANCE_NEAR - 1, ALLOWANCE_NEAR, 50, 99, 100] {
            for resets_at in ["", "17:51"] {
                let allowance = left(percent, resets_at);
                assert_eq!(
                    badge_visible(&allowance, now),
                    allowance_badge(&allowance, now).is_some(),
                    "visibility judgment and drawn badge must agree at {percent}% / {resets_at}"
                );
            }
        }
    }

    /// A countdown is counted from when the host said it, not frozen at it: the
    /// figure is fetched at turn end and then sits on an idle screen for hours.
    /// Past the reset the window it describes is gone, and so is the badge.
    #[test]
    fn the_countdown_runs_down_while_the_screen_sits_idle() {
        use crate::moment::Timestamp;
        use atomcode_host_api::UsageWindow;
        let window = UsageWindow {
            label: "5 小时".into(),
            exhausted: false,
            resets_at: String::new(),
            resets_in_seconds: 3 * 3600,
            window_seconds: 0,
            used_percent: Some(90),
            calls_used: None,
            call_limit: None,
        };
        let answered = Timestamp::millis(10_000);
        let left = crate::moment::Allowance::nearest(&[window], answered).unwrap();

        let fresh = allowance_badge(&left, answered).expect("speaks");
        let later = allowance_badge(&left, Timestamp::millis(10_000 + 2 * 3_600_000))
            .expect("still speaks an hour before the reset");
        assert_ne!(fresh, later, "two hours on, it does not say the same thing");
        assert!(
            later.contains(&crate::text::spoken_duration(3600)),
            "{later}"
        );

        assert_eq!(
            allowance_badge(&left, Timestamp::millis(10_000 + 3 * 3_600_000)),
            None,
            "the window has turned over: its 90% is no longer true"
        );
    }

    /// Which window the "out of quota" line names, and that a window nobody put
    /// a number on is not one: saying it was would send somebody looking for a
    /// wall they have not hit.
    #[test]
    fn the_window_that_is_spent_is_the_one_that_reports_it() {
        use atomcode_host_api::UsageWindow;
        let window = |label: &str, exhausted: bool, percent: Option<u8>| UsageWindow {
            label: label.into(),
            exhausted,
            resets_at: String::new(),
            resets_in_seconds: 60,
            window_seconds: 0,
            used_percent: percent,
            calls_used: None,
            call_limit: None,
        };
        let spent = |w: Option<&UsageWindow>| w.map(|w| w.label.clone());

        assert_eq!(
            spent(crate::moment::Allowance::exhausted(&[window(
                "5 小时",
                false,
                Some(99)
            )])),
            None,
            "one short of spent is not spent"
        );
        // The flag is the host's own word for it, and it counts even when the
        // percentage is missing.
        assert_eq!(
            spent(crate::moment::Allowance::exhausted(&[window(
                "每周", true, None
            )])),
            Some("每周".into())
        );
        assert_eq!(
            spent(crate::moment::Allowance::exhausted(&[window(
                "5 小时",
                false,
                Some(100)
            )])),
            Some("5 小时".into()),
            "a host that reports 100% without flagging it has still run out"
        );
        // Two of them: the one deeper into its window is the one that matters.
        assert_eq!(
            spent(crate::moment::Allowance::exhausted(&[
                window("每周", true, Some(0)),
                window("5 小时", true, Some(100)),
            ])),
            Some("5 小时".into())
        );
        assert_eq!(
            spent(crate::moment::Allowance::exhausted(&[window(
                "每日", false, None
            )])),
            None,
            "no flag, no number: nothing to say"
        );
    }

    /// Which of several windows the row talks about: the one that will stop the
    /// work first.
    #[test]
    fn the_window_nearest_its_limit_is_the_one_reported() {
        use atomcode_host_api::UsageWindow;
        let window = |label: &str, percent: Option<u8>| UsageWindow {
            label: label.into(),
            exhausted: false,
            resets_at: String::new(),
            resets_in_seconds: 60,
            window_seconds: 0,
            used_percent: percent,
            calls_used: None,
            call_limit: None,
        };
        let nearest = crate::moment::Allowance::nearest(
            &[
                window("每周", Some(20)),
                window("5 小时", Some(91)),
                window("每日", Some(45)),
            ],
            crate::moment::Timestamp::default(),
        )
        .expect("one of them is nearest");
        assert_eq!(nearest.label, "5 小时");
        assert_eq!(nearest.percent, 91);

        // A window the host could not put a number on is skipped, not counted
        // as zero: "0% used" nobody said is an invented answer.
        let unknown = crate::moment::Allowance::nearest(
            &[window("每周", None)],
            crate::moment::Timestamp::default(),
        );
        assert_eq!(unknown, None);
        assert_eq!(
            crate::moment::Allowance::nearest(&[], crate::moment::Timestamp::default()),
            None
        );
    }

    /// Every mode but the default says which one it is, and the default says
    /// nothing.
    ///
    /// Both halves are the criterion, for the reason the autonomy badge's is:
    /// `ask` is where a session starts, so a badge for it would be permanent
    /// chrome on every screen and would stop meaning "somebody changed
    /// something". The three that *are* changes each have to be told apart —
    /// and the two glyphs' distinction (one play for edits, two for auto) is
    /// part of it, because a palette-shy terminal would otherwise see one word
    /// each and no difference in weight.
    #[test]
    fn the_mode_badge_names_every_mode_but_the_default() {
        let st = State::default();
        let caps = crate::caps::Caps::default();
        let mut m = Moment::default();

        // A host that has not said, and one that said `ask`: the same drawing,
        // and the state is the one thing that tells them apart.
        assert_eq!(m.mode, None, "nothing has been reported yet");
        let unknown = draw::<Status>(&st, 80, &m);
        assert!(!unknown.contains("ask"), "a mode was invented: {unknown:?}");

        m.mode = Some(atomcode_host_api::Mode::Ask);
        let plain = draw::<Status>(&st, 80, &m);
        assert!(!plain.contains("ask"), "the default is drawn: {plain:?}");

        m.mode = Some(atomcode_host_api::Mode::Plan);
        let plan = draw::<Status>(&st, 80, &m);
        assert!(plan.contains("plan"), "{plan:?}");
        assert!(plan.contains(caps.g(crate::caps::Glyph::Pause)), "{plan:?}");

        m.mode = Some(atomcode_host_api::Mode::AcceptEdits);
        let edits = draw::<Status>(&st, 80, &m);
        assert!(edits.contains("edits"), "{edits:?}");
        assert!(
            !edits.contains("accept"),
            "the /mode word, not another: {edits:?}"
        );

        m.mode = Some(atomcode_host_api::Mode::Auto);
        let auto = draw::<Status>(&st, 80, &m);
        assert!(auto.contains("auto"), "{auto:?}");
        // Two glyphs, and the one mode that asks nothing is the loud one.
        let play = caps.g(crate::caps::Glyph::Play);
        assert!(
            auto.contains(&format!("{play}{play} auto")),
            "auto is not drawn louder than accept-edits: {auto:?}"
        );
    }

    /// Without a directory warning the mode stays ahead of the other fields.
    #[test]
    fn the_mode_badge_leads_the_row() {
        let caps = crate::caps::Caps::default();
        let st = State {
            model: "glm-5".into(),
            ..Default::default()
        };
        let m = Moment {
            mode: Some(atomcode_host_api::Mode::Plan),
            model: "glm-5".into(),
            cwd: "~/w".into(),
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(80, 1), &m))[0].plain();
        let badge = line.find("plan").expect("the badge is drawn");
        let model = line.find("glm-5").expect("the model is drawn");
        assert!(
            badge < model,
            "the mode badge is behind the model: {line:?}"
        );
        // At the very head of the row: what precedes it is only the glyph it
        // opens with, so nothing — a member prefix, a separator — can get in
        // front of it.
        let head = line.trim_start();
        assert!(
            head.starts_with(&format!("{} plan", caps.g(crate::caps::Glyph::Pause))),
            "the row does not open with the badge: {line:?}"
        );
    }

    /// The badge survives a terminal that cannot draw the glyphs, which is the
    /// half a picture-only badge would lose.
    #[test]
    fn the_mode_badge_still_reads_on_an_ascii_terminal() {
        let st = State::default();
        let mut m = Moment {
            mode: Some(atomcode_host_api::Mode::Auto),
            ..Default::default()
        };
        m.caps = crate::caps::Caps::plain();
        let line = Status::render(&st, &Viewport::new(Rect::sized(80, 1), &m))[0].plain();
        assert!(line.contains("auto"), "{line:?}");
        assert!(
            line.is_ascii(),
            "an ASCII terminal got a glyph it cannot draw: {line:?}"
        );
    }

    /// A goal is judged between turns, when the agent itself is idle (#923): the
    /// cat keeps going until the verdict, and rests while there is only a wait.
    #[test]
    fn the_cat_stays_while_a_goal_is_being_evaluated() {
        use atomcode_host_api::GoalStage;
        let goal = atomcode_host_api::Running {
            usage: None,
            recovering: true,
            waiting_for_quota: false,
            retry_in_secs: Some(0),
            goal_stage: Some(GoalStage::Evaluating),
            goal_detail: None,
            kind: "goal".into(),
            what: "测试全绿".into(),
            round: 1,
            of: None,
            elapsed_secs: 90,
            paused: None,
        };
        let cat = |activity: Activity, goal: &atomcode_host_api::Running, tick: u64| {
            let mut m = Moment::default().at_tick(tick);
            m.caps.unicode = true;
            m.activity = activity;
            m.autonomy = Some(goal.clone());
            let line = draw::<Status>(&State::default(), 80, &m);
            WORKING_FRAMES.iter().position(|cat| line.contains(cat))
        };
        assert_eq!(cat(Activity::Idle, &goal, 0), Some(0));
        assert_eq!(cat(Activity::Idle, &goal, 2), Some(2), "it does not move");
        assert_eq!(cat(Activity::Stopping, &goal, 0), None);

        let mut waiting = goal.clone();
        waiting.retry_in_secs = Some(30);
        assert_eq!(cat(Activity::Idle, &waiting, 0), None);
        let mut quota = goal.clone();
        quota.waiting_for_quota = true;
        assert_eq!(cat(Activity::Idle, &quota, 0), None);
        let mut ended = goal;
        ended.recovering = false;
        ended.goal_stage = Some(GoalStage::Paused);
        assert_eq!(cat(Activity::Idle, &ended, 0), None);
    }

    /// Goal state moved to the composer's upper-right badge; it must not keep
    /// consuming footer room as a second, more verbose copy. `/loop` has no
    /// composer badge and therefore keeps its existing footer report.
    #[test]
    fn goal_leaves_the_footer_while_loop_still_reports_there() {
        let st = State::default();
        let mut m = Moment::default();

        let idle = draw::<Status>(&st, 80, &m);
        assert!(!idle.contains("轮"), "nothing is running: {idle:?}");

        m.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "把量化器搬到 NPU".into(),
            round: 4,
            of: Some(12),
            elapsed_secs: 930,
            paused: None,
        });
        let running = draw::<Status>(&st, 80, &m);
        assert!(
            !running.contains("目标"),
            "goal leaked into footer: {running:?}"
        );
        assert!(!running.contains("4/12"), "goal rounds leaked: {running:?}");

        // Registered but not running is the state somebody would otherwise sit
        // and wait through, so it is said.
        m.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "loop".into(),
            what: "跑测试".into(),
            round: 2,
            of: None,
            elapsed_secs: 5,
            paused: Some("等审批".into()),
        });
        let paused = draw::<Status>(&st, 80, &m);
        assert!(paused.contains("循环"), "{paused:?}");
        assert!(
            paused.contains("等审批"),
            "why it is not moving: {paused:?}"
        );
    }

    /// The thinking level rides on the model, as `model [high]` — tuix's shape.
    ///
    /// Both halves are the criterion. A level is *how this model is driven*, so
    /// it belongs against the model rather than as a field of its own; and a
    /// session with no opinion must draw nothing rather than invent a level,
    /// because "the endpoint's default stands" is not `medium`.
    #[test]
    fn the_thinking_level_sits_on_the_model_and_only_when_there_is_one() {
        let st = State {
            model: "glm-5".into(),
            ..Default::default()
        };
        let mut m = Moment {
            model: "glm-5".into(),
            cwd: "~/w".into(),
            ..Default::default()
        };

        // No opinion: nothing is appended, and nothing is invented either.
        let plain = draw::<Status>(&st, 80, &m);
        assert!(plain.contains("glm-5"), "{plain:?}");
        assert!(!plain.contains('['), "a level was invented: {plain:?}");

        m.effort = Some(atomcode_kernel::provider::ReasoningEffort::High);
        let with = draw::<Status>(&st, 80, &m);
        assert!(with.contains("glm-5 [high]"), "{with:?}");
        // Immediately after the model, not adrift at the end of the row.
        let model = with.find("glm-5").expect("the model");
        let level = with.find("[high]").expect("the level");
        let cwd = with.find("~/w").expect("the directory");
        assert!(
            model < level && level < cwd,
            "the level is not against the model: {with:?}"
        );
    }

    #[test]
    fn the_context_gauge_tracks_the_latest_request_not_a_session_peak() {
        use atomcode_kernel::stream::TokenUsage;
        // The gauge answers "how full is the window NOW", so it follows the latest
        // request. When compaction cuts the history, the next request is smaller and
        // the gauge must DROP — a session-wide max would stay pinned at the old peak
        // (a stale, misleading over-100% red long after the context came back down).
        let usage = |prompt| SessionEvent::Usage {
            turn: 1,
            round: 1,
            usage: TokenUsage {
                prompt,
                completion: 10,
                cached: 0,
            },
        };
        let mut st = State::default();
        Status::absorb(&mut st, &usage(300_000)); // spiked near/over the window
        Status::absorb(&mut st, &usage(40_000)); // …then compaction shrank it
        assert_eq!(
            st.prompt_tokens, 40_000,
            "the gauge follows the latest request, it does not stay at the peak"
        );
    }

    /// The cache rate is the session's, as tuix shows it: a background review's
    /// cold first request must not drag the footer down to its own 0%.
    #[test]
    fn the_cache_rate_is_the_sessions_not_the_last_requests() {
        use atomcode_kernel::stream::TokenUsage;
        let usage = |prompt, cached| SessionEvent::Usage {
            turn: 1,
            round: 1,
            usage: TokenUsage {
                prompt,
                completion: 10,
                cached,
            },
        };
        let mut st = State::default();
        Status::absorb(&mut st, &usage(10_000, 9_000));
        Status::absorb(&mut st, &usage(10_000, 0)); // a cold request
        let m = Moment {
            ctx_window: 1_000_000,
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(line.contains("缓存 45%"), "{line:?}");
    }

    /// A compaction is not a request, so the row cannot wait for one to report
    /// the drop: it stands on what the host says is left until a reading lands.
    #[test]
    fn the_context_gauge_drops_at_the_fold_rather_than_a_request_later() {
        use atomcode_kernel::stream::TokenUsage;
        let mut st = State {
            prompt_tokens: 700_000,
            ..Default::default()
        };
        let mut m = Moment {
            ctx_window: 1_000_000,
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(line.contains("700.0K/1M tok (70%)"), "{line:?}");

        m.ctx_left = Some(140_000);
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(line.contains("140.0K/1M tok (14%)"), "{line:?}");

        // The next request is the authority on its own prompt, so it retires the
        // estimate rather than being blended with it — the clear `Host` makes on
        // the same fact (see `host::tests::a_requests_report_retires_the_fold`).
        Status::absorb(
            &mut st,
            &SessionEvent::Usage {
                turn: 1,
                round: 2,
                usage: TokenUsage {
                    prompt: 150_000,
                    completion: 10,
                    cached: 0,
                },
            },
        );
        m.context_was_read();
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(line.contains("150.0K/1M tok (15%)"), "{line:?}");
    }

    /// Some gateways send the usage report with the prompt left at zero. That is
    /// not an empty context.
    #[test]
    fn a_report_without_a_prompt_leaves_the_gauge_standing() {
        use atomcode_kernel::stream::TokenUsage;
        let mut st = State::default();
        for prompt in [32_000, 0] {
            Status::absorb(
                &mut st,
                &SessionEvent::Usage {
                    turn: 1,
                    round: 1,
                    usage: TokenUsage {
                        prompt,
                        completion: 10,
                        cached: 0,
                    },
                },
            );
        }
        let m = Moment {
            ctx_window: 128_000,
            ..Default::default()
        };
        let row =
            |st: &State| Status::render(st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(row(&st).contains("32.0K/128K tok (25%)"), "{:?}", row(&st));

        // Never reported at all: empty before the first answer, unknown after.
        let mut st = State::default();
        assert!(row(&st).contains("0/128K tok (0%)"), "{:?}", row(&st));
        Status::absorb(
            &mut st,
            &SessionEvent::AssistantMessage {
                turn: 1,
                round: 1,
                text: "done".into(),
                reasoning: String::new(),
                tool_calls: vec![],
                reasoning_blocks: vec![],
                meta: None,
            },
        );
        assert!(!row(&st).contains("tok"), "{:?}", row(&st));
    }

    #[test]
    fn the_line_says_what_model_and_where() {
        let mut st = State::default();
        Status::absorb(
            &mut st,
            &SessionEvent::RequestHeader {
                turn: 1,
                round: 1,
                model: "mimo-v2.5".into(),
                reason: atomcode_harness::session::HeaderReason::Append,
            },
        );
        let m = Moment {
            cwd: "~/project/atomcode".into(),
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(70, 1), &m))[0].plain();
        assert!(line.contains("mimo-v2.5"), "{line:?}");
        assert!(line.contains("~/project/atomcode"), "{line:?}");
    }

    #[test]
    fn a_counter_reading_zero_is_left_out() {
        // A zero is noise pretending to be information.
        let line = Status::render(
            &State::default(),
            &Viewport::new(Rect::sized(70, 1), &Moment::default()),
        )[0]
        .plain();
        assert!(!line.contains("tok"), "{line:?}");
    }

    /// A small count is a count, not a rounding of itself to nothing. `14`
    /// tokens is what a one-line exchange costs, and the line used to render it
    /// as `0K tok` — a zero it had just decided not to print.
    #[test]
    fn a_small_count_is_not_rounded_away_to_zero() {
        let st = State {
            prompt_tokens: 14,
            ..Default::default()
        };
        let line =
            Status::render(&st, &Viewport::new(Rect::sized(70, 1), &Moment::default()))[0].plain();
        assert!(line.contains("14 tok"), "{line:?}");

        // And a large one is thousands, the same way the end of a turn says it.
        let st = State {
            prompt_tokens: 123_456,
            ..Default::default()
        };
        let line =
            Status::render(&st, &Viewport::new(Rect::sized(70, 1), &Moment::default()))[0].plain();
        assert!(line.contains("123.5K tok"), "{line:?}");
    }

    #[test]
    fn it_is_a_dim_line_rather_than_a_bar_across_the_screen() {
        // tuix dims this and lets it end where its text ends. A reverse-video
        // bar filling the width is what an editor does; a coding agent's screen
        // belongs to the conversation.
        let m = Moment {
            cwd: "/tmp".into(),
            ..Default::default()
        };
        let rendered = Status::render(&State::default(), &Viewport::new(Rect::sized(70, 1), &m));
        assert!(
            rendered[0].width() < 70,
            "it must not fill the width: {:?}",
            rendered[0].plain()
        );
        assert!(
            rendered[0].spans.iter().all(|s| s.style.bg.is_none()),
            "and it must not paint a background"
        );
    }

    #[test]
    fn a_turn_in_progress_shows_here_now_that_the_composer_has_no_hint() {
        let busy = Moment::default().working();
        let line =
            Status::render(&State::default(), &Viewport::new(Rect::sized(70, 1), &busy))[0].plain();
        assert!(line.contains(WORKING_FRAMES[0]), "{line:?}");
        assert!(
            !line.contains("运行中"),
            "the words were replaced, not added to: {line:?}"
        );
    }

    #[test]
    fn the_cat_animates_here_and_stays_the_cat_without_unicode() {
        let at = |tick: u64| {
            let m = Moment::default().working().at_tick(tick);
            Status::render(&State::default(), &Viewport::new(Rect::sized(70, 1), &m))[0].plain()
        };
        assert_ne!(at(0), at(1), "it really moves on this row too");
        assert_eq!(
            at(0),
            at(WORKING_FRAMES.len() as u64),
            "and it loops rather than running off the end of the table"
        );
        // The row is on every screen, so a terminal that has said it cannot draw
        // `·`/`ω` still gets the animal — a different frame, not a different
        // thing. It used to be handed `running` and a spinner here, which is to
        // say no cat at all, over a gap of two characters, when two of the four
        // frames were already pure ASCII.
        let bare = Moment {
            caps: crate::caps::Caps {
                unicode: false,
                ..crate::caps::Caps::default()
            },
            ..Moment::default()
        }
        .working();
        let plain_at = |tick: u64| {
            let m = bare.clone().at_tick(tick);
            Status::render(&State::default(), &Viewport::new(Rect::sized(70, 1), &m))[0].plain()
        };
        let plain = plain_at(0);
        assert!(
            plain.contains(ASCII_WORKING_FRAMES[0]),
            "the cat, drawn in a set this terminal can draw: {plain:?}"
        );
        assert!(
            plain.is_ascii(),
            "nothing on this row it cannot draw: {plain:?}"
        );
        assert!(
            !plain.contains("运行中") && !plain.to_lowercase().contains("running"),
            "the words were replaced, not added to: {plain:?}"
        );
        // The same four phases, in the same order: an ASCII terminal sees the
        // cat blink and open its mouth, not a frozen picture of it.
        for tick in 0..ASCII_WORKING_FRAMES.len() as u64 {
            assert!(
                plain_at(tick).contains(ASCII_WORKING_FRAMES[tick as usize]),
                "phase {tick} did not reach the row: {:?}",
                plain_at(tick)
            );
        }
        // And it costs no columns, so the row beside it does not move as the
        // animation runs.
        for tick in 0..ASCII_WORKING_FRAMES.len() as u64 {
            assert_eq!(
                width::str_width(ASCII_WORKING_FRAMES[tick as usize]),
                width::str_width(WORKING_FRAMES[tick as usize]),
                "phase {tick} is a different width than the frame it stands in for"
            );
        }
    }

    /// While the `再按 Ctrl+C 退出` hint is up it takes the whole status row,
    /// left-aligned — the same footer `atomcode-tuix` and Claude Code put their
    /// exit prompt in. The model/cwd/usage step aside for the two seconds it shows.
    #[test]
    fn a_live_exit_hint_takes_the_status_row() {
        let st = State {
            model: "glm5.3-flash-pro".into(),
            ..Default::default()
        };
        let mut m = Moment {
            model: "glm5.3-flash-pro".into(),
            ..Default::default()
        };
        m.now = crate::moment::Timestamp::millis(0);
        m.notice = Some(
            crate::moment::Notice::for_ms(
                "再按 Ctrl+C 退出",
                false,
                crate::moment::Timestamp::millis(0),
                crate::moment::QUIT_HINT_MS,
            )
            .below(),
        );
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(
            line.trim_start().starts_with("再按 Ctrl+C 退出"),
            "{line:?}"
        );
        assert!(
            !line.contains("glm5.3-flash-pro"),
            "the model steps aside while the hint shows: {line:?}"
        );
    }

    /// Once the hint's two seconds are up the status row is itself again — the
    /// model comes back, the hint is gone.
    #[test]
    fn an_expired_exit_hint_leaves_the_status_row_alone() {
        let st = State {
            model: "glm5.3-flash-pro".into(),
            ..Default::default()
        };
        let m = Moment {
            now: crate::moment::Timestamp::millis(crate::moment::QUIT_HINT_MS),
            notice: Some(
                crate::moment::Notice::for_ms(
                    "再按 Ctrl+C 退出",
                    false,
                    crate::moment::Timestamp::millis(0),
                    crate::moment::QUIT_HINT_MS,
                )
                .below(),
            ),
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(
            line.contains("glm5.3-flash-pro"),
            "the row is itself again: {line:?}"
        );
        assert!(!line.contains("再按"), "the hint is gone: {line:?}");
    }

    /// Before the first turn the folded model is empty, so the footer names the
    /// model from the description (what the welcome shows) rather than falling
    /// back to the brand `atomcode`.
    #[test]
    fn a_fresh_session_names_the_real_model_not_the_brand() {
        let m = Moment {
            model: "glm5.3-flash-pro".into(),
            ..Default::default()
        };
        // `State::default()` has no folded model yet — the pre-first-turn case.
        let line =
            Status::render(&State::default(), &Viewport::new(Rect::sized(80, 1), &m))[0].plain();
        assert!(line.contains("glm5.3-flash-pro"), "{line:?}");
        assert!(
            !line.contains("atomcode"),
            "the brand is only the last resort: {line:?}"
        );
    }

    /// Switching the model moves the footer at once, not a turn later.
    ///
    /// The folded name (`state.model`) is what the *last* request ran on; the
    /// description (`moment.model`) is what the session is configured to now,
    /// and a switch moves it immediately. The row must follow the description,
    /// or it sits a model behind after a switch — and stays there when the next
    /// turn errors (a bad key, say) before a fresh request header ever goes out.
    #[test]
    fn a_switched_model_shows_at_once_even_before_the_next_request() {
        // A prior turn ran on grok, so the folded name is set…
        let st = State {
            model: "grok-4.6".into(),
            ..Default::default()
        };
        // …then the person switched to deepseek: the description moved, but no
        // request has gone out on it yet (the folded name is still grok).
        let m = Moment {
            model: "AtomGit-deepseek-flash".into(),
            cwd: "~/w".into(),
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(
            line.contains("AtomGit-deepseek-flash"),
            "the row must follow the switch at once: {line:?}"
        );
        assert!(
            !line.contains("grok-4.6"),
            "the stale folded model must not shadow the switch: {line:?}"
        );
    }

    /// Which account is answering, said only where the bare name cannot tell two
    /// of them apart: two accounts configured with the same wire model name
    /// read `AtomGit/deepseek-flash`, and a name only one account has reads
    /// `glm5.3-flash-pro`. The prefix is the account's drawn label, in front of
    /// the name, the way the model picker qualifies it.
    #[test]
    fn the_provider_is_named_only_where_the_model_name_alone_is_ambiguous() {
        use crate::providers::{AccountRow, ModelRow, ProvidersView};

        let account = |id: &str| AccountRow {
            id: id.into(),
            label: id.into(),
            protocol: "OpenAI".into(),
            endpoint: String::new(),
            models: 1,
            has_key: true,
            managed: false,
            configured: true,
        };
        // `id` is the selection, `wire` what goes on the wire — an alias row
        // differs, which is the whole reason the two are separate fields.
        let row = |id: &str, account: &str, wire: &str, current: bool| ModelRow {
            id: id.into(),
            account: account.into(),
            model: wire.into(),
            window: 128_000,
            max_tokens: None,
            vision: None,
            effort: None,
            levels: Vec::new(),
            current,
            managed: false,
            alias: None,
            desc: None,
            alias_en: None,
            desc_en: None,
        };

        let moment_of = |model: &str, providers: ProvidersView| Moment {
            model: model.into(),
            providers,
            ..Moment::default()
        };
        // The file's own mark is on AtomGit's row in every case below: it says
        // what the next session starts on, and must not be what is named.
        let file = ProvidersView::new(
            vec![account("AtomGit"), account("TaoToken")],
            vec![
                row("atomgit/ds", "AtomGit", "deepseek-flash", true),
                row("taotoken/ds", "TaoToken", "deepseek-flash", false),
            ],
            Vec::new(),
            Vec::new(),
        );
        let shared = file.with_current(Some("atomgit/ds"));

        // Two accounts, one name: the bare name cannot say which is live.
        let line = draw::<Status>(
            &State::default(),
            120,
            &moment_of("deepseek-flash", shared.clone()),
        );
        assert!(line.contains("AtomGit/deepseek-flash"), "{line:?}");

        // The same name with the *other* account on: the label follows the
        // session, not the file's mark or the first row that happens to match.
        let other = file.with_current(Some("taotoken/ds"));
        let line = draw::<Status>(&State::default(), 120, &moment_of("deepseek-flash", other));
        assert!(line.contains("TaoToken/deepseek-flash"), "{line:?}");

        // Only the wire name known — a session resumed, or switched from
        // somewhere this screen did not see: it cannot pick one of the two, so
        // the file's mark stays up for the picker, and the line names no
        // account rather than the one the file happens to start on.
        for unresolved in [file.with_current(Some("deepseek-flash")), file.clone()] {
            let line = draw::<Status>(
                &State::default(),
                120,
                &moment_of("deepseek-flash", unresolved),
            );
            assert!(line.contains("deepseek-flash"), "{line:?}");
            assert!(!line.contains("/deepseek-flash"), "{line:?}");
        }

        // A name only one account has says nothing: the prefix would be noise
        // on the common single-account case.
        let unique = ProvidersView::new(
            vec![account("AtomGit")],
            vec![row("atomgit/glm", "AtomGit", "glm5.3-flash-pro", true)],
            Vec::new(),
            Vec::new(),
        )
        .with_current(Some("glm5.3-flash-pro"));
        let line = draw::<Status>(
            &State::default(),
            120,
            &moment_of("glm5.3-flash-pro", unique),
        );
        assert!(line.contains("glm5.3-flash-pro"), "{line:?}");
        assert!(!line.contains("AtomGit/"), "{line:?}");

        // No providers read at all (a build that mounted no port): the bare
        // name, never a guess. Asserting the qualified form is absent rather
        // than any `/` at all — the row's other segments (a cwd, a count) may
        // legitimately contain one.
        let line = draw::<Status>(
            &State::default(),
            120,
            &moment_of("deepseek-flash", ProvidersView::default()),
        );
        assert!(line.contains("deepseek-flash"), "{line:?}");
        assert!(!line.contains("/deepseek-flash"), "{line:?}");

        // The prefix rides in front of the name and ahead of the thinking
        // level, so the qualified name is still one readable string:
        // `AtomGit/deepseek-flash [high]`.
        let m = Moment {
            effort: Some(atomcode_kernel::provider::ReasoningEffort::High),
            ..moment_of("deepseek-flash", shared)
        };
        let line = draw::<Status>(&State::default(), 120, &m);
        assert!(line.contains("AtomGit/deepseek-flash [high]"), "{line:?}");
    }

    /// The reference footer: usage against the window and the cache ratio, in
    /// tuix's `49.0K/512K tok (10%)` / `cache 96%` shape.
    #[test]
    fn the_row_shows_usage_against_the_window_and_the_cache_ratio() {
        let st = State {
            model: "glm5.3-flash-pro".into(),
            prompt_tokens: 49_000,
            cached_tokens: 47_040, // 96% of 49_000
            session_prompt: 49_000,
            session_cached: 47_040,
            ..Default::default()
        };
        let m = Moment {
            cwd: "~/example-status-tests/project".into(),
            ctx_window: 512_000,
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        assert!(line.contains("glm5.3-flash-pro"), "{line:?}");
        assert!(line.contains("~/example-status-tests/project"), "{line:?}");
        // 49000/512000 ≈ 9.57% → 10%.
        assert!(line.contains("49.0K/512K tok (10%)"), "{line:?}");
        assert!(line.contains("缓存 96%"), "{line:?}");
    }

    #[test]
    fn the_footer_names_the_worktree_and_branch_from_a_subdirectory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let git = root.join(".git");
        let src = root.join("src");
        std::fs::create_dir_all(&git).unwrap();
        std::fs::create_dir(&src).unwrap();
        std::fs::write(git.join("HEAD"), "ref: refs/heads/feature/demo").unwrap();
        let m = Moment {
            cwd: src.display().to_string(),
            ..Default::default()
        };
        let line =
            Status::render(&State::default(), &Viewport::new(Rect::sized(200, 1), &m))[0].plain();
        assert!(line.contains("project [feature/demo]"), "{line:?}");
        assert!(
            !line.contains(&temp.path().display().to_string()),
            "{line:?}"
        );
    }

    /// The footer collapses the home directory to `~`, the space-saving
    /// optimisation the welcome banner and `/cd` also apply — the row shows
    /// `~/proj`, never the absolute `/Users/…/proj`.
    #[test]
    fn the_cwd_collapses_the_home_directory_to_a_tilde() {
        let Some(home) = crate::text::home_dir() else {
            return; // No home to collapse against on this runner.
        };
        let cwd = home.join("proj").display().to_string();
        let m = Moment {
            cwd: cwd.clone(),
            ..Default::default()
        };
        let line =
            Status::render(&State::default(), &Viewport::new(Rect::sized(120, 1), &m))[0].plain();
        // `~/proj` spelled the way this host spells it: Windows prints `~\proj`, and the
        // point of the claim is the fold, not the separator.
        let mut folded = String::from("~");
        folded.push(std::path::MAIN_SEPARATOR);
        folded.push_str("proj");
        assert!(line.contains(&folded), "{line:?}");
        assert!(
            !line.contains(&cwd),
            "the absolute path must not appear: {line:?}"
        );
    }

    /// With no window reported the usage is a bare count, not `x/0`.
    #[test]
    fn without_a_window_the_usage_is_a_bare_count() {
        let st = State {
            prompt_tokens: 49_000,
            ..Default::default()
        };
        let line =
            Status::render(&st, &Viewport::new(Rect::sized(120, 1), &Moment::default()))[0].plain();
        assert!(line.contains("49.0K tok"), "{line:?}");
        assert!(
            !line.contains('/'),
            "no window means no denominator: {line:?}"
        );
    }

    #[test]
    fn project_trust_only_warns_for_restricted_directories() {
        use crate::i18n::{set_locale, test_lock, Locale};

        let _locale = test_lock();
        let st = State {
            model: "demo".into(),
            ..Default::default()
        };
        for locale in [Locale::ZhCn, Locale::En] {
            set_locale(locale);
            let mut m = Moment {
                cwd: format!("~/{}project", "long-directory/".repeat(6)),
                mode: Some(atomcode_host_api::Mode::Auto),
                ctx_window: 128_000,
                ..Default::default()
            };
            let plain = draw::<Status>(&st, 180, &m);
            m.project_trusted = Some(true);
            let trusted = draw::<Status>(&st, 180, &m);
            assert_eq!(trusted, plain, "trust must not add a badge or separator");
            assert!(trusted.contains("auto"), "{trusted}");

            m.project_trusted = Some(false);
            let warning = t(Msg::TrustStatusRestricted);
            let line = draw::<Status>(&st, 96, &m);
            assert!(line.starts_with(warning.as_ref()), "{line}");
            assert!(line.contains("auto") && line.contains("project"), "{line}");
            assert!(!line.contains("long-directory"), "{line}");

            let narrow = draw::<Status>(&st, 18, &m);
            assert!(narrow.starts_with(warning.as_ref()), "{narrow}");
            assert!(!narrow.contains("auto"), "{narrow}");

            m.temporary_project_access = true;
            let auto = draw::<Status>(&st, 96, &m);
            assert!(
                auto.contains("auto") && !auto.contains(warning.as_ref()),
                "{auto}"
            );
            m.mode = Some(atomcode_host_api::Mode::Ask);
            let restricted = draw::<Status>(&st, 96, &m);
            assert!(restricted.starts_with(warning.as_ref()), "{restricted}");

            m.member_cwd = Some("~/member".into());
            let member = draw::<Status>(&st, 96, &m);
            assert!(!member.contains(warning.as_ref()), "{member}");
        }
    }

    /// A narrow row shrinks the cwd to its project name and then drops the
    /// figures, in that order — the model is the one thing it never takes away.
    #[test]
    fn a_narrow_row_shrinks_the_cwd_then_drops_the_figures() {
        let st = State {
            model: "glm5.3-flash-pro".into(),
            prompt_tokens: 49_000,
            cached_tokens: 47_040,
            session_prompt: 49_000,
            session_cached: 47_040,
            ..Default::default()
        };
        let m = Moment {
            cwd: "~/Documents/workspace/atomcode".into(),
            ctx_window: 512_000,
            ..Default::default()
        };
        let line = Status::render(&st, &Viewport::new(Rect::sized(40, 1), &m))[0].plain();
        assert!(
            line.contains("glm5.3-flash-pro"),
            "the model is never dropped: {line:?}"
        );
        assert!(
            line.contains("atomcode") && !line.contains("workspace"),
            "the cwd shrank to its project name: {line:?}"
        );
        let (_temp, src) = checkout("feature/a-branch-too-long-for-this-row");
        let m = Moment { cwd: src, ..m };
        let narrow = draw::<Status>(&st, 40, &m);
        assert!(
            narrow.contains("glm5.3-flash-pro") && narrow.contains("project"),
            "{narrow}"
        );
        assert!(!narrow.contains("feature/"), "{narrow}");
        let wide = draw::<Status>(&st, 160, &m);
        assert!(
            wide.contains("project [feature/a-branch-too-long-for-this-row]"),
            "{wide}"
        );
    }

    /// Each part carries its own colour: model accent, cwd muted grey, the usage
    /// green while the window is far from full, the cache ratio gold.
    #[test]
    fn each_part_of_the_row_carries_its_own_colour() {
        let st = State {
            model: "glm".into(),
            prompt_tokens: 100, // 10% of the window — well below the warn threshold
            cached_tokens: 50,
            session_prompt: 100,
            session_cached: 50,
            ..Default::default()
        };
        let m = Moment {
            cwd: "/w".into(),
            ctx_window: 1000,
            ..Default::default()
        };
        let line = &Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0];
        let colour = |needle: &str| {
            line.spans
                .iter()
                .find(|s| s.text.contains(needle))
                .unwrap_or_else(|| panic!("{needle} not on the row: {:?}", line.plain()))
                .style
                .fg
        };
        assert_eq!(colour("glm"), theme::fg(Role::Accent).fg, "model is accent");
        assert_eq!(colour("/w"), theme::fg(Role::Muted).fg, "cwd is muted grey");
        // 100/1000 = 10% < 70, so the usage is green.
        assert_eq!(colour("tok"), theme::fg(Role::Success).fg, "usage is green");
        assert_eq!(colour("缓存"), theme::fg(Role::Warning).fg, "cache is gold");
    }

    /// The usage is green, shifting to yellow then red as the window fills past
    /// the auto-compaction threshold.
    #[test]
    fn the_usage_colour_warns_as_the_window_fills() {
        let colour_at = |pct_used: u32| {
            let st = State {
                model: "m".into(),
                prompt_tokens: pct_used * 10, // out of a 1000-token window
                ..Default::default()
            };
            let m = Moment {
                ctx_window: 1000,
                ..Default::default()
            };
            Status::render(&st, &Viewport::new(Rect::sized(120, 1), &m))[0]
                .spans
                .iter()
                .find(|s| s.text.contains("tok"))
                .expect("the usage segment")
                .style
                .fg
        };
        assert_eq!(colour_at(10), theme::fg(Role::Success).fg, "10% is green");
        assert_eq!(colour_at(75), theme::fg(Role::Warning).fg, "75% is yellow");
        assert_eq!(colour_at(95), theme::fg(Role::Error).fg, "95% is red");
    }

    #[test]
    fn nothing_it_draws_is_wider_than_the_screen() {
        let m = Moment {
            cwd: "/a/very/long/path/that/keeps/going/and/going/and/going".into(),
            // A known window and a running turn too: the fullest the row gets,
            // which is the case that would run off a narrow edge.
            ctx_window: 512_000,
            ..Default::default()
        }
        .working();
        let st = State {
            model: "some-extremely-long-model-name-v2.5-preview".into(),
            prompt_tokens: 123_456,
            cached_tokens: 120_000,
            session_prompt: 123_456,
            session_cached: 120_000,
            ..Default::default()
        };
        for w in 1u16..80 {
            for line in Status::render(&st, &Viewport::new(Rect::sized(w, 1), &m)) {
                assert!(line.width() <= w as usize, "w={w}: {:?}", line.plain());
            }
        }
    }

    #[test]
    fn the_mascot_animates_while_thinking_and_holds_still_when_idle() {
        let at = |mood, tick| draw::<Mascot>(&mood, 20, &Moment::default().at_tick(tick));
        assert_ne!(
            at(Mood::Thinking, 0),
            at(Mood::Thinking, 1),
            "it really moves"
        );
        assert_eq!(
            at(Mood::Idle, 0),
            at(Mood::Idle, 5),
            "an idle screen must not repaint — that is bandwidth on an ssh link"
        );
    }

    #[test]
    fn every_mood_and_phase_is_well_formed() {
        // 4 moods × 12 phases, both terminals, all asserted. Animation is
        // exhaustively testable because the frame is a value and the time is
        // injected.
        for mood in [Mood::Idle, Mood::Thinking, Mood::Happy, Mood::Sad] {
            for tick in 0..12u64 {
                for unicode in [true, false] {
                    let m = Moment {
                        caps: crate::caps::Caps {
                            unicode,
                            ..crate::caps::Caps::default()
                        },
                        ..Moment::default()
                    }
                    .at_tick(tick);
                    let vp = Viewport::new(Rect::sized(20, 1), &m);
                    let lines = Mascot::render(&mood, &vp);
                    assert_eq!(lines.len(), 1);
                    assert!(lines[0].width() <= 20);
                    let frame = lines[0].plain();
                    assert!(!frame.is_empty());
                    if !unicode {
                        // It used to draw `·`, `ω`, `▽` and a fullwidth `；` raw
                        // — this view never asked — so a `--mascot` build on such
                        // a terminal was a row of tofu, which indicates nothing.
                        assert!(
                            frame.is_ascii(),
                            "{mood:?} at phase {tick} drew {frame:?}, which it cannot draw"
                        );
                    }
                }
            }

            // The one invariant that keeps the row still: within a mood, every
            // phase is the same number of columns, so nothing beside this one
            // moves while it animates. It is a fact about the frames rather than
            // about any tick, so it is asserted once per mood — and *per set*
            // rather than across the two, because the two sets are not obliged to
            // agree: `Sad` is nine columns rich (two fullwidth `；`) and seven
            // ASCII. That difference is not a shift, since `Sad` never changes
            // phase.
            for unicode in [true, false] {
                let frames = mood_frames(mood, unicode);
                let widths: Vec<usize> = frames.iter().map(|f| width::str_width(f)).collect();
                assert!(
                    widths.iter().all(|w| *w == widths[0]),
                    "{mood:?} unicode={unicode}: {frames:?} are {widths:?} columns wide"
                );
            }
        }
    }

    use crate::frame::Color;
    use atomcode_kernel::stream::TokenUsage;

    fn configured(segments: &str, colors: &str) -> Moment {
        let (footer, problems) = crate::footer::Footer::read(segments, colors);
        assert!(problems.is_empty(), "{problems:?}");
        Moment {
            model: "test-model".into(),
            cwd: "/projects/somewhere".into(),
            ctx_window: 512_000,
            unix_ms: Some(0),
            footer,
            ..Default::default()
        }
    }

    fn turned(state: &mut State) {
        Status::absorb(state, &SessionEvent::TurnStart { turn: 3 });
    }

    #[test]
    fn the_row_shows_the_fields_a_person_chose_in_their_order() {
        let _locale = crate::i18n::test_lock();
        let mut state = State::default();
        turned(&mut state);
        let moment = configured("turns, model, version", "");
        let line = draw::<Status>(&state, 160, &moment);
        let turns = line.find('3').expect(&line);
        let model = line.find("test-model").expect(&line);
        let version = line.find(env!("CARGO_PKG_VERSION")).expect(&line);
        assert!(turns < model && model < version, "{line}");
        // What was left out is not drawn.
        assert!(!line.contains("somewhere"), "{line}");
        assert!(!line.contains("tok"), "{line}");
    }

    #[test]
    fn a_chosen_colour_replaces_the_fields_own() {
        let state = State::default();
        let moment = configured("model, cwd", "model=#a6e3a1, separator=244, cwd=error");
        let vp = Viewport::new(Rect::sized(160, 1), &moment);
        let line = Status::render(&state, &vp).remove(0);
        let style_of = |text: &str| {
            line.spans
                .iter()
                .find(|span| span.text.contains(text))
                .map(|span| span.style.fg)
                .expect(text)
        };
        assert_eq!(
            style_of("test-model"),
            Some(Color::chosen(0xa6, 0xe3, 0xa1))
        );
        assert_eq!(style_of("somewhere"), Some(Color::role(Role::Error)));
        let sep = caps_sep(&moment);
        assert_eq!(style_of(&sep), Some(Color::picture(244)));
    }

    fn caps_sep(moment: &Moment) -> String {
        moment.caps.g(crate::caps::Glyph::Vertical).to_string()
    }

    #[test]
    fn a_narrow_row_lets_go_of_added_fields_before_the_built_in_ones() {
        let _locale = crate::i18n::test_lock();
        let mut state = State::default();
        turned(&mut state);
        Status::absorb(
            &mut state,
            &SessionEvent::Usage {
                turn: 3,
                round: 1,
                usage: TokenUsage {
                    prompt: 49_000,
                    completion: 10,
                    cached: 40_000,
                },
            },
        );
        let moment = configured("model, cwd, ctx, cache, turns, version", "");
        let wide = draw::<Status>(&state, 200, &moment);
        assert!(wide.contains(env!("CARGO_PKG_VERSION")), "{wide}");
        // Room for the built-in row but not the extras: they go, last first,
        // and the built-in fields stay whole.
        let builtin = configured("model, cwd, ctx, cache", "");
        let room = width::str_width(&draw::<Status>(&state, 200, &builtin));
        let narrow = draw::<Status>(&state, room as u16, &moment);
        assert!(!narrow.contains(env!("CARGO_PKG_VERSION")), "{narrow}");
        assert!(narrow.contains("/projects/somewhere"), "{narrow}");
        assert!(narrow.contains("tok"), "{narrow}");
        // The model is the last thing standing.
        let tiny = draw::<Status>(&state, 12, &moment);
        assert!(tiny.starts_with("test-model"), "{tiny}");
    }

    #[test]
    fn running_jobs_are_left_out_when_the_field_is() {
        let _locale = crate::i18n::test_lock();
        let state = State::default();
        let mut moment = configured("model", "");
        moment.running_shell_jobs = 2;
        let line = draw::<Status>(&state, 160, &moment);
        let badge = t(Msg::WorkRunningStatus { count: 2 }).into_owned();
        assert!(!line.contains(&badge), "{line}");
        moment.footer.fields.push(crate::footer::Field::Jobs);
        let line = draw::<Status>(&state, 160, &moment);
        assert!(line.contains(&badge), "{line}");
    }

    /// A checkout on disk with `branch` checked out, and its `src` directory.
    fn checkout(branch: &str) -> (tempfile::TempDir, String) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir(root.join("src")).unwrap();
        std::fs::write(
            root.join(".git").join("HEAD"),
            format!("ref: refs/heads/{branch}"),
        )
        .unwrap();
        let src = root.join("src").display().to_string();
        (temp, src)
    }

    #[test]
    fn a_chosen_row_shows_the_directory_and_the_branch_as_two_fields() {
        let (_temp, src) = checkout("feature/demo");
        let mut moment = configured("model, cwd, branch", "");
        moment.cwd = src.clone();
        let line = draw::<Status>(&State::default(), 200, &moment);
        let sep = caps_sep(&moment);
        assert!(line.contains(&src), "the directory is its path: {line:?}");
        assert!(
            line.contains(&format!("src {sep} feature/demo")),
            "{line:?}"
        );
        assert!(!line.contains('['), "{line:?}");

        // Each is its own choice: the directory alone says nothing of the branch.
        let mut moment = configured("model, cwd", "");
        moment.cwd = src;
        let line = draw::<Status>(&State::default(), 200, &moment);
        assert!(!line.contains("feature/demo"), "{line:?}");
    }

    #[test]
    fn colours_alone_keep_the_built_in_row_and_colour_each_half() {
        let (_temp, src) = checkout("main");
        let mut moment = configured("default", "cwd=error, branch=#a6e3a1");
        moment.cwd = src;
        let vp = Viewport::new(Rect::sized(200, 1), &moment);
        let line = Status::render(&State::default(), &vp).remove(0);
        assert!(
            line.plain().contains("project [main]"),
            "{:?}",
            line.plain()
        );
        let fg = |text: &str| {
            line.spans
                .iter()
                .find(|span| span.text.contains(text))
                .and_then(|span| span.style.fg)
        };
        assert_eq!(fg("project"), Some(Color::role(Role::Error)));
        assert_eq!(fg("[main]"), Some(Color::chosen(0xa6, 0xe3, 0xa1)));
    }

    #[test]
    fn quota_lists_every_window_and_warns_on_the_fullest() {
        use crate::moment::Allowance;
        let window = |label: &str, percent| Allowance {
            label: label.into(),
            percent,
            resets_at: String::new(),
            resets_by: None,
        };
        let mut moment = configured("model, quota", "");
        let line = draw::<Status>(&State::default(), 160, &moment);
        assert_eq!(line.trim_end(), "test-model", "nothing to say yet");

        moment.quota = vec![window("5h", 32), window("weekly", 10)];
        let vp = Viewport::new(Rect::sized(160, 1), &moment);
        let line = Status::render(&State::default(), &vp).remove(0);
        let span = line
            .spans
            .iter()
            .find(|span| span.text.contains("5h"))
            .expect("quota drawn");
        assert_eq!(span.text, "5h 32% · weekly 10%");
        assert_eq!(span.style.fg, Some(Color::role(Role::Muted)));

        moment.quota = vec![window("5h", 96), window("weekly", 10)];
        let vp = Viewport::new(Rect::sized(160, 1), &moment);
        let line = Status::render(&State::default(), &vp).remove(0);
        let span = line.spans.iter().find(|s| s.text.contains("5h")).unwrap();
        assert_eq!(span.style.fg, Some(Color::role(Role::Error)));
    }

    #[test]
    fn a_row_too_narrow_hides_the_last_fields_instead_of_cutting_one() {
        let mut moment = configured("model, cwd, clock, version", "");
        moment.cwd = "/srv/a-rather-long-directory-name".into();
        moment.unix_ms = Some(0);
        let full = draw::<Status>(&State::default(), 200, &moment);
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
        assert!(full.contains(&version), "{full:?}");
        let sep = caps_sep(&moment);
        for w in 12..full.trim_end().chars().count() {
            let line = draw::<Status>(&State::default(), w as u16, &moment);
            let line = line.trim_end();
            assert!(line.starts_with("test-model"), "{w}: {line:?}");
            assert!(!line.contains('…'), "a field cut off at {w}: {line:?}");
            // Whatever is drawn is a prefix of the person's order, each whole.
            for part in line.split(&format!(" {sep} ")) {
                assert!(full.contains(part), "{w}: {part:?} of {line:?}");
            }
            if line.contains(&version) {
                assert!(line.contains("a-rather-long"), "{w}: {line:?}");
            }
        }
    }
}
