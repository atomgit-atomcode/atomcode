//! Static task context contributed by the row owning the skill registry.
use crate::{
    agent::MessageOrigin,
    events::{PreStep, StepDecision},
    seams::{LlmSvc, SessionSvc, ToolsSvc},
    session::InjectionOrigin,
};
use async_trait::async_trait;
use atomcode_capabilities::skills::{
    auto_load::{self, issue, Selection},
    SkillRegistry,
};
use atomcode_plexus::{Context, Next, Waterfall};
use std::sync::Arc;

pub const DESCRIPTION: &str = " Static workflows can load on a real user request or after reading a linked AtomGit defect. \
    auto-load: debugging opts into debugging tasks, auto-load: browser-use into explicit browser tasks, auto-load: off opts out. \
    When no debugging skill matches, a built-in diagnostic workflow is available without installation. \
    The row setting auto_load:false or a user [no-auto-skills] directive disables automatic loading. \
    Automatic loading executes no embedded commands and grants no allowed-tools.";

pub fn mount(ctx: &Context, registry: Arc<SkillRegistry>, enabled: bool) {
    if !enabled {
        tracing::info!(target: "atomcode_skills", outcome = "disabled", reason = "configured_off", "automatic skill selection");
    }
    if enabled {
        let _ = ctx.on_waterfall::<PreStep>(Arc::new(AutoSkills(registry)), false);
    }
}
struct AutoSkills(Arc<SkillRegistry>);
#[async_trait]
impl Waterfall<PreStep> for AutoSkills {
    async fn handle(&self, step: &mut StepDecision, next: Next<'_, PreStep>) -> StepDecision {
        self.prepare(step);
        next.run(step).await
    }
}

impl AutoSkills {
    fn prepare(&self, step: &mut StepDecision) {
        if step.rejected.is_some() || step.step == 0 {
            return;
        }
        if step
            .injections
            .iter()
            .any(|(_, origin)| matches!(origin, InjectionOrigin::Skill { .. }))
        {
            tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "skipped", reason = "explicit_skill", "automatic skill selection");
            return;
        }
        let Some(ctx) = crate::agent::current() else {
            return;
        };
        let Some(session) = ctx.service::<SessionSvc>() else {
            return;
        };
        let selection = if step.step == 1 {
            if !matches!(step.origin, MessageOrigin::User) {
                return;
            }
            let Some(prompt) = step.message.as_deref() else {
                return;
            };
            auto_load::select(&self.0, prompt)
        } else {
            // Never interpret a steer or a tool payload as a fresh user instruction.
            if step.message.is_some()
                || !session.read_events(|log| issue::reported_defect(log, step.turn, step.step - 1))
            {
                return;
            }
            auto_load::debugging(&self.0)
        };
        let (name, body) = match selection {
            Selection::IssueTriage => {
                if ctx
                    .service::<ToolsSvc>()
                    .is_some_and(|tools| tools.contains_registration("atomgit_issue"))
                {
                    step.injections
                        .push((issue::TRIAGE.into(), InjectionOrigin::Reminder));
                }
                return;
            }
            Selection::Skip(reason) => {
                tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "skipped", reason, "automatic skill selection");
                return;
            }
            Selection::BuiltinDebugging => (
                "builtin:debugging".to_string(),
                auto_load::DEBUGGING.to_string(),
            ),
            Selection::Load(skill) => match skill.expand_static_for_injection(session.id()) {
                Err(reason) => {
                    tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "skipped", skill = %skill.name, reason, "automatic skill selection");
                    return;
                }
                Ok(body) => (skill.name.clone(), body),
            },
        };
        let content = format!("Automatically loaded static skill: {name}. Follow its workflow for this task; it grants no tool permissions.\n\n{body}");
        let window = ctx
            .service::<LlmSvc>()
            .map(|provider| provider.context_window())
            .unwrap_or(0);
        let budget = if window == 0 {
            8192
        } else {
            (window as usize / 8).min(16 * 1024)
        };
        if content.len() > budget {
            tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "skipped", skill = %name, reason = "context_budget", "automatic skill selection");
            return;
        }
        let existing = step.injections.iter().any(|(text, _)| text == &content);
        let retained = session
            .derive_messages()
            .iter()
            .any(|message| message.text == content || message.text == body);
        if existing || retained {
            tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "skipped", skill = %name, reason = "already_loaded", "automatic skill selection");
        } else {
            tracing::info!(target: "atomcode_skills", turn = step.turn, outcome = "loaded", skill = %name, bytes = content.len(), reason = "matched_task_policy", "automatic skill selection");
            // Only explicit skill invocations can carry allowed-tools grants.
            step.injections.push((content, InjectionOrigin::Reminder));
        }
    }
}
