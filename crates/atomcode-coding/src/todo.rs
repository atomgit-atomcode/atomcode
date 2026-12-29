//! `TodoHook` — injects the current todo list as an ephemeral `<system-reminder>` at
//! the TAIL of every request, so the model always sees current progress even after the
//! originating todowrite result is compacted away. Cache-safe: tail-only, per-request
//! clone (never stored) — mirrors PlanModeGate / StatusReminderHook.

use async_trait::async_trait;
use atomcode_capabilities::reminder::synthetic_system_reminder;
use atomcode_capabilities::session::manager::{
    SessionManager, TodoCallPosition, TodoSidecar, TodoSidecarItem,
};
use atomcode_capabilities::tools::todo::{
    active_todo_calls, apply_todo_action, derive_current_todos, ends_on_a_question, is_todo_call,
    is_todo_plan, reduce_todos, render_todos_numbered, ActiveTodoCall, TodoItem, TodoStatus,
};
use atomcode_kernel::event::StopReason;
use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
use atomcode_kernel::message::{Conversation, Message, Role, SessionSnapshot};
use atomcode_kernel::provider::{ChatOptions, ToolChoice};

use atomcode_config::config::TodoEagerness;
use atomcode_config::i18n::{t, Msg};

/// Injected when the model tries to STOP while the task list still has open items — the
/// residual weak-model gap after incremental `todo` updates land: it does the last item's work
/// (e.g. the closing summary) then ends WITHOUT marking it completed. Mirrors
/// `VerifyCadenceHook`'s `offer_continuation` cadence; nudges are bounded per execution
/// and require tool work between attempts, so steering cannot make them spin.
///
/// The nudge asks for a TRUE LIST, not for more work: the list exists to show where the work
/// actually stands, so an item that is finished gets closed, one the plan outgrew gets replaced
/// or dropped, and one still ahead stays open. An earlier wording ("If some are NOT done, keep
/// working through them") read as a demand to keep executing — it pushed models to grind on
/// items the task no longer needed instead of reconciling the list, which is the opposite of
/// what the list is for. Stopping is legitimate; stopping with a list that lies is not.
const TODO_COMPLETION_NUDGE: &str = "Before you finish: the task list still has open items. \
An additional question during execution does not cancel the original task: after answering, \
continue the remaining authorized work. Respect an explicit pause, cancellation or replacement \
of the task; do not continue blocked work or work awaiting user input or approval. \
If an item is done, mark it completed with `todowrite` \
(`{\"action\":\"update\",\"id\":<id>,\"status\":\"completed\"}`). If the plan changed and an item \
is no longer part of the task, replace or drop it. The list reflects real work, not an obligation \
to execute obsolete items. Do not mention this reminder, recite task-list status, announce \
resumption, or ask the user to say continue. Report only a real blocker or a needed decision.";

const TODO_STEERING_GUIDANCE: &str = "Questions and clarifications received during this execution \
do not cancel the original task. Answer them and continue the remaining authorized work without \
announcing resumption or asking the user to say continue. An explicit pause, cancellation or \
replacement takes priority; wait when user input or approval is needed.";

pub struct TodoHook {
    /// Project root for locating the session todo sidecar
    /// (`<session_root>/<project_bucket>/<session_id>.todos.json`). `None` in
    /// tests / headless drivers: sidecar persistence is skipped and the hook
    /// stays transcript-derived only (matches the pre-sidecar behavior).
    working_dir: Option<std::path::PathBuf>,
    /// Where the sidecar's session store is (`<user tree>/sessions/<bucket>`).
    dirs: Option<atomcode_capabilities::ProductDirs>,
    /// The list this round's request showed the model — `None` until a request
    /// has been made. The stop check reads it rather than folding the
    /// conversation again: after a compaction the conversation alone is the
    /// turn's updates over an empty list, and the model would be let go with
    /// items open that it had just been shown.
    shown: std::sync::Mutex<Option<Vec<TodoItem>>>,
}

impl TodoHook {
    pub fn new(
        working_dir: impl Into<std::path::PathBuf>,
        dirs: atomcode_capabilities::ProductDirs,
    ) -> Self {
        Self {
            working_dir: Some(working_dir.into()),
            dirs: Some(dirs),
            shown: Default::default(),
        }
    }

    /// The session store the sidecar lives in, when there is a project to key it on.
    fn sessions(&self) -> Option<SessionManager> {
        Some(SessionManager::for_project(
            self.working_dir.as_deref()?,
            self.dirs.as_ref()?,
        ))
    }
}

impl Default for TodoHook {
    fn default() -> Self {
        Self {
            working_dir: None,
            dirs: None,
            shown: Default::default(),
        }
    }
}

/// High-recency todo activation policy. Unlike `TodoHook`, this only acts on
/// round one of a real user turn and only while no structured list exists.
pub struct TodoEagerHook {
    eagerness: TodoEagerness,
    /// `auto` keeps ordinary models judgment-based. For DeepSeek (a weak model
    /// that under-uses soft reminders) a high-confidence feature/refactor request
    /// upgrades the reminder from the soft tier to the FIRM tier — it no longer
    /// forces the tool choice (that was unsupported by DeepSeek V4 and regressed
    /// efficiency on small tasks; only `always` hard-forces).
    force_complex_for_weak_model: bool,
    /// Where the session's todo sidecar is found, as for [`TodoHook`]. A plan a
    /// compaction took out of the conversation is still a plan, and is only in
    /// the sidecar; without it the policy would ask for a new one over it.
    working_dir: Option<std::path::PathBuf>,
    /// Where the sidecar's session store is — see [`TodoHook`].
    dirs: Option<atomcode_capabilities::ProductDirs>,
}

impl TodoEagerHook {
    pub fn new(model: &str, provider_type: &str, configured: TodoEagerness) -> Self {
        let normalized = model.to_ascii_lowercase().replace(['_', ' '], "-");
        let is_deepseek_v4_flash = normalized.contains("deepseek")
            && normalized.contains("v4")
            && normalized.contains("flash");
        let mut force_complex_for_weak_model =
            configured == TodoEagerness::Auto && is_deepseek_v4_flash;
        let mut eagerness = match configured {
            TodoEagerness::Auto if is_deepseek_v4_flash => TodoEagerness::Preferred,
            TodoEagerness::Auto => TodoEagerness::Auto,
            other => other,
        };
        // Said to the person by `parts::prepare` (a startup warning), not here.
        if eagerness == TodoEagerness::Always && provider_type.eq_ignore_ascii_case("ollama") {
            eagerness = TodoEagerness::Preferred;
        }
        // Ollama's adapter cannot express a forced tool choice. Keep the
        // high-recency reminder, but never promise enforcement the provider drops.
        if provider_type.eq_ignore_ascii_case("ollama") {
            force_complex_for_weak_model = false;
        }
        Self {
            eagerness,
            force_complex_for_weak_model,
            working_dir: None,
            dirs: None,
        }
    }

    /// Read the list the way [`TodoHook`] does, sidecar included.
    pub fn with_working_dir(
        mut self,
        working_dir: impl Into<std::path::PathBuf>,
        dirs: atomcode_capabilities::ProductDirs,
    ) -> Self {
        self.working_dir = Some(working_dir.into());
        self.dirs = Some(dirs);
        self
    }

    fn sessions(&self) -> Option<SessionManager> {
        Some(SessionManager::for_project(
            self.working_dir.as_deref()?,
            self.dirs.as_ref()?,
        ))
    }

    fn should_activate(&self, messages: &[Message], ctx: &TurnCtx) -> bool {
        if ctx.round != 1 || self.eagerness == TodoEagerness::Auto {
            return false;
        }
        current_todos(messages, || read_sidecar(self.sessions().as_ref(), ctx)).map_or(
            true,
            |current| {
                current
                    .items
                    .iter()
                    .all(|todo| todo.status == TodoStatus::Completed)
            },
        )
    }

    /// The explicit `always` policy is the ONLY one that hard-forces the tool
    /// choice (`todowrite` first). The DeepSeek weak-model path deliberately does
    /// not: its hard tool_choice was unsupported by DeepSeek V4 and dropped by the
    /// provider, and forcing a plan on small tasks regressed turns/tokens/wall
    /// clock for no measured quality gain — so it only firms up the text nudge.
    fn should_hard_force(&self, messages: &[Message], ctx: &TurnCtx) -> bool {
        self.should_activate(messages, ctx) && self.eagerness == TodoEagerness::Always
    }
}

/// Word-boundary-aware substring test for ASCII signals; plain substring for
/// non-ASCII ones. Word boundaries only model English morphology — an ASCII
/// signal like `refactor` must NOT match inside `refactoring`. CJK signals like
/// `重构` have no such morphology and no whitespace, and bilingual prompts glue
/// them to ASCII identifiers (`重构UserService`, `迁移到PostgreSQL`), so they keep
/// the original plain-substring behavior.
fn contains_word(text: &str, signal: &str) -> bool {
    if signal.is_empty() {
        return false;
    }
    if !signal.is_ascii() {
        return text.contains(signal);
    }
    let mut search_start = 0;
    while let Some(offset) = text[search_start..].find(signal) {
        let start = search_start + offset;
        let end = start + signal.len();
        let before_ok = text[..start]
            .chars()
            .next_back()
            .map_or(true, |c| !c.is_ascii_alphanumeric());
        let after_ok = text[end..]
            .chars()
            .next()
            .map_or(true, |c| !c.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        search_start = end;
    }
    false
}

/// Deliberately narrow lexical gate for the DeepSeek `auto` policy. False
/// negatives merely fall back to the soft reminder; false positives only upgrade
/// the reminder to the firm text tier (no forced tool call), so keep only strong
/// implementation/refactor signals.
fn high_confidence_complex_engineering_request(messages: &[Message]) -> bool {
    let Some(text) = messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User && !message.synthetic)
        .map(|message| message.text.to_ascii_lowercase())
    else {
        return false;
    };
    let explicitly_read_only = [
        "do not modify",
        "don't modify",
        "without changing",
        "read-only",
        "readonly",
        "explain only",
        "analysis only",
        "不要修改",
        "无需修改",
        "禁止修改",
        "只读",
        "只分析",
        "仅分析",
        "只解释",
        "仅解释",
    ]
    .iter()
    .any(|signal| text.contains(signal));
    let has_complex_signal = [
        "architect",
        "refactor",
        "migration",
        "migrate",
        "redesign",
        "implement feature",
        "build feature",
        "架构",
        "重构",
        "迁移",
        "功能开发",
        "新增功能",
        "系统改造",
    ]
    .iter()
    .any(|signal| contains_word(&text, signal));
    if !has_complex_signal {
        return false;
    }

    // A read-only clause may be scoped to only part of a mixed request, for
    // example "不要修改文档，但请重构代码并补充测试". Do not let that clause
    // suppress an explicit implementation imperative elsewhere in the same
    // prompt. Keep this override deliberately narrow so "不要修改代码" does
    // not become a positive match merely because it contains 修改/代码.
    let explicit_change_request = [
        "please architect",
        "please refactor",
        "please migrate",
        "please redesign",
        "please implement",
        "please build",
        "but refactor",
        "then refactor",
        "请架构",
        "请重构",
        "请迁移",
        "请实现",
        "请新增",
        "请改造",
        "但请重构",
        "同时重构",
        "并重构",
    ]
    .iter()
    .any(|signal| text.contains(signal));

    !explicitly_read_only || explicit_change_request
}

#[async_trait]
impl LifecycleHooks for TodoEagerHook {
    async fn pre_request(&self, messages: &mut Vec<Message>, ctx: &TurnCtx) {
        if !self.should_activate(messages, ctx) {
            return;
        }
        // `should_activate` already passed, so branch on the raw policy — no need
        // to re-derive the current todo list via should_hard_force / a weak-model
        // helper. The two arms are mutually exclusive: `force_complex_for_weak_model`
        // is only set for DeepSeek `auto` (remapped to Preferred, never `Always`).
        let lead = if self.eagerness == TodoEagerness::Always {
            "You MUST call `todowrite` now, before any other tool or prose. Create the complete execution plan, not placeholder items: cover investigation, architecture/module design, implementation, and verification where relevant. Each item must name a concrete outcome that a later turn can execute without re-planning."
        } else if self.force_complex_for_weak_model
            && high_confidence_complex_engineering_request(messages)
        {
            "This request shows strong signals of multi-step engineering work (refactor, migration, feature build, redesign). If it genuinely spans several phases that will take many rounds, or an investigation whose outcome decides the changes, call `todowrite` first and lay out a concrete plan — investigation, architecture/module design, implementation, verification — with outcomes a later turn can execute without re-planning. If it is work you can finish in a few rounds — a single change, the same edit across a few files, one bug fix with its check — or purely informational, skip the list and act directly."
        } else {
            "Before acting, decide whether this task benefits from a todo list. If it is genuinely multi-step — several distinct requests or phases that will take many rounds, or an investigation whose outcome decides the changes — call `todowrite` now. A useful plan covers the complete request from investigation and architecture/module design through implementation and verification, with concrete outcomes a later turn can execute without re-planning. Skip it for work you can finish in a few rounds — a single quick edit, the same change across a few files, one bug fix with its check — or a purely informational request."
        };
        messages.push(synthetic_system_reminder(lead));
    }

    async fn pre_request_options(
        &self,
        messages: &[Message],
        options: &mut ChatOptions,
        ctx: &TurnCtx,
    ) {
        if options.tool_choice != ToolChoice::None && self.should_hard_force(messages, ctx) {
            options.tool_choice = ToolChoice::Specific("todowrite".to_string());
        }
    }
}

/// Index of the current real-user turn's start (last non-synthetic user message).
fn current_real_user_start(convo: &Conversation) -> usize {
    convo
        .messages
        .iter()
        .rposition(|m| m.role == Role::User && !m.synthetic)
        .unwrap_or(0)
}

/// Steering adds a user message inside an execution, not a new execution.
/// Native requests carry the actual turn on assistant metadata. Conversations
/// without that metadata retain the older user-message boundary.
fn current_execution_start(convo: &Conversation) -> usize {
    let turn = convo
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .and_then(|m| m.meta.as_ref())
        .map(|meta| meta.turn_id)
        .filter(|turn| *turn != 0);
    match turn {
        Some(turn) => convo
            .messages
            .iter()
            .position(|m| {
                m.role == Role::Assistant
                    && m.meta.as_ref().is_some_and(|meta| meta.turn_id == turn)
            })
            .unwrap_or(0),
        None => current_real_user_start(convo),
    }
}

/// How many nudges an execution gets without the plan advancing before a stop is
/// let be. Completing an item is real progress and starts the count over, so a
/// long multi-item task is not cut off at the fourth stop; reconciling the list
/// without completing anything (or answering a nudge with more talk) does not
/// rearm it.
const MAX_COMPLETION_NUDGES: usize = 3;

/// Phrase the person types to resume work a finished turn left open.
///
/// Only the newest real user message counts, and only when the whole message is
/// one of these — an ordinary question or a new batch of work is not a
/// continuation of the old plan.
const CONTINUE_COMMANDS: &[&str] = &[
    "continue",
    "pleasecontinue",
    "continueplease",
    "goon",
    "keepgoing",
    "proceed",
    "resume",
    "carryon",
    "继续",
    "请继续",
    "继续吧",
    "继续执行",
    "继续完成",
    "继续处理",
    "继续做",
    "继续干",
    "接着",
    "接着做",
    "接着来",
    "接着干",
    "接着继续",
];

/// `text` reduced to the letters that carry the command: lowercased, with
/// whitespace and surrounding punctuation dropped.
fn command_key(text: &str) -> String {
    text.trim()
        .chars()
        .filter(|c| !c.is_whitespace() && !"，。！？；：、…~～\"'“”.,!?;:".contains(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// True iff the person's newest message is an explicit request to carry on, and
/// nothing says they had left the plan: a turn they opened with something else,
/// which did work without touching the list. Talk about the plan, or an earlier
/// "继续" that forgot the list, does not leave it.
fn person_resumes_the_plan(convo: &Conversation) -> bool {
    let mut later = convo.messages.len();
    let mut asked = false;
    for (index, message) in convo.messages.iter().enumerate().rev() {
        if message.role != Role::User || message.synthetic {
            continue;
        }
        let carries_on = CONTINUE_COMMANDS.contains(&command_key(&message.text).as_str());
        if asked {
            let calls = || {
                convo.messages[index..later]
                    .iter()
                    .flat_map(|m| &m.tool_calls)
            };
            if calls().any(|call| is_todo_call(&call.name)) {
                return true;
            }
            if !carries_on && calls().next().is_some() {
                return false;
            }
        } else if !carries_on {
            return false;
        }
        asked = true;
        later = index;
    }
    asked
}

/// Completed items in the list folded from `messages`.
fn completed_items(messages: &[Message]) -> usize {
    derive_current_todos(messages)
        .iter()
        .filter(|t| t.status == TodoStatus::Completed)
        .count()
}

/// Index in the turn from `start` of the last message after which the plan had
/// more completed items than before it; `0` when the turn completed none. Folded
/// from the whole conversation: a resumed plan is written in an earlier turn, and
/// this one only updates it.
fn last_completion_progress(messages: &[Message], start: usize) -> usize {
    let mut completed = completed_items(&messages[..start]);
    let mut at = 0usize;
    for (index, message) in messages[start..].iter().enumerate() {
        if message.role != Role::Assistant
            || !message
                .tool_calls
                .iter()
                .any(|call| is_todo_call(&call.name))
        {
            continue;
        }
        let now = completed_items(&messages[..=start + index]);
        if now > completed {
            completed = now;
            at = index;
        }
    }
    at
}

/// Whether this turn may be nudged again: after the last nudge the model either
/// did a non-todo tool call (real work) or completed an item on the list (plan
/// progress), and fewer than [`MAX_COMPLETION_NUDGES`] nudges have gone by since
/// the list last advanced. Reconciling the list is the requested bookkeeping, not
/// new work that earns another reminder; a nudge answered with more talk likewise
/// must not spin.
///
/// It used to be a flat three nudges per execution, however much work came
/// between them. On a long task whose model stops after each item, that ran out
/// around the fifth item and closed the turn as a clean finish with the rest of
/// the list still open (reported long-task runs stopping partway through a
/// 5–10 item plan). Completing an item now restarts the allowance.
fn completion_nudge_allowed(convo: &Conversation) -> bool {
    let start = current_execution_start(convo);
    let turn = &convo.messages[start..];
    let nudges: Vec<usize> = turn
        .iter()
        .enumerate()
        .filter(|(_, m)| {
            m.role == Role::User
                && m.synthetic
                && m.text.trim_start().starts_with(TODO_COMPLETION_NUDGE)
        })
        .map(|(i, _)| i)
        .collect();
    let Some(&last) = nudges.last() else {
        return true;
    };
    let did_work = turn[last + 1..].iter().any(|m| {
        m.role == Role::Assistant && m.tool_calls.iter().any(|call| !is_todo_call(&call.name))
    });
    let progress_at = last_completion_progress(&convo.messages, start);
    if !did_work && progress_at < last {
        return false;
    }
    nudges.iter().filter(|&&index| index > progress_at).count() < MAX_COMPLETION_NUDGES
}

/// True iff the reply the model stopped on ends by asking the person something (see
/// [`ends_on_a_question`]). That stop is waiting for an answer, not stalling.
fn stops_on_a_question(convo: &Conversation) -> bool {
    convo
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .is_some_and(|m| ends_on_a_question(&m.text))
}

/// Only a list managed in this execution can drive continuation. A steering
/// question does not abandon it; an old list from a finished turn cannot wake it.
fn managed_todos_this_turn(convo: &Conversation) -> bool {
    let start = current_execution_start(convo);
    convo.messages[start..].iter().any(|m| {
        m.tool_calls
            .iter()
            .any(|c| c.name == "todo" || c.name == "todowrite")
    })
}

/// Where the list stands, stated — not a demand to check it.
///
/// Weak models drift (leave `in_progress` on a task they finished, or work with nothing
/// marked), and the `[~]` glyph in the list below is low-salience, so the current item is
/// named on its own line. It used to be an imperative — ">> You are currently ON task #N.
/// Before your NEXT action, reconcile: …" — and a demand to check before every action is a
/// demand to be seen checking: on a task that legitimately spans many steps there is
/// nothing to change, so the only visible way to comply is to say so. deepseek-flash did,
/// in 13–45% of its replies across four long sessions (2026-09-21..23: "Pointer is accurate
/// — still #6", "任务指针准确，继续"); the word "pointer" in those replies came from this
/// line and nowhere else. A permission-to-stay-quiet sentence riding beside the imperative
/// (09-19) did not stop it — the command was the stronger of the two.
///
/// Drift after a stretch of silence is named once, by [`todo_quiet_note`]; this line only
/// states the fact.
/// - An `in_progress` task → its `#<id>` and title.
/// - Nothing in progress but items open → that fact.
/// - All completed → `None`.
/// `id` is the 1-based position, matching `render_todos_numbered`.
fn todo_status_line(todos: &[TodoItem]) -> Option<String> {
    if let Some(i) = todos
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
    {
        return Some(format!("In progress: #{} \"{}\".", i + 1, todos[i].content));
    }
    let open = todos
        .iter()
        .filter(|t| t.status == TodoStatus::Pending)
        .count();
    (open > 0).then(|| format!("Nothing is marked in progress; {open} item(s) still open."))
}

/// What the list is, and the one rule about talking about it. The list is shown to the
/// person by the front end, so its state is never news: the model changes it with a call
/// when the work moves and otherwise leaves it alone — in its text as well as its calls.
const TODO_LIST_HEADER: &str = "Current task list — the person sees it in the UI, so it needs \
no comment from you: never write about which item you are on or whether the list is up to \
date. Change it with a call only when an item actually finishes, you switch to another item, \
or the plan changes.";

/// Steps without touching the list after which it is named once as possibly stale.
///
/// Not zero-tolerance: reading a file, grepping and editing between two status updates is
/// ordinary work. The same threshold the harness's `todo-reminder` row defaults to — this
/// hook is what says it in coding, which keeps that row off (see `CODING_ROWS`).
const TODO_QUIET_STEPS: usize = 3;

/// How many tool-using steps the model has taken since it last touched the list, counted
/// inside the current real-user turn — a new message from the person starts it over, as the
/// list was true when the last turn ended and the person has spoken since. Injected messages
/// are all `synthetic` in the projection, so only the person's own words reset it.
fn quiet_steps(messages: &[Message]) -> usize {
    let start = messages
        .iter()
        .rposition(|m| m.role == Role::User && !m.synthetic)
        .unwrap_or(0);
    let turn = &messages[start..];
    let since = turn
        .iter()
        .rposition(|m| m.tool_calls.iter().any(|c| is_todo_call(&c.name)))
        .map_or(0, |i| i + 1);
    turn[since..]
        .iter()
        .filter(|m| m.role == Role::Assistant && !m.tool_calls.is_empty())
        .count()
}

/// Said once, on the one request where the list has gone exactly [`TODO_QUIET_STEPS`] steps
/// untouched — the tail is rebuilt every request, so "once" needs no state, and nothing about
/// it reaches the log.
///
/// Before, two voices said this: the per-request line demanded a check every round, and the
/// harness's `todo-reminder` committed "has not been updated for N steps" every three steps
/// into the log, where each note then stayed in every later request. One long regression hunt
/// (2026-09-22) collected seven of them, and the model restated its whole diagnosis after
/// nearly each one to show it was still on the task. Now it is this sentence, once per
/// stretch, with no step count and an explicit "that is fine" for a task that is just long.
fn todo_quiet_note(todos: &[TodoItem], quiet: usize) -> Option<String> {
    if quiet != TODO_QUIET_STEPS {
        return None;
    }
    if let Some(i) = todos
        .iter()
        .position(|t| t.status == TodoStatus::InProgress)
    {
        let id = i + 1;
        return Some(format!(
            "The list has not moved for a few steps. If #{id} is finished, mark it completed \
(`{{\"action\":\"update\",\"id\":{id},\"status\":\"completed\"}}`); if you moved on, mark that \
item in progress; if the plan changed, send the new list. If #{id} is what you are doing, that \
is fine — carry on."
        ));
    }
    todos
        .iter()
        .any(|t| t.status == TodoStatus::Pending)
        .then(|| {
            "Nothing has been marked in progress for a few steps. Mark the item you are working \
on (`{\"action\":\"update\",\"id\":<id>,\"status\":\"in_progress\"}`), or send a new list if \
the plan changed."
                .to_string()
        })
}

/// The static "how to drive the list with `todowrite`" rules. These are CONSTANT
/// guidance — the model already has them from the persona and from the round right
/// after it (re)plans — so re-sending them on every execution round is pure wasted
/// cache (~170 tokens/round of never-cached tail). Rides the reminder only when the
/// model JUST wrote a full list (see `just_wrote_full_list`).
///
/// The last rule asks for a TRUE LIST rather than more work: the list records where the
/// work stands, so reconciliation (close / replace / drop) is the duty, not grinding on
/// every open item. A task that changed should change the list with it.
const TODO_DRIVE_RULES: &str = "\n\
- The MOMENT you START an item: `todowrite` with `{\"action\":\"update\",\"id\":<id>,\"status\":\"in_progress\"}`.\n\
- The MOMENT you FINISH an item: `todowrite` with `{\"action\":\"update\",\"id\":<id>,\"status\":\"completed\"}` (do not leave a done item showing incomplete).\n\
- Update ONE item at a time (the `{\"action\":...}` shape) — do NOT resend the whole `todos` list for a single status change (the full list is only for the initial plan or a full re-plan).\n\
- Keep the list TRUE as the work moves: an item you finished is marked completed, an item the task outgrew is replaced or dropped (`todowrite` with the new full list), and an item still ahead stays open. If the work changed shape, change the list with it — a stale or inflated list is worse than a short one. Stopping is allowed; stopping with a list that no longer matches reality is not.";

/// True iff the model's most recent tool-using action was a FULL `todowrite` list
/// (re)plan, as opposed to a single `todo` status update or a non-todo action. Used to
/// ride [`TODO_DRIVE_RULES`] only right after a (re)plan — the round where the model
/// most needs the "how to update as you go" guidance — instead of every round.
fn just_wrote_full_list(messages: &[Message]) -> bool {
    messages
        .iter()
        .rev()
        .find(|m| !m.tool_calls.is_empty())
        .is_some_and(|m| {
            m.tool_calls
                .iter()
                .any(|c| c.name == "todowrite" && is_todo_plan(&c.arguments))
        })
}

#[async_trait]
impl LifecycleHooks for TodoHook {
    async fn pre_request(&self, messages: &mut Vec<Message>, ctx: &TurnCtx) {
        let current = current_todos(messages, || self.sidecar(ctx));
        // Persist as soon as the list moves, not only at turn end. A compaction later
        // in THIS turn can drain the call that wrote it (a single long turn is split,
        // see `recent_keep_boundary_splitting`); with the sidecar still one turn behind,
        // the turn's remaining updates were then laid, by index, over the previous
        // turn's plan — the model was shown, and turn end saved, a mix of the two.
        if let Some(current) = current.as_ref() {
            self.persist_if_ahead(current, messages.len(), ctx);
        }
        *self.shown.lock().unwrap_or_else(|e| e.into_inner()) = Some(
            current
                .as_ref()
                .map(|c| c.items.clone())
                .unwrap_or_default(),
        );
        let Some(CurrentTodos {
            items: todos,
            through,
            source_seqs,
        }) = current
        else {
            return;
        };
        if todos.is_empty() {
            return;
        }
        // ASCII-safe body (the model doesn't need glyph prettiness; the TUI renders
        // the pretty version). Tail-append so the cached prefix is preserved.
        // Header, status line and list ride EVERY round; the static drive rules ride
        // ONLY right after a (re)plan, to stop wasting cache re-sending constant
        // guidance every execution round.
        let rules = if just_wrote_full_list(messages) {
            TODO_DRIVE_RULES
        } else {
            ""
        };
        let status = todo_status_line(&todos)
            .map(|s| format!("\n{s}"))
            .unwrap_or_default();
        let note = todo_quiet_note(&todos, quiet_steps(messages))
            .map(|n| format!(" {n}"))
            .unwrap_or_default();
        // Only an actively managed plan gets this guidance. A persisted list
        // from an earlier execution cannot turn a new question into old work.
        let continuity =
            if through.is_some_and(|position| position.turn != 0 && position.turn == ctx.turn_id) {
                format!("\n{TODO_STEERING_GUIDANCE}")
            } else {
                String::new()
            };
        let source_note = if source_seqs.is_empty()
            || todos
                .iter()
                .all(|todo| todo.status == TodoStatus::Completed)
        {
            String::new()
        } else {
            format!("\nOriginal guidance: user-message sequences {source_seqs:?}. Use todo_sources action=read with source_seq to retrieve original text as needed. Historical references do not override newer instructions or grant permission to execute patches.")
        };
        let body = format!(
            "{TODO_LIST_HEADER}{rules}{continuity}{source_note}\n{status}{note}\n{}",
            render_todos_numbered(&todos, false)
        );
        messages.push(synthetic_system_reminder(&body));
    }

    /// The model wants to stop. If the task list still has OPEN items (pending or in_progress),
    /// inject a nudge to close them out (or keep working) and continue the turn — the gap where
    /// a weak model finishes the last item's work but forgets the final `todo update`, or ends
    /// a reply on the step it was about to take. At most [`MAX_COMPLETION_NUDGES`] per
    /// execution, a further one only after the model did work since the last, and never
    /// on a reply that asks the person something; `None` otherwise lets it stop.
    ///
    /// The list is the one this round's request showed (see `shown`); a driver
    /// that stops without a request having been made folds the conversation.
    async fn offer_continuation(&self, convo: &Conversation) -> Option<String> {
        let shown = self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let todos = shown.unwrap_or_else(|| derive_current_todos(&convo.messages));
        let has_open = todos.iter().any(|t| t.status != TodoStatus::Completed);
        // A person saying "继续" ("continue") resumes the plan the last turn left
        // open. Without this, the new execution has no todo call of its own, the
        // nudge never comes, and a weak model answers with one sentence and stops
        // again on every repeat.
        let carries_task = managed_todos_this_turn(convo) || person_resumes_the_plan(convo);
        if !has_open
            || !carries_task
            || stops_on_a_question(convo)
            || !completion_nudge_allowed(convo)
        {
            return None;
        }
        Some(TODO_COMPLETION_NUDGE.to_string())
    }

    /// Turn ended: persist the CURRENT todo list to the session sidecar so a later
    /// compaction (which drains the transcript's todowrite calls) can't erase the
    /// list the model / vscode panel rely on (issue #1503). Best-effort, and only
    /// when there is a list (see [`current_todos`]; a session that never planned
    /// has nothing to persist). What is written is the list as the model saw it —
    /// after a compaction, the previous sidecar with this turn's updates on top —
    /// so a second compaction does not roll those updates back.
    /// `ctx.session_id` is `None` for headless drivers — nothing to key the file on.
    async fn turn_complete(&self, convo: &Conversation, _reason: &StopReason, ctx: &TurnCtx) {
        let Some(working_dir) = self.working_dir.as_deref() else {
            return;
        };
        let Some(session_id) = ctx.session_id.as_deref() else {
            return;
        };
        // An explicitly emptied list is written too: left unwritten, the sidecar would
        // keep the list from before the clear and hand it back after a compaction.
        let Some(current) = current_todos(&convo.messages, || self.sidecar(ctx)) else {
            return;
        };
        let _ = working_dir;
        if let Some(sessions) = self.sessions() {
            write_sidecar(&sessions, session_id, &current, convo.messages.len());
        }
    }
}

impl TodoHook {
    /// The session's persisted todo sidecar, when there is a session to key it on.
    fn sidecar(&self, ctx: &TurnCtx) -> Option<TodoSidecar> {
        read_sidecar(self.sessions().as_ref(), ctx)
    }

    /// Write `current` to the sidecar when it reflects a todo call the sidecar does
    /// not (see [`sidecar_is_behind`]). Mid-turn, so best-effort like the turn-end write.
    ///
    /// Known limit, the same one [`current_todos`] documents for a completed turn: a
    /// turn that is later undone may already have been written here, and nothing in a
    /// compacted transcript tells its calls apart from ones that stand.
    fn persist_if_ahead(&self, current: &CurrentTodos, message_count: usize, ctx: &TurnCtx) {
        let Some(working_dir) = self.working_dir.as_deref() else {
            return;
        };
        let Some(session_id) = ctx.session_id.as_deref() else {
            return;
        };
        let persisted = self.sidecar(ctx).and_then(|sidecar| sidecar.through);
        let _ = working_dir;
        if sidecar_is_behind(current, persisted) {
            if let Some(sessions) = self.sessions() {
                write_sidecar(&sessions, session_id, current, message_count);
            }
        }
    }
}

/// Whether the list the transcript yields reflects a todo call made after the last one
/// the sidecar reflects. A list with no positioned call (records from before positions)
/// is never "ahead": there is nothing to compare, so it waits for turn end as before.
fn sidecar_is_behind(current: &CurrentTodos, persisted: Option<TodoCallPosition>) -> bool {
    match (current.through, persisted) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(now), Some(then)) => now > then,
    }
}

fn write_sidecar(
    manager: &SessionManager,
    session_id: &str,
    current: &CurrentTodos,
    message_count: usize,
) {
    let items: Vec<TodoSidecarItem> = current
        .items
        .iter()
        .map(|t| TodoSidecarItem {
            content: t.content.clone(),
            status: todo_status_str(&t.status).to_string(),
        })
        .collect();
    let _ = manager.write_todo_sidecar_with_sources(
        session_id,
        &items,
        message_count,
        current.through,
        &current.source_seqs,
    );
}

/// The session's persisted todo sidecar, when there is a session to key it on.
fn read_sidecar(manager: Option<&SessionManager>, ctx: &TurnCtx) -> Option<TodoSidecar> {
    let session_id = ctx.session_id.as_deref()?;
    manager?.read_todo_sidecar(session_id).ok()?
}

/// The task list as it stands, and where the last todo call it reflects was made.
struct CurrentTodos {
    source_seqs: Vec<u64>,
    items: Vec<TodoItem>,
    through: Option<TodoCallPosition>,
}

/// Where `call` was made, when its message carries the kernel's turn stats. A message
/// without them (`turn_id` 0 is a record from before they existed) has no position.
fn position(call: &ActiveTodoCall<'_>) -> Option<TodoCallPosition> {
    let meta = call.meta.filter(|meta| meta.turn_id > 0)?;
    Some(TodoCallPosition {
        turn: meta.turn_id,
        round: meta.round,
        index: u32::try_from(call.index).unwrap_or(u32::MAX),
    })
}

/// The current task list: the transcript's todo calls, over the session's sidecar when
/// the transcript no longer holds a plan. `None` when there is no list at all.
///
/// A plan in the transcript is authoritative — including an empty one, which is the list
/// being cleared, not the list being absent. Only when compaction has drained the plan
/// (issue #1503) is the sidecar the baseline, and the updates the transcript still carries
/// are laid over it rather than dropped. Folded on their own they name ids an empty list
/// does not have and come to nothing, so the model was shown the sidecar's list from the
/// last completed turn: it marked #3 completed, still saw `[~]`, sent the same update
/// again, and was stopped by the tool-loop guard for repeating itself. A cleared list fell
/// back to the same stale sidecar and was cleared again for the same reason.
///
/// Only the calls made after the sidecar's `through` are laid over it — by position, not
/// by call id (see [`TodoCallPosition`]). Calls at or before it are already in the list: a
/// compaction kept them, or an undo left them behind while taking later ones away, and
/// applying them again would append each `add` a second time. A call with no position is
/// from a record older than positions and is treated the same way. A sidecar with no
/// `through` (written before it existed) takes every call.
///
/// Known limit: an undo that takes back a turn whose calls the sidecar already reflects
/// leaves those calls' effect in the list — nothing in the transcript tells an undone turn
/// from a compacted one.
///
/// `sidecar` is read only when the transcript holds no plan.
fn current_todos(
    messages: &[Message],
    sidecar: impl FnOnce() -> Option<TodoSidecar>,
) -> Option<CurrentTodos> {
    let calls = active_todo_calls(messages);
    let last = calls.iter().filter_map(position).max();
    if calls.iter().any(|c| is_todo_plan(&c.call.arguments)) {
        let items = reduce_todos(
            calls
                .iter()
                .map(|c| (c.call.name.as_str(), c.call.arguments.as_str())),
        );
        return Some(CurrentTodos {
            items,
            through: last,
            source_seqs: calls
                .iter()
                .rev()
                .find(|call| is_todo_plan(&call.call.arguments))
                .and_then(|call| serde_json::from_str(&call.call.arguments).ok())
                .and_then(|value| {
                    atomcode_capabilities::tools::todo_sources::source_seqs(&value).ok()
                })
                .unwrap_or_default(),
        });
    }
    let (mut items, through, source_seqs) = match sidecar() {
        Some(sidecar) => {
            let items = sidecar
                .todos
                .into_iter()
                .map(|item| TodoItem {
                    content: item.content,
                    status: parse_todo_status(&item.status),
                })
                .collect();
            let sources = sidecar.source_seqs;
            (
                items,
                sidecar.through,
                if sources.len() <= 4 && sources.iter().all(|seq| *seq > 0) {
                    sources
                } else {
                    vec![]
                },
            )
        }
        None if calls.is_empty() => return None,
        None => (Vec::new(), None, Vec::new()),
    };
    for call in &calls {
        let newer = match through {
            None => true,
            Some(through) => position(call).is_some_and(|at| at > through),
        };
        if newer {
            apply_todo_action(&mut items, &call.call.arguments);
        }
    }
    Some(CurrentTodos {
        source_seqs,
        items,
        through: last.max(through),
    })
}

/// Project a persisted session's todo state at the snapshot boundary. An empty
/// list is a valid state. A sidecar from a later turn may already have been
/// written while a live subscriber is still replaying that turn's events.
pub fn session_todo_state(
    snapshot: &SessionSnapshot,
    manager: &SessionManager,
    id: &str,
) -> Option<Vec<TodoSidecarItem>> {
    let todos = current_todos(&snapshot.messages, || {
        let sidecar = manager.read_todo_sidecar(id).ok()??;
        let turn = snapshot.turn_counter;
        if sidecar.through.is_some_and(|position| position.turn > turn) {
            let baseline = sidecar.baseline?;
            if baseline
                .through
                .is_some_and(|position| position.turn > turn)
            {
                return None;
            }
            return Some(TodoSidecar {
                todos: baseline.todos,
                through: baseline.through,
                ..Default::default()
            });
        }
        Some(sidecar)
    })?;
    Some(
        todos
            .items
            .into_iter()
            .map(|item| TodoSidecarItem {
                content: item.content,
                status: todo_status_str(&item.status).to_owned(),
            })
            .collect(),
    )
}

/// Read-only recap projection. Preserve unknown/unavailable instead of inventing
/// an empty list; a retained full plan does not need the sidecar at all.
pub(crate) fn recap_todos(
    messages: &[Message],
    session: Option<(&SessionManager, &str)>,
) -> crate::recap::TaskState {
    let mut unavailable = false;
    let current = current_todos(messages, || {
        let (manager, id) = session?;
        match manager.read_todo_sidecar(id) {
            Ok(sidecar) => sidecar,
            Err(_) => {
                unavailable = true;
                None
            }
        }
    });
    if unavailable {
        Err(())
    } else {
        Ok(current.map(|current| current.items))
    }
}

/// Informational resume display, using the same fold as the live task list.
/// It neither changes task status nor asks the agent to execute anything.
pub(crate) fn recovery_task_summary(
    messages: &[Message],
    manager: &SessionManager,
    id: &str,
) -> Option<String> {
    let mut unavailable = false;
    let current = current_todos(messages, || match manager.read_todo_sidecar(id) {
        Ok(sidecar) => sidecar,
        Err(_) => {
            unavailable = true;
            None
        }
    });
    if unavailable {
        return Some(t(Msg::RecoveryTasksUnavailable).into_owned());
    }
    let current = current?;
    let count = |status| {
        current
            .items
            .iter()
            .filter(|item| item.status == status)
            .count()
    };
    let completed = count(TodoStatus::Completed);
    let active = count(TodoStatus::InProgress);
    let pending = count(TodoStatus::Pending);
    let mut summary = t(Msg::RecoveryTasks {
        completed,
        active,
        pending,
    })
    .into_owned();
    let open = current
        .items
        .iter()
        .filter(|item| item.status == TodoStatus::InProgress)
        .chain(
            current
                .items
                .iter()
                .filter(|item| item.status == TodoStatus::Pending),
        );
    for item in open.take(4) {
        let label: String = item
            .content
            .chars()
            .filter(|ch| !ch.is_control())
            .take(80)
            .collect();
        summary.push('\n');
        summary.push_str(&t(if item.status == TodoStatus::InProgress {
            Msg::RecoveryTaskActive { task: &label }
        } else {
            Msg::RecoveryTaskPending { task: &label }
        }));
    }
    if active + pending > 4 {
        summary.push('\n');
        summary.push_str(&t(Msg::RecoveryTasksMore {
            n: active + pending - 4,
        }));
    }
    Some(summary)
}

/// Map the canonical sidecar status strings back to [`TodoStatus`].
fn parse_todo_status(status: &str) -> TodoStatus {
    match status {
        "in_progress" => TodoStatus::InProgress,
        "completed" => TodoStatus::Completed,
        _ => TodoStatus::Pending,
    }
}

/// Canonical sidecar status string for a [`TodoStatus`] (matches the vscode
/// frontend's `pending` / `in_progress` / `completed`).
fn todo_status_str(status: &TodoStatus) -> &'static str {
    match status {
        TodoStatus::Pending => "pending",
        TodoStatus::InProgress => "in_progress",
        TodoStatus::Completed => "completed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::hook::{LifecycleHooks, TurnCtx};
    use atomcode_kernel::message::{Message, Role};
    use atomcode_kernel::tool::ToolCall;

    fn todowrite_msg(args: &str) -> Message {
        Message::assistant(
            "",
            vec![ToolCall {
                id: "1".into(),
                name: "todowrite".into(),
                arguments: args.into(),
            }],
        )
    }

    fn todo_update_msg(args: &str) -> Message {
        Message::assistant(
            "",
            vec![ToolCall {
                id: "u".into(),
                name: "todo".into(),
                arguments: args.into(),
            }],
        )
    }

    #[tokio::test]
    async fn adaptive_receipts_preserve_the_full_plan_reminder_and_task_identity() {
        use atomcode_capabilities::tools::{
            todo::{parse_todos, render_todos_numbered},
            TodoTool,
        };
        use atomcode_kernel::tool::{Tool, ToolContext};
        for count in [1, 20] {
            let tasks: Vec<_> = (1..=count)
                .map(|id| {
                    serde_json::json!({
                        "content":format!("verify parser behavior {id}"), "status":"pending"
                    })
                })
                .collect();
            let args = serde_json::json!({"todos":tasks}).to_string();
            let tool_ctx = ToolContext {
                working_dir: "/fixture".into(),
                cancel: tokio_util::sync::CancellationToken::new(),
                progress: Default::default(),
                requester: None,
            };
            let result = TodoTool::new().execute(&args, &tool_ctx).await;
            assert!(!result.is_error);
            assert_eq!(result.content.starts_with("Plan updated:"), count == 20);
            let legacy = render_todos_numbered(&parse_todos(&args).unwrap(), false);
            let mut reminders = Vec::new();
            for receipt in [legacy, result.content] {
                let mut messages = vec![
                    Message::user("implement the complete plan"),
                    todowrite_msg(&args),
                    Message::tool_result("1", receipt, false),
                ];
                TodoHook::default()
                    .pre_request(&mut messages, &TurnCtx::default())
                    .await;
                let reminder = messages.last().unwrap().text.clone();
                for id in 1..=count {
                    assert!(reminder.contains(&format!("{id}. verify parser behavior {id}")));
                }
                reminders.push(reminder);
            }
            assert_eq!(
                reminders[0], reminders[1],
                "the request's authoritative plan must not depend on receipt wording"
            );
        }
    }

    #[tokio::test]
    async fn drive_rules_ride_only_after_a_full_write_not_a_single_update() {
        let list = r#"{"todos":[{"content":"step one","status":"in_progress"},{"content":"step two","status":"pending"}]}"#;
        // Right after a full (re)plan: the drive rules ARE included.
        let mut fresh = vec![Message::user("go"), todowrite_msg(list)];
        TodoHook::default()
            .pre_request(&mut fresh, &TurnCtx::default())
            .await;
        let after_plan = fresh.last().unwrap().text.clone();
        assert!(
            after_plan.contains("The MOMENT you START"),
            "rules must ride the (re)plan round:\n{after_plan}"
        );
        assert!(
            after_plan.contains("step one"),
            "list present on plan round"
        );

        // An execution round whose most recent action was a single `todo` update: the
        // rules are OMITTED (cache win), but the header + list still ride every round.
        let mut exec = vec![
            Message::user("go"),
            todowrite_msg(list),
            todo_update_msg(r#"{"action":"update","id":1,"status":"completed"}"#),
        ];
        TodoHook::default()
            .pre_request(&mut exec, &TurnCtx::default())
            .await;
        let after_update = exec.last().unwrap().text.clone();
        assert!(
            !after_update.contains("The MOMENT you START"),
            "drive rules must NOT repeat on execution rounds:\n{after_update}"
        );
        assert!(
            after_update.contains(TODO_LIST_HEADER),
            "list header still rides every round:\n{after_update}"
        );

        // The merged `todowrite` tool also accepts incremental action arguments.
        // Tool name alone must not misclassify that shape as a full re-plan.
        let mut merged_update = vec![
            Message::user("go"),
            todowrite_msg(list),
            todowrite_msg(r#"{"action":"update","id":1,"status":"completed"}"#),
        ];
        TodoHook::default()
            .pre_request(&mut merged_update, &TurnCtx::default())
            .await;
        assert!(
            !merged_update
                .last()
                .unwrap()
                .text
                .contains("The MOMENT you START"),
            "incremental todowrite shape must not repeat drive rules"
        );
    }

    #[test]
    fn recovery_summary_uses_the_live_task_fold_and_prioritizes_open_work() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let messages = vec![todowrite_msg(
            r#"{"todos":[{"content":"read source","status":"completed"},{"content":"apply fix","status":"in_progress"},{"content":"run tests","status":"pending"}]}"#,
        )];
        let summary = recovery_task_summary(&messages, &manager, "recovery").unwrap();
        assert!(
            summary.contains("1 completed, 1 in progress, 1 pending"),
            "{summary}"
        );
        assert!(
            summary.contains("in progress: apply fix") && summary.contains("pending: run tests")
        );
        assert!(
            !summary.contains("read source"),
            "completed task bodies are not repeated"
        );
    }

    #[test]
    fn recovery_summary_uses_the_compacted_sidecar_and_bounds_task_previews() {
        let root = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(root.path().join("0123456789abcdef"));
        let items: Vec<_> = (0..7)
            .map(|i| TodoSidecarItem {
                content: format!("{i}\x1b{}", "字".repeat(120)),
                status: if i == 6 { "in_progress" } else { "pending" }.into(),
            })
            .collect();
        manager
            .write_todo_sidecar("recovery", &items, 0, None)
            .unwrap();
        let summary = recovery_task_summary(&[], &manager, "recovery").unwrap();
        assert!(
            summary.contains("0 completed, 1 in progress, 6 pending"),
            "{summary}"
        );
        assert_eq!(
            summary
                .lines()
                .filter(|line| line.starts_with("- "))
                .count(),
            4
        );
        assert!(summary
            .lines()
            .nth(1)
            .unwrap()
            .starts_with("- in progress: 6"));
        assert!(summary.contains("3 more unfinished"));
        assert!(!summary.contains('\x1b'));
        assert!(summary.chars().count() < 500, "{summary}");
        std::fs::write(manager.todo_sidecar_path("recovery").unwrap(), "broken").unwrap();
        assert!(recovery_task_summary(&[], &manager, "recovery")
            .unwrap()
            .contains("unavailable"));
    }

    // ---- the status line: stated, never a demand to check -------------------------------

    fn item(content: &str, status: TodoStatus) -> TodoItem {
        TodoItem {
            content: content.into(),
            status,
        }
    }

    /// The words that turned the per-round tail into something to answer. A demand to
    /// check before every action is a demand to be seen checking: deepseek-flash replied
    /// "Pointer is accurate — still #6" to it in up to 45% of its rounds.
    const DEMANDS_A_CHECK: [&str; 5] = [
        "reconcile",
        "pointer",
        "Before your NEXT action",
        "Before you act",
        "FIRST",
    ];

    async fn tail_for(list: &str) -> String {
        let mut msgs = vec![
            Message::user("do it"),
            todowrite_msg(list),
            // An ordinary execution round: the drive rules are not riding.
            Message::assistant(
                "",
                vec![ToolCall {
                    id: "r".into(),
                    name: "read_file".into(),
                    arguments: "{}".into(),
                }],
            ),
        ];
        TodoHook::default()
            .pre_request(&mut msgs, &TurnCtx::default())
            .await;
        msgs.last().unwrap().text.clone()
    }

    #[tokio::test]
    async fn the_tail_states_where_the_list_stands_and_asks_for_no_check() {
        for (state, list) in [
            (
                "a task in progress",
                r#"{"todos":[{"content":"first","status":"completed"},{"content":"do the thing","status":"in_progress"},{"content":"later","status":"pending"}]}"#,
            ),
            (
                "open items, none in progress",
                r#"{"todos":[{"content":"first","status":"completed"},{"content":"second","status":"pending"}]}"#,
            ),
        ] {
            let text = tail_for(list).await;
            for demand in DEMANDS_A_CHECK {
                assert!(
                    !text.contains(demand),
                    "{state}: the tail must state the list, not demand a check ({demand:?}): {text}"
                );
            }
            assert!(
                text.contains(TODO_LIST_HEADER),
                "{state}: and it says the list needs no comment: {text}"
            );
        }
    }

    #[test]
    fn the_status_line_names_the_item_in_progress() {
        let todos = vec![
            item("first", TodoStatus::Completed),
            item("do the thing", TodoStatus::InProgress),
            item("later", TodoStatus::Pending),
        ];
        let s = todo_status_line(&todos).expect("in_progress → status line");
        assert!(s.contains("#2"), "the 1-based id: {s}");
        assert!(s.contains("do the thing"), "the title: {s}");
    }

    #[test]
    fn the_status_line_says_when_nothing_is_in_progress() {
        let todos = vec![
            item("first", TodoStatus::Completed),
            item("second", TodoStatus::Pending),
        ];
        let s = todo_status_line(&todos).expect("open + nothing in progress → status line");
        assert!(s.contains("Nothing is marked in progress"), "{s}");
        assert!(s.contains('1'), "and how many are open: {s}");
    }

    #[test]
    fn a_settled_list_has_no_status_line() {
        let todos = vec![
            item("a", TodoStatus::Completed),
            item("b", TodoStatus::Completed),
        ];
        assert!(todo_status_line(&todos).is_none());
    }

    #[tokio::test]
    async fn the_status_line_sits_between_the_header_and_the_list() {
        let text = tail_for(r#"{"todos":[{"content":"step one","status":"in_progress"}]}"#).await;
        let header = text.find(TODO_LIST_HEADER).expect("header");
        let status = text.find("In progress: #1").expect("status line");
        let list = text.find("1. step one").expect("list");
        assert!(header < status && status < list, "{text}");
    }

    // ---- once per stretch of silence ----------------------------------------------------

    fn step() -> Message {
        Message::assistant(
            "",
            vec![ToolCall {
                id: "s".into(),
                name: "read_file".into(),
                arguments: "{}".into(),
            }],
        )
    }

    const DOING: &str = r#"{"todos":[{"content":"read the parser","status":"in_progress"},{"content":"fix the parser","status":"pending"}]}"#;

    async fn tail(mut msgs: Vec<Message>) -> String {
        TodoHook::default()
            .pre_request(&mut msgs, &TurnCtx::default())
            .await;
        msgs.last().unwrap().text.clone()
    }

    fn after_plan(steps: usize) -> Vec<Message> {
        let mut msgs = vec![Message::user("fix the parser"), todowrite_msg(DOING)];
        msgs.extend((0..steps).map(|_| step()));
        msgs
    }

    const NOTE: &str = "has not moved for a few steps";

    #[tokio::test]
    async fn a_quiet_list_is_named_once_not_every_round() {
        let said: Vec<usize> = {
            let mut said = Vec::new();
            for steps in 0..=8 {
                if tail(after_plan(steps)).await.contains(NOTE) {
                    said.push(steps);
                }
            }
            said
        };
        assert_eq!(
            said,
            vec![TODO_QUIET_STEPS],
            "eight quiet steps: the note rides exactly one request"
        );
        let text = tail(after_plan(TODO_QUIET_STEPS)).await;
        assert!(
            text.contains("#1") && text.contains("that is fine"),
            "{text}"
        );
        let note = todo_quiet_note(
            &[item("read the parser", TodoStatus::InProgress)],
            TODO_QUIET_STEPS,
        )
        .unwrap();
        assert!(
            !note.contains(&format!("{TODO_QUIET_STEPS} steps")),
            "a long task is not late — no step count: {note}"
        );
    }

    #[tokio::test]
    async fn touching_the_list_starts_a_new_stretch() {
        let mut msgs = after_plan(5);
        msgs.push(todo_update_msg(
            r#"{"action":"update","id":1,"status":"completed"}"#,
        ));
        msgs.push(todo_update_msg(
            r#"{"action":"update","id":2,"status":"in_progress"}"#,
        ));
        msgs.extend((0..TODO_QUIET_STEPS).map(|_| step()));
        let text = tail(msgs).await;
        assert!(
            text.contains(NOTE) && text.contains("#2"),
            "the new stretch is about the item it moved to: {text}"
        );
    }

    #[tokio::test]
    async fn the_person_speaking_starts_a_new_stretch_and_a_note_does_not() {
        // Five quiet steps last turn, then the person says something: two steps into
        // the new turn is not three.
        let mut msgs = after_plan(5);
        msgs.push(Message::assistant("done for now", vec![]));
        msgs.push(Message::user("and the lexer?"));
        msgs.extend((0..2).map(|_| step()));
        assert!(!tail(msgs.clone()).await.contains(NOTE));
        // An injected note in between is not the person: it does not reset the count.
        msgs.push(synthetic_system_reminder("Current date: 2026-09-23 (Wed)"));
        msgs.push(step());
        assert!(tail(msgs).await.contains(NOTE));
    }

    #[test]
    fn session_todo_state_recovers_compacted_plans_and_excludes_future_writes() {
        let dir = tempfile::tempdir().unwrap();
        let manager = SessionManager::with_root(dir.path());
        let id = "session";
        let item = TodoSidecarItem {
            content: "retained task".into(),
            status: "in_progress".into(),
        };
        let position = |turn| TodoCallPosition {
            turn,
            round: 1,
            index: 0,
        };
        let mut snapshot = SessionSnapshot::new(Vec::new());
        snapshot.turn_counter = 3;
        assert!(session_todo_state(&snapshot, &manager, id).is_none());
        manager
            .write_todo_sidecar(id, &[item], 10, Some(position(3)))
            .unwrap();
        assert_eq!(
            session_todo_state(&snapshot, &manager, id).unwrap()[0].content,
            "retained task"
        );
        manager
            .write_todo_sidecar(id, &[], 11, Some(position(4)))
            .unwrap();
        assert_eq!(
            session_todo_state(&snapshot, &manager, id).unwrap().len(),
            1
        );
        snapshot.turn_counter = 4;
        assert!(session_todo_state(&snapshot, &manager, id)
            .unwrap()
            .is_empty());
    }

    #[tokio::test]
    async fn injects_reminder_when_list_present() {
        let mut msgs = vec![
            Message::user("do the thing"),
            todowrite_msg(r#"{"todos":[{"content":"step one","status":"in_progress"}]}"#),
        ];
        let before = msgs.len();
        TodoHook::default()
            .pre_request(&mut msgs, &TurnCtx::default())
            .await;
        assert_eq!(msgs.len(), before + 1, "one reminder appended");
        let last = &msgs[msgs.len() - 1];
        assert_eq!(last.role, Role::User);
        assert!(last.synthetic, "runtime reminders must carry provenance");
        assert!(last.text.contains("system-reminder"), "{}", last.text);
        assert!(last.text.contains("step one"), "{}", last.text);
    }

    #[tokio::test]
    async fn original_guidance_is_anchored_by_reference_and_retained_after_compaction() {
        let args =
            r#"{"todos":[{"content":"fix boundary","status":"in_progress"}],"source_seqs":[7,12]}"#;
        let mut messages = vec![
            Message::user("RAW PATCH MUST NOT BE REPEATED"),
            todowrite_msg(args),
        ];
        TodoHook::default()
            .pre_request(&mut messages, &TurnCtx::default())
            .await;
        let reminder = &messages.last().unwrap().text;
        assert!(reminder.contains("[7, 12]"));
        assert!(reminder.contains("todo_sources"));
        assert!(!reminder.contains("RAW PATCH"));
        let mut baseline = sidecar_of(&[("fix boundary", "in_progress")], Some(at(1, 1)));
        baseline.source_seqs = vec![7, 12];
        let restored = current_todos(&[], || Some(baseline)).unwrap();
        assert_eq!(restored.source_seqs, vec![7, 12]);
        let mut cancelled_cache = sidecar_of(&[("fix boundary", "in_progress")], Some(at(1, 1)));
        cancelled_cache.source_seqs = vec![7, 12];
        let cancelled =
            current_todos(&[Message::user_interruption()], || Some(cancelled_cache)).unwrap();
        assert_eq!(cancelled.source_seqs, vec![7, 12]);
        assert_eq!(cancelled.items[0].status, TodoStatus::InProgress);
        let replaced = current_todos(
            &[todowrite_msg(
                r#"{"todos":[{"content":"new work","status":"pending"}]}"#,
            )],
            || panic!("full plan supersedes cache"),
        )
        .unwrap();
        assert!(replaced.source_seqs.is_empty());
        let mut completed = vec![todowrite_msg(
            r#"{"todos":[{"content":"fix boundary","status":"completed"}],"source_seqs":[7]}"#,
        )];
        TodoHook::default()
            .pre_request(&mut completed, &TurnCtx::default())
            .await;
        assert!(!completed
            .last()
            .unwrap()
            .text
            .contains("Original guidance:"));
    }

    #[test]
    fn a_failed_reused_call_id_does_not_hide_a_later_source_batch() {
        let first =
            r#"{"todos":[{"content":"first fix","status":"in_progress"}],"source_seqs":[1]}"#;
        let second =
            r#"{"todos":[{"content":"second fix","status":"in_progress"}],"source_seqs":[8]}"#;
        let messages = vec![
            todo_call("reused", 1, 1, first),
            Message::tool_result("reused", "ok", false),
            todo_call("reused", 2, 1, second),
            Message::tool_result("reused", "rejected", true),
            todo_call("reused", 2, 2, second),
            Message::tool_result("reused", "ok", false),
        ];
        let current =
            current_todos(&messages, || panic!("latest successful plan is present")).unwrap();
        assert_eq!(current.source_seqs, vec![8]);
        assert_eq!(current.items[0].content, "second fix");
        let previous =
            current_todos(&messages[..4], || panic!("first plan is still valid")).unwrap();
        assert_eq!(previous.source_seqs, vec![1]);
    }

    #[tokio::test]
    async fn no_injection_when_no_list() {
        let mut msgs = vec![Message::user("hi"), Message::assistant("hello", vec![])];
        let before = msgs.len();
        TodoHook::default()
            .pre_request(&mut msgs, &TurnCtx::default())
            .await;
        assert_eq!(msgs.len(), before, "empty list → no injection");
    }

    #[tokio::test]
    async fn auto_prefers_deepseek_v4_flash_on_each_new_task() {
        let hook = TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto);
        let mut msgs = vec![Message::user("analyze and fix this")];
        hook.pre_request(
            &mut msgs,
            &TurnCtx {
                round: 1,
                ..Default::default()
            },
        )
        .await;
        assert!(msgs.last().unwrap().text.contains("todowrite"));
    }

    #[tokio::test]
    async fn auto_policy_is_resolved_again_for_a_model_generation() {
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let mut ordinary = vec![Message::user("analyze and fix this")];
        TodoEagerHook::new("ordinary-model", "openai", TodoEagerness::Auto)
            .pre_request(&mut ordinary, &ctx)
            .await;
        assert_eq!(ordinary.len(), 1, "ordinary Auto stays quiet");

        let mut deepseek = vec![Message::user("analyze and fix this")];
        TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto)
            .pre_request(&mut deepseek, &ctx)
            .await;
        assert_eq!(deepseek.len(), 2, "new DeepSeek generation gets the nudge");
    }

    #[test]
    fn contains_word_gates_english_morphology_but_keeps_cjk_substrings() {
        // English word boundaries: `refactor` must not match inside `refactoring`,
        // but must match a real imperative.
        assert!(!contains_word("print the word refactoring", "refactor"));
        assert!(contains_word("please refactor this", "refactor"));
        // CJK has no word morphology and no whitespace; bilingual dev prompts glue
        // a CJK signal to an ASCII identifier. Those must still match as before.
        assert!(contains_word("请重构userservice模块", "重构"));
        assert!(contains_word("迁移到postgresql", "迁移"));
        assert!(contains_word("auth重构", "重构"));
    }

    #[tokio::test]
    async fn deepseek_auto_firm_nudges_complex_work_without_forcing_tool_choice() {
        // B: the weak-model complex path firms up the TEXT nudge but no longer
        // hard-forces the tool choice — that force was unsupported by DeepSeek V4
        // and dropped by the provider anyway, and forcing todos on small tasks
        // regressed efficiency for no measured quality gain. Keep the model's
        // judgment; only the explicit `always` policy hard-forces.
        let hook = TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto);
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let messages = vec![Message::user("重构会话运行时并设计清晰的模块边界")];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&messages, &mut options, &ctx)
            .await;
        assert_eq!(options.tool_choice, ToolChoice::Auto);

        let mut reminder = messages.clone();
        hook.pre_request(&mut reminder, &ctx).await;
        assert_eq!(reminder.len(), 2, "a firm plan reminder is still injected");
        assert!(reminder[1].text.contains("todowrite"));
        assert!(
            !reminder[1].text.contains("You MUST"),
            "firm, not a hard mandate"
        );
    }

    #[test]
    fn high_confidence_gate_ignores_a_complex_word_used_only_as_data() {
        // 021-style: the task is a simple lifetime fix that merely prints the word
        // "refactoring". Substring matching wrongly forced a plan; word-boundary
        // matching must not treat "refactoring" as a refactor request.
        let messages = vec![Message::user(
            "fix the lifetime error, then print the longest word (\"refactoring\")",
        )];
        assert!(!high_confidence_complex_engineering_request(&messages));
    }

    #[test]
    fn high_confidence_gate_matches_a_real_refactor_imperative() {
        let english = vec![Message::user("please refactor the auth module")];
        assert!(high_confidence_complex_engineering_request(&english));
        // Chinese has no word morphology; whole-word gating must not break it.
        let chinese = vec![Message::user("请重构代码并补充测试")];
        assert!(high_confidence_complex_engineering_request(&chinese));
    }

    #[tokio::test]
    async fn deepseek_auto_keeps_simple_requests_judgment_based() {
        let hook = TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto);
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let messages = vec![Message::user("解释这行代码")];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&messages, &mut options, &ctx)
            .await;
        assert_eq!(options.tool_choice, ToolChoice::Auto);
    }

    #[tokio::test]
    async fn deepseek_auto_respects_explicit_read_only_request() {
        let hook = TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto);
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let messages = vec![Message::user("解释一下当前架构，不要修改代码")];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&messages, &mut options, &ctx)
            .await;
        assert_eq!(options.tool_choice, ToolChoice::Auto);
    }

    #[tokio::test]
    async fn deepseek_auto_firm_nudges_mixed_request_with_scoped_read_only_clause() {
        // The scoped read-only clause must not suppress the complex-work detection
        // (so the firm reminder still fires), but the weak-model path no longer
        // hard-forces the tool choice.
        let hook = TodoEagerHook::new("deepseek-v4-flash", "openai", TodoEagerness::Auto);
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let messages = vec![Message::user("不要修改文档，但请重构代码并补充测试")];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&messages, &mut options, &ctx)
            .await;
        assert_eq!(options.tool_choice, ToolChoice::Auto);

        let mut reminder = messages.clone();
        hook.pre_request(&mut reminder, &ctx).await;
        assert_eq!(
            reminder.len(),
            2,
            "firm reminder fires despite read-only clause"
        );
        assert!(!reminder[1].text.contains("You MUST"));
    }

    #[tokio::test]
    async fn always_selects_todowrite_only_without_an_existing_list() {
        let hook = TodoEagerHook::new("any-model", "openai", TodoEagerness::Always);
        let ctx = TurnCtx {
            round: 1,
            ..Default::default()
        };
        let messages = vec![Message::user("do several things")];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&messages, &mut options, &ctx)
            .await;
        assert_eq!(
            options.tool_choice,
            ToolChoice::Specific("todowrite".into())
        );

        let mut closing_options = ChatOptions {
            tool_choice: ToolChoice::None,
            ..Default::default()
        };
        hook.pre_request_options(&messages, &mut closing_options, &ctx)
            .await;
        assert_eq!(
            closing_options.tool_choice,
            ToolChoice::None,
            "explicit text-only closing must take precedence over eager planning"
        );

        let with_list = vec![
            Message::user("continue"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"pending"}]}"#),
        ];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&with_list, &mut options, &ctx)
            .await;
        assert_eq!(options.tool_choice, ToolChoice::Auto);

        let completed_list = vec![
            Message::user("finish old task"),
            todowrite_msg(r#"{"todos":[{"content":"old","status":"completed"}]}"#),
            Message::user("start a different task"),
        ];
        let mut options = ChatOptions::default();
        hook.pre_request_options(&completed_list, &mut options, &ctx)
            .await;
        assert_eq!(
            options.tool_choice,
            ToolChoice::Specific("todowrite".into()),
            "a completed historical list must not suppress planning for a new task"
        );
    }

    #[test]
    fn always_degrades_explicitly_for_ollama() {
        let hook = TodoEagerHook::new("any-model", "ollama", TodoEagerness::Always);
        assert_eq!(hook.eagerness, TodoEagerness::Preferred);
    }

    #[test]
    fn always_remains_strict_for_supported_adapters() {
        let hook = TodoEagerHook::new("any-model", "openai", TodoEagerness::Always);
        assert_eq!(hook.eagerness, TodoEagerness::Always);
    }

    // ---- offer_continuation: close out the last item ---------------------------------------

    fn convo_of(msgs: Vec<Message>) -> Conversation {
        let mut c = Conversation::new();
        c.messages = msgs;
        c
    }

    #[tokio::test]
    async fn nudges_to_close_out_open_items_on_stop() {
        // The reported gap: the model produced its final summary but left an item open.
        let convo = convo_of(vec![
            Message::user("do the audit"),
            todowrite_msg(
                r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"in_progress"}]}"#,
            ),
            Message::assistant("here is the summary…", vec![]),
        ]);
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_some(),
            "open item on stop must nudge"
        );
    }

    #[tokio::test]
    async fn no_nudge_when_all_completed() {
        let convo = convo_of(vec![
            Message::user("do it"),
            todowrite_msg(
                r#"{"todos":[{"content":"a","status":"completed"},{"content":"b","status":"completed"}]}"#,
            ),
            Message::assistant("all done", vec![]),
        ]);
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_none(),
            "all completed → let it stop"
        );
    }

    #[tokio::test]
    async fn no_nudge_when_no_todos() {
        let convo = convo_of(vec![
            Message::user("hi"),
            Message::assistant("hi there", vec![]),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn no_nudge_when_list_untouched_this_turn() {
        // An open item lingers from a PRIOR turn, but this turn the model only answered a
        // question (no todo/todowrite call) → don't hijack the stop into a continuation.
        let convo = convo_of(vec![
            Message::user("plan it"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
            Message::assistant("planned", vec![]),
            Message::user("what does foo do?"),
            Message::assistant("foo does X.", vec![]),
        ]);
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_none(),
            "a stale open list not touched this turn must not force a continuation"
        );
    }

    fn reply_in_turn(turn: u64, text: &str) -> Message {
        let mut message = Message::assistant(text, vec![]);
        message.meta = Some(atomcode_kernel::message::MessageMeta {
            turn_id: turn,
            ..Default::default()
        });
        message
    }

    #[tokio::test]
    async fn a_steering_question_keeps_the_active_task() {
        let convo = convo_of(vec![
            Message::user("implement and verify"),
            todo_call(
                "plan",
                7,
                1,
                r#"{"todos":[{"content":"verify","status":"in_progress"}]}"#,
            ),
            Message::user("what does this function do?"),
            reply_in_turn(7, "It parses the input."),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_some());
    }

    #[tokio::test]
    async fn a_new_execution_does_not_revive_an_old_task() {
        let convo = convo_of(vec![
            Message::user("implement and verify"),
            todo_call(
                "plan",
                7,
                1,
                r#"{"todos":[{"content":"verify","status":"in_progress"}]}"#,
            ),
            reply_in_turn(7, "Waiting for approval."),
            Message::user("what does this function do?"),
            reply_in_turn(8, "It parses the input."),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn a_person_saying_continue_restarts_the_open_plan() {
        // Turn 7 stopped with an open item (waiting for the person). Turn 8 is the
        // person's "继续"; a weak model answers with one sentence and stops again.
        // The open plan is still the task they resumed, so it must be nudged on.
        for command in ["继续", "继续。", " Continue ", "go on!"] {
            let convo = convo_of(vec![
                Message::user("implement and verify"),
                todo_call(
                    "plan",
                    7,
                    1,
                    r#"{"todos":[{"content":"first","status":"completed"},{"content":"second","status":"pending"}]}"#,
                ),
                reply_in_turn(7, "First is done. Shall I carry on?"),
                Message::user(command),
                reply_in_turn(8, "好的，继续处理剩余任务。"),
            ]);
            assert!(
                TodoHook::default()
                    .offer_continuation(&convo)
                    .await
                    .is_some(),
                "saying `{command}` must resume the open plan instead of stopping on one sentence"
            );
        }
    }

    /// "继续" is about what the person was last doing. Work of another kind in
    /// between means that is no longer the plan; talk, or a "继续" that forgot
    /// the list, does not.
    #[tokio::test]
    async fn saying_continue_after_other_work_does_not_bring_the_old_plan_back() {
        let worked = |turn: u64| {
            let mut m = todo_call("read", turn, 1, "{}");
            m.tool_calls[0].name = "read_file".into();
            m
        };
        for (between, works, resumes) in [
            ("先不管那个，改一下 README", true, false),
            ("第二项是什么意思？", false, true),
            ("继续", true, true),
        ] {
            let mut messages = vec![
                Message::user("implement and verify"),
                todo_call(
                    "plan",
                    7,
                    1,
                    r#"{"todos":[{"content":"first","status":"completed"},{"content":"second","status":"pending"}]}"#,
                ),
                reply_in_turn(7, "First is done. Shall I carry on?"),
                Message::user(between),
            ];
            if works {
                messages.push(worked(8));
                messages.push(Message::tool_result("read", "text", false));
            }
            messages.extend([
                reply_in_turn(8, "好的。"),
                Message::user("继续"),
                reply_in_turn(9, "好的，马上处理。"),
            ]);
            assert_eq!(
                TodoHook::default()
                    .offer_continuation(&convo_of(messages))
                    .await
                    .is_some(),
                resumes,
                "after `{between}`"
            );
        }
    }

    #[tokio::test]
    async fn a_new_batch_of_work_does_not_reuse_the_old_plan() {
        let convo = convo_of(vec![
            Message::user("implement and verify"),
            todo_call(
                "plan",
                7,
                1,
                r#"{"todos":[{"content":"verify","status":"in_progress"}]}"#,
            ),
            reply_in_turn(7, "Waiting for approval."),
            Message::user("start a different task"),
            reply_in_turn(8, "Sure."),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_none());
    }

    /// A six-item plan whose model stops after each item — with real tool work
    /// between stops — is nudged through every item, not cut off at the fourth
    /// stop. Completing an item starts the nudge allowance over.
    #[tokio::test]
    async fn a_long_multi_item_plan_is_not_cut_off_at_the_fourth_stop() {
        let mut convo = convo_of(vec![
            Message::user("do the whole batch"),
            todo_call(
                "plan",
                9,
                0,
                r#"{"todos":[
                    {"content":"item 1","status":"in_progress"},
                    {"content":"item 2","status":"pending"},
                    {"content":"item 3","status":"pending"},
                    {"content":"item 4","status":"pending"},
                    {"content":"item 5","status":"pending"},
                    {"content":"item 6","status":"pending"}]}"#,
            ),
        ]);
        for item in 1..=6 {
            let mut work = Message::assistant(
                format!("working item {item}"),
                vec![ToolCall {
                    id: format!("work-{item}"),
                    name: "bash".into(),
                    arguments: format!(r#"{{"command":"echo {item}"}}"#),
                }],
            );
            work.meta = Some(atomcode_kernel::message::MessageMeta {
                turn_id: 9,
                round: item,
                ..Default::default()
            });
            convo.messages.push(work);
            convo.messages.push(todowrite_msg(&format!(
                r#"{{"action":"update","id":{item},"status":"completed"}}"#
            )));
            convo
                .messages
                .push(reply_in_turn(9, &format!("item {item} 已完成。")));
            if item < 6 {
                assert!(
                    TodoHook::default()
                        .offer_continuation(&convo)
                        .await
                        .is_some(),
                    "stop after item {item} must be nudged, not end the turn"
                );
                convo
                    .messages
                    .push(Message::synthetic_user(TODO_COMPLETION_NUDGE));
            } else {
                assert!(
                    TodoHook::default()
                        .offer_continuation(&convo)
                        .await
                        .is_none(),
                    "all items completed → let the turn end"
                );
            }
        }
    }

    #[tokio::test]
    async fn steering_does_not_reset_the_completion_budget_or_progress_guard() {
        let mut convo = convo_of(vec![
            Message::user("implement and verify"),
            todo_call(
                "plan",
                7,
                1,
                r#"{"todos":[{"content":"verify","status":"in_progress"}]}"#,
            ),
        ]);
        for attempt in 0..MAX_COMPLETION_NUDGES {
            convo.messages.push(reply_in_turn(7, "A short answer."));
            assert!(TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_some());
            convo
                .messages
                .push(Message::synthetic_user(TODO_COMPLETION_NUDGE));
            convo.messages.push(Message::user("another question"));
            convo
                .messages
                .push(reply_in_turn(7, "Another short answer."));
            assert!(
                TodoHook::default()
                    .offer_continuation(&convo)
                    .await
                    .is_none(),
                "steering cannot erase the no-progress guard at attempt {attempt}"
            );
            let mut work = worked();
            work.meta = Some(atomcode_kernel::message::MessageMeta {
                turn_id: 7,
                ..Default::default()
            });
            convo.messages.push(work);
        }
        convo.messages.push(reply_in_turn(7, "One more answer."));
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_none(),
            "tools and steering cannot erase the per-execution limit"
        );
    }

    #[tokio::test]
    async fn a_second_stop_with_no_work_since_the_nudge_is_let_go() {
        let mut convo = convo_of(vec![
            Message::user("do it"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
            Message::assistant("summary", vec![]),
        ]);
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_some(),
            "first stop nudges"
        );
        // Kernel injected the nudge as a synthetic user message; model stops again without closing.
        convo
            .messages
            .push(Message::synthetic_user(TODO_COMPLETION_NUDGE));
        convo
            .messages
            .push(Message::assistant("still open", vec![]));
        assert!(
            TodoHook::default()
                .offer_continuation(&convo)
                .await
                .is_none(),
            "nudged, and nothing was done since → let it stop (no spin)"
        );
    }

    #[tokio::test]
    async fn only_reconciling_the_list_does_not_rearm_the_completion_nudge() {
        for name in ["todo", "todowrite"] {
            for arguments in [
                r#"{"action":"update","id":1,"status":"pending"}"#,
                r#"{"todos":[{"content":"waiting for a decision","status":"pending"}]}"#,
            ] {
                let convo = convo_of(vec![
                    Message::user("discuss the design"),
                    todowrite_msg(
                        r#"{"todos":[{"content":"waiting for a decision","status":"pending"}]}"#,
                    ),
                    Message::assistant("waiting for a decision", vec![]),
                    Message::synthetic_user(TODO_COMPLETION_NUDGE),
                    Message::assistant(
                        "",
                        vec![ToolCall {
                            id: "reconcile".into(),
                            name: name.into(),
                            arguments: arguments.into(),
                        }],
                    ),
                    Message::assistant("the remaining decision needs user input", vec![]),
                ]);
                assert!(
                    TodoHook::default()
                        .offer_continuation(&convo)
                        .await
                        .is_none(),
                    "list maintenance alone must not trigger another nudge: {name} {arguments}"
                );
            }
        }
    }

    #[tokio::test]
    async fn other_tool_work_still_rearms_after_a_list_update_in_the_same_batch() {
        let mut work = worked();
        work.tool_calls.push(ToolCall {
            id: "update".into(),
            name: "todowrite".into(),
            arguments: r#"{"action":"update","id":1,"status":"in_progress"}"#.into(),
        });
        let convo = convo_of(vec![
            Message::user("do it"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
            Message::synthetic_user(TODO_COMPLETION_NUDGE),
            work,
            Message::assistant("next step", vec![]),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_some());
    }

    /// A tool call made between two stops: the work the model did after a nudge.
    fn worked() -> Message {
        Message::assistant(
            "running the tests",
            vec![ToolCall {
                id: "w".into(),
                name: "bash".into(),
                arguments: r#"{"command":"cargo test"}"#.into(),
            }],
        )
    }

    /// A long turn that already spent its nudge, went back to work and then stopped again
    /// on an announced step ("运行测试：") with items still open, is asked again.
    ///
    /// Reported on a 45-minute, 50-round turn: the one nudge a turn used to get was long
    /// spent, the model ended a reply on the step it was about to take without taking it,
    /// and the turn closed as a clean finish with the list still open.
    #[tokio::test]
    async fn a_stop_after_work_that_followed_a_nudge_is_nudged_again() {
        let convo = convo_of(vec![
            Message::user("do it"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
            Message::assistant("summary", vec![]),
            Message::synthetic_user(TODO_COMPLETION_NUDGE),
            worked(),
            Message::assistant("接下来运行测试：", vec![]),
        ]);
        assert!(TodoHook::default()
            .offer_continuation(&convo)
            .await
            .is_some());
    }

    /// Three nudges is the most one turn gets, however much work came between them.
    #[tokio::test]
    async fn a_turn_is_nudged_at_most_three_times() {
        let mut messages = vec![
            Message::user("do it"),
            todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
            Message::assistant("summary", vec![]),
        ];
        for _ in 0..3 {
            messages.push(Message::synthetic_user(TODO_COMPLETION_NUDGE));
            messages.push(worked());
            messages.push(Message::assistant("stopping again", vec![]));
        }
        assert!(TodoHook::default()
            .offer_continuation(&convo_of(messages))
            .await
            .is_none());
    }

    /// A reply that ends on a question is waiting for the person, not stalling.
    #[tokio::test]
    async fn a_stop_that_asks_the_person_something_is_not_nudged() {
        for question in ["Which database should I target?", "要我接着改 CI 配置吗？"] {
            let convo = convo_of(vec![
                Message::user("do it"),
                todowrite_msg(r#"{"todos":[{"content":"a","status":"in_progress"}]}"#),
                Message::assistant(format!("The migration is ready.\n{question}"), vec![]),
            ]);
            assert!(
                TodoHook::default()
                    .offer_continuation(&convo)
                    .await
                    .is_none(),
                "{question}"
            );
        }
    }

    // ---- the list after a compaction: the sidecar plus what the transcript still carries --

    /// A todo call made in `turn`/`round`, as the kernel records it.
    fn todo_call(id: &str, turn: u64, round: u32, args: &str) -> Message {
        let mut message = Message::assistant(
            "",
            vec![ToolCall {
                id: id.into(),
                name: "todowrite".into(),
                arguments: args.into(),
            }],
        );
        message.meta = Some(atomcode_kernel::message::MessageMeta {
            turn_id: turn,
            round,
            ..Default::default()
        });
        message
    }

    fn at(turn: u64, round: u32) -> TodoCallPosition {
        TodoCallPosition {
            turn,
            round,
            index: 0,
        }
    }

    fn sidecar_of(items: &[(&str, &str)], through: Option<TodoCallPosition>) -> TodoSidecar {
        TodoSidecar {
            source_seqs: vec![],
            todos: items
                .iter()
                .map(|(content, status)| TodoSidecarItem {
                    content: (*content).into(),
                    status: (*status).into(),
                })
                .collect(),
            message_count: 40,
            through,
            baseline: None,
        }
    }

    fn titles(current: &CurrentTodos) -> Vec<String> {
        current.items.iter().map(|t| t.content.clone()).collect()
    }

    const THREE_STARTED: [(&str, &str); 3] = [
        ("parse the config file", "completed"),
        ("wire the loader into main", "completed"),
        ("verify resume after restart", "in_progress"),
    ];

    const ADD_DOCS: &str = r#"{"action":"add","content":"document the loader flags"}"#;

    /// The reported loop: compaction took the plan, the model marked #3 completed, and the
    /// list it was shown still had #3 in progress — so it sent the same update again until
    /// the tool-loop guard stopped it. The update lands on the sidecar's list.
    ///
    /// Negative control: fold the transcript alone (the old path) and the update names an
    /// id an empty list does not have, which left the sidecar's `in_progress` standing.
    #[test]
    fn an_update_after_compaction_lands_on_the_sidecar_list() {
        let messages = vec![
            Message::user("carry on"),
            todo_call(
                "c9",
                6,
                1,
                r#"{"action":"update","id":3,"status":"completed"}"#,
            ),
            Message::tool_result("c9", "#3 → completed", false),
        ];
        let current = current_todos(&messages, || {
            Some(sidecar_of(&THREE_STARTED, Some(at(5, 4))))
        })
        .expect("a sidecar is a list");
        assert_eq!(current.items[2].status, TodoStatus::Completed);
        assert_eq!(current.through, Some(at(6, 1)));
        assert!(
            derive_current_todos(&messages).is_empty(),
            "the old path folded to nothing"
        );
    }

    /// A plan written earlier in THIS turn, drained by a compaction later in the same
    /// turn. Persisting it the round after it was written means the turn's remaining
    /// updates land on it — not, by index, on the previous turn's plan.
    ///
    /// Negative control: with the sidecar still holding the previous turn's plan, the
    /// same transcript marks that plan's #2 in progress instead.
    #[test]
    fn a_plan_drained_later_in_its_own_turn_is_not_swapped_for_the_last_one() {
        let previous = sidecar_of(&THREE_STARTED, Some(at(5, 4)));
        let plan_b = r#"{"todos":[{"content":"write the migration","status":"in_progress"},{"content":"run it on staging","status":"pending"}]}"#;
        let update = r#"{"action":"update","id":2,"status":"in_progress"}"#;

        // Round 2 of turn 6: the plan from round 1 is in the transcript.
        let round_two = vec![Message::user("migrate"), todo_call("p", 6, 1, plan_b)];
        let current =
            current_todos(&round_two, || Some(previous.clone())).expect("the plan is a list");
        assert!(sidecar_is_behind(&current, previous.through));
        let persisted = sidecar_of(
            &[
                ("write the migration", "in_progress"),
                ("run it on staging", "pending"),
            ],
            current.through,
        );
        assert!(
            !sidecar_is_behind(&current, persisted.through),
            "written once, not every round"
        );

        // A compaction drained round 1; round 3 carries only the update.
        let compacted = vec![Message::user("migrate"), todo_call("u", 6, 2, update)];
        let now = current_todos(&compacted, || Some(persisted.clone())).unwrap();
        assert_eq!(titles(&now), ["write the migration", "run it on staging"]);
        assert_eq!(now.items[1].status, TodoStatus::InProgress);

        let stale = current_todos(&compacted, || Some(previous.clone())).unwrap();
        assert_eq!(
            titles(&stale)[1],
            "wire the loader into main",
            "without the mid-turn write the update lands on the old plan"
        );
    }

    /// Records from before positions carry none: nothing says the list moved.
    #[test]
    fn a_list_with_no_positioned_call_is_left_for_turn_end() {
        let current = CurrentTodos {
            source_seqs: vec![],
            items: Vec::new(),
            through: None,
        };
        assert!(!sidecar_is_behind(&current, None));
        assert!(!sidecar_is_behind(&current, Some(at(1, 1))));
    }

    /// The sidecar already reflects every call up to `through`; a compaction that kept
    /// some of those calls must not apply them again — an `add` would append twice.
    #[test]
    fn calls_the_sidecar_already_reflects_are_not_applied_twice() {
        let messages = vec![
            todo_call("a1", 5, 2, ADD_DOCS),
            Message::user("next"),
            todo_call(
                "u2",
                6,
                1,
                r#"{"action":"update","id":4,"status":"in_progress"}"#,
            ),
        ];
        let mut after_add = THREE_STARTED.to_vec();
        after_add[2].1 = "completed";
        after_add.push(("document the loader flags", "pending"));
        let current = current_todos(&messages, || Some(sidecar_of(&after_add, Some(at(5, 2)))))
            .expect("a sidecar is a list");
        assert_eq!(current.items.len(), 4, "{:?}", titles(&current));
        assert_eq!(current.items[3].status, TodoStatus::InProgress);
    }

    /// Call ids are not positions: Ollama numbers every reply's calls from
    /// `ollama_call_0`, so a whole session's todo calls can share one id. The sidecar is
    /// matched by where a call was made, so only the one made after it lands.
    #[test]
    fn calls_that_share_an_id_are_told_apart_by_where_they_were_made() {
        let messages = vec![
            todo_call("ollama_call_0", 5, 1, ADD_DOCS),
            todo_call(
                "ollama_call_0",
                6,
                1,
                r#"{"action":"add","content":"benchmark the loader"}"#,
            ),
            todo_call(
                "ollama_call_0",
                7,
                1,
                r#"{"action":"add","content":"announce the loader flags"}"#,
            ),
        ];
        let mut reflected = THREE_STARTED.to_vec();
        reflected.push(("document the loader flags", "pending"));
        reflected.push(("benchmark the loader", "pending"));
        let current =
            current_todos(&messages, || Some(sidecar_of(&reflected, Some(at(6, 1))))).unwrap();
        assert_eq!(
            titles(&current)[3..],
            [
                "document the loader flags",
                "benchmark the loader",
                "announce the loader flags"
            ],
        );
        assert_eq!(current.through, Some(at(7, 1)));
    }

    /// An undo takes the latest turn's calls out of the transcript. What is left is at or
    /// before the sidecar's `through`, so it is not laid over the list a second time.
    #[test]
    fn an_undo_does_not_apply_what_the_sidecar_already_has() {
        // Turn 6 added the docs task; turn 7 (the sidecar's last) was taken back.
        let messages = vec![todo_call("a1", 6, 1, ADD_DOCS)];
        let mut reflected = THREE_STARTED.to_vec();
        reflected.push(("document the loader flags", "pending"));
        reflected.push(("benchmark the loader", "pending"));
        let current =
            current_todos(&messages, || Some(sidecar_of(&reflected, Some(at(7, 1))))).unwrap();
        assert_eq!(current.items.len(), 5, "{:?}", titles(&current));
        assert_eq!(current.through, Some(at(7, 1)));
    }

    /// A call recorded without the kernel's turn stats is older than any sidecar that has
    /// a `through`: it is not laid over one.
    #[test]
    fn a_call_without_a_position_is_older_than_the_sidecar() {
        let messages = vec![Message::assistant(
            "",
            vec![ToolCall {
                id: "old".into(),
                name: "todowrite".into(),
                arguments: ADD_DOCS.into(),
            }],
        )];
        let current = current_todos(&messages, || {
            Some(sidecar_of(&THREE_STARTED, Some(at(2, 1))))
        })
        .unwrap();
        assert_eq!(current.items.len(), 3);
    }

    /// A sidecar written before `through` existed says nothing about which calls it has
    /// seen; every call the transcript carries is laid over it.
    #[test]
    fn a_sidecar_without_a_position_takes_every_update() {
        let messages = vec![todo_call(
            "c1",
            3,
            1,
            r#"{"action":"update","id":3,"status":"completed"}"#,
        )];
        let current = current_todos(&messages, || Some(sidecar_of(&THREE_STARTED, None))).unwrap();
        assert_eq!(current.items[2].status, TodoStatus::Completed);
        assert_eq!(current.through, Some(at(3, 1)));
    }

    /// Clearing the list is a plan with nothing in it, not the absence of a plan: it must
    /// not fall back to the sidecar, which still holds the list from before the clear.
    #[test]
    fn a_cleared_list_stays_cleared() {
        let messages = vec![
            Message::user("clear your todos"),
            todo_call("c1", 8, 1, r#"{"todos":[]}"#),
            Message::tool_result("c1", "(no tasks)", false),
        ];
        let current = current_todos(&messages, || {
            panic!("a plan in the transcript is authoritative; the sidecar is not read")
        })
        .expect("an emptied list is still a list");
        assert!(current.items.is_empty());
        assert_eq!(current.through, Some(at(8, 1)));
    }

    /// A plan still in the transcript wins over the sidecar, as before.
    #[test]
    fn a_plan_in_the_transcript_is_the_list() {
        let messages = vec![todo_call(
            "p1",
            1,
            1,
            r#"{"todos":[{"content":"rename the session flag","status":"in_progress"}]}"#,
        )];
        let current = current_todos(&messages, || panic!("sidecar must not be read")).unwrap();
        assert_eq!(titles(&current), ["rename the session flag"]);
    }

    /// A rejected call is not part of the list, over the sidecar as in the transcript.
    #[test]
    fn a_failed_update_does_not_land_on_the_sidecar() {
        let messages = vec![
            todo_call(
                "c1",
                6,
                1,
                r#"{"action":"update","id":3,"status":"completed"}"#,
            ),
            Message::tool_result("c1", "todowrite: bad", true),
        ];
        let current = current_todos(&messages, || {
            Some(sidecar_of(&THREE_STARTED, Some(at(5, 1))))
        })
        .unwrap();
        assert_eq!(current.items[2].status, TodoStatus::InProgress);
        assert_eq!(current.through, Some(at(5, 1)));
    }

    /// No plan, no sidecar, no todo calls: there is no list.
    #[test]
    fn no_list_anywhere_is_none() {
        assert!(current_todos(&[Message::user("hi")], || None).is_none());
    }
}
