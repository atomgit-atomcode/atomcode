//! The tip line: one reserved row above the composer, right-aligned, empty
//! most of the time.
//!
//! It exists so that advice has somewhere to go that is not the status line and
//! not the input box. The status line is a report of where the session is — what
//! model, what directory, how much context — and a tip is none of that. The
//! input box is the thing being typed into, and a hint written beside the caret
//! competes with the words for the same glance.
//!
//! **The row is asked for unconditionally.** Its [`height`](View::height) is
//! `Hug(1)` whatever the state says, which is the whole difference between this
//! module and the live line beside it: the live line hands its row back between
//! turns with `Hug(0)`, so the composer closes up around the field, while this
//! one asks for its row either way. That is deliberate, and it is the one place
//! a permanent blank row is the right answer rather than chrome: a tip that
//! pushed the box down when it appeared would move the field out from under a
//! hand already on the way to it. Here the box never moves, because the row is
//! always the row.
//!
//! It is a row of its own rather than a line inside the input module (which is
//! where it started) for the reason the rest of this crate is built on: one
//! panel, one row, so `[[remove]] id = "tui-panel-tip"` takes it off the screen
//! and nothing else notices — and a third crate can mount its own in the same
//! place without editing the compositor. A row welded into the input module's
//! geometry could not do either, and every edit to what this says would be an
//! edit to the layout arithmetic of the text field.
//!
//! Nothing folds into a tip, and nothing ever will: a tip is not a fact. What
//! this row draws is [`Moment::notice`](crate::moment::Moment::notice) — a line
//! the host was asked to say for a moment, with the reading it expires at
//! travelling alongside it — and, when nothing is being said, the offer of a
//! picture on the clipboard ([`Moment::clipboard_caption`](crate::moment::Moment::clipboard_caption)),
//! which is the same kind of thing: something the person could do next. A host
//! restart reminder also lives here, below transient notices and waiting work,
//! so it never competes with model/directory/context on the status row. So the
//! state below stays empty and every tip is read off the moment, the way the
//! live line reads its clock.

use atomcode_harness::session::SessionEvent;
use atomcode_i18n::product::{t as pt, Msg as PMsg};

use crate::el::El;
use crate::frame::{Line, Span};
use crate::i18n::{t, Msg};
use crate::module::{Height, View};
use crate::moment::Viewport;
use crate::theme::{self, Role};

pub const ID: &str = "tip";

/// What this row has to say, and there is nothing to fold.
///
/// Facts arrive through [`View::absorb`] and are deliberately dropped: nothing
/// in the log is a tip. A tip is about what a person could do next, which is a
/// question about the *moment* rather than about what has happened — so it is
/// read off the viewport and this struct stays empty.
#[derive(Default)]
pub struct State;

pub struct Tip;

/// The runtime sample that belongs to `goal`, with the moment it arrived.
///
/// [`Moment::autonomy`](crate::moment::Moment::autonomy) says which row is on
/// screen, not which session a sample came from: a lead's and a member's
/// samples share the map, and neither may inherit the other's goal clock. So
/// every branch that reads a goal's elapsed time matches the sample against the
/// goal itself, viewing first and lead second.
fn goal_sample<'a>(
    moment: &'a crate::moment::Moment,
    goal: &atomcode_host_api::Running,
) -> Option<(&'a atomcode_host_api::Running, crate::moment::Timestamp)> {
    moment
        .autonomy_samples
        .get(&moment.viewing)
        .filter(|(sample, _)| sample == goal)
        .or_else(|| {
            moment
                .autonomy_samples
                .get(&moment.lead)
                .filter(|(sample, _)| sample == goal)
        })
        .map(|(sample, since)| (sample, *since))
}

/// The goal badge's elapsed time, or nothing when the state is not a running
/// goal (a loop, retry, quota wait, or an older host that sent no sample).
///
/// A running goal advances on the injected clock between samples, so the badge
/// steps every frame instead of waiting for the host to report again. A paused
/// goal freezes at the sample's own `elapsed_secs`: adding the time since that
/// receipt would keep the clock running while the work is stopped, and the next
/// sample after resume carries the paused value forward rather than resetting.
fn goal_duration(
    moment: &crate::moment::Moment,
    goal: &atomcode_host_api::Running,
) -> Option<String> {
    if goal.kind != "goal" || goal.recovering {
        return None;
    }
    let (sample, since) = goal_sample(moment, goal)?;
    let mut ms = sample.elapsed_secs.saturating_mul(1_000);
    if goal.paused.is_none() {
        ms = ms.saturating_add(moment.now.as_millis().saturating_sub(since.as_millis()));
    }
    let secs = ms / 1_000;
    if secs < 3_600 {
        return Some(crate::text::compact_duration(ms));
    }
    Some(format!(
        "{}h {:02}m {:02}s",
        secs / 3_600,
        secs / 60 % 60,
        secs % 60
    ))
}

impl View for Tip {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(_state: &mut State, _fact: &SessionEvent) {}

    /// One row, right-aligned by construction.
    ///
    /// The `Spacer` eats the slack and the text sits against the right edge, so
    /// a tip lands out of the way of the words being typed, still on screen,
    /// without the row itself needing to know how wide it is. An expired notice
    /// draws the same blank row — the reservation is what is being drawn, and a
    /// row of blanks is not the same thing as no row at all.
    ///
    /// A refusal is drawn in the error role, not the muted one: the tip row is
    /// small and quiet, and "done" and "could not" must not be the same colour
    /// simply because they share a row.
    fn render(_state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        let w = vp.rect.w;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        let live = vp
            .moment
            .notice
            .as_ref()
            // A `below` notice — the exit hint — is the status line's row, not
            // this one; drawing it here would put it above the box and double it
            // up with the row below.
            .filter(|n| !n.below && n.is_live(vp.moment.now));
        let restart = vp
            .moment
            .restart_hint
            .as_deref()
            .filter(|_| vp.moment.secret.is_none());
        let quiet = live.is_none() && vp.moment.bg.waiting_caption().is_none();
        let (text, role) = match live {
            Some(n) if n.refused => (n.text.clone(), Role::Error),
            Some(n) => (n.text.clone(), Role::Muted),
            // Nothing said for a moment: the clipboard's own offer, when a
            // picture has just arrived there. The same row because it is the same
            // kind of thing — something the person could do next, right now — and
            // the right edge because that is out of the way of the words being
            // typed. It is not a notice and does not become one: a paste takes it
            // down, not a clock (`crate::clip_hint`).
            //
            // ponytail: it shows over a panel too, where the key it names does
            // nothing. Gate on the composer being the screen if that bites.
            // A background session waiting for an answer comes before the
            // clipboard: it is work that has stopped until the person looks,
            // and the only way they learn of it from here.
            // 提示行与提上来的问询互斥：问询已经在屏幕上，这一行再说「/bg N 打开」
            // 是让人去做一件屏幕已经替他做了的事。退回剪贴板那一句。
            None if vp.moment.bg_asked.is_some() => (
                vp.moment.clipboard_caption().unwrap_or_default(),
                Role::Muted,
            ),
            None => match vp.moment.bg.waiting_caption() {
                Some(caption) => (caption, Role::Warning),
                None => (
                    vp.moment.clipboard_caption().unwrap_or_default(),
                    Role::Muted,
                ),
            },
        };
        // Goal and notices share the right edge of the reserved row. Leave
        // the input rule and its rename pill to the composer.
        if vp.moment.secret.is_none() {
            if let Some(goal) = vp
                .moment
                .autonomy
                .as_ref()
                .filter(|a| a.kind == "goal" || (a.kind == "loop" && a.waiting_for_quota))
            {
                let duration = goal_duration(vp.moment, goal);
                let paused_bare = pt(PMsg::TuiGoalPausedGoalReport2);
                // The badge without its elapsed time, for the fallback below.
                let (mut label, bare, badge_role) = if goal.paused.is_some() && !goal.recovering {
                    (
                        match duration {
                            Some(duration) => pt(PMsg::TuiGoalPausedGoalReport {
                                duration: &duration.to_string(),
                            })
                            .into_owned(),
                            None => paused_bare.clone().into_owned(),
                        },
                        Some(paused_bare),
                        Role::Warning,
                    )
                } else if goal.recovering {
                    let elapsed = goal_sample(vp.moment, goal)
                        .map(|(_, at)| {
                            vp.moment.now.as_millis().saturating_sub(at.as_millis()) / 1000
                        })
                        .unwrap_or(0);
                    let (label, role) = match goal
                        .retry_in_secs
                        .map(|secs| secs.saturating_sub(elapsed))
                    {
                        Some(secs) if secs > 0 && goal.waiting_for_quota => (
                            t(if goal.kind == "loop" {
                                Msg::LoopQuotaWaiting { secs }
                            } else {
                                Msg::GoalQuotaWaiting { secs }
                            })
                            .into_owned(),
                            Role::Warning,
                        ),
                        _ if goal.waiting_for_quota => (
                            t(if goal.kind == "loop" {
                                Msg::LoopQuotaChecking
                            } else {
                                Msg::GoalQuotaChecking
                            })
                            .into_owned(),
                            Role::Warning,
                        ),
                        Some(secs) if secs > 0 => (
                            pt(PMsg::TuiGoalRetryingS {
                                secs: &secs.to_string(),
                            })
                            .into_owned(),
                            Role::Warning,
                        ),
                        _ if goal.goal_stage == Some(atomcode_host_api::GoalStage::Evaluating) => {
                            (pt(PMsg::TuiGoalEvaluating).into_owned(), Role::Accent)
                        }
                        _ => (pt(PMsg::TuiGoalRecovering).into_owned(), Role::Accent),
                    };
                    (label, None, role)
                } else if goal.goal_stage == Some(atomcode_host_api::GoalStage::Continuing) {
                    (
                        match duration {
                            Some(duration) => pt(PMsg::TuiGoalContinuing {
                                duration: &duration.to_string(),
                            })
                            .into_owned(),
                            None => pt(PMsg::TuiGoalContinuing2).into_owned(),
                        },
                        Some(pt(PMsg::TuiGoalContinuing2)),
                        Role::Accent,
                    )
                } else {
                    (
                        match duration {
                            Some(duration) => pt(PMsg::TuiGoalActive {
                                duration: &duration.to_string(),
                            })
                            .into_owned(),
                            None => pt(PMsg::TuiGoalActive2).into_owned(),
                        },
                        Some(pt(PMsg::TuiGoalActive2)),
                        Role::Accent,
                    )
                };
                let text = if text.is_empty() && !goal.recovering {
                    goal.paused.as_deref().unwrap_or(&text)
                } else {
                    &text
                };
                let available = w.saturating_sub(1) as usize;
                // The elapsed time is the newest and least important thing the
                // badge says, so it is what goes first when the row is narrow:
                // at 27–34 columns a paused goal keeps `/goal report` instead of
                // losing it to the clock. Only a row too narrow for the bare
                // badge falls back to the short form.
                let bare = bare
                    .as_deref()
                    .filter(|bare| crate::width::str_width(bare) <= available);
                if crate::width::str_width(&label) > available {
                    if let Some(bare) = bare {
                        label = bare.to_string();
                    }
                }
                if crate::width::str_width(&label) > available {
                    label = if goal.waiting_for_quota {
                        t(if goal.kind == "loop" {
                            Msg::LoopQuotaShort
                        } else {
                            Msg::GoalQuotaShort
                        })
                        .into_owned()
                    } else if goal.recovering {
                        pt(PMsg::TuiGoalRecovering).into_owned()
                    } else if goal.paused.is_some() {
                        pt(PMsg::TuiGoalPaused).into_owned()
                    } else {
                        pt(PMsg::TuiGoalActive2).into_owned()
                    };
                }
                // Keep the existing quiet restart reminder when it fits,
                // dropping the clock first if the bare badge makes room.
                let restart = restart.filter(|hint| {
                    quiet
                        && crate::width::str_width(hint)
                            + crate::width::str_width(bare.unwrap_or(&label))
                            + 1
                            <= available
                });
                if let Some(hint) = restart {
                    let room = available - crate::width::str_width(hint) - 1;
                    if crate::width::str_width(&label) > room {
                        label = bare.unwrap_or(&label).to_owned();
                    }
                }
                if crate::width::str_width(&label) <= available {
                    let mut content = Line::styled(label, theme::fg(badge_role));
                    let restart_width = restart.map_or(0, |hint| crate::width::str_width(hint) + 1);
                    let tip_room = available.saturating_sub(content.width() + restart_width + 2);
                    let tip = crate::width::take_width(text, tip_room);
                    if !tip.is_empty() {
                        content.push(Span::raw("  "));
                        content.push(Span::styled(tip, theme::fg(role)));
                    }
                    if let Some(hint) = restart {
                        content.push(Span::raw(" "));
                        content.push(Span::styled(hint, theme::fg(Role::Muted)));
                    }
                    let mut line = Line::raw(" ".repeat(available - content.width()));
                    line.spans.extend(content.spans);
                    return vec![line];
                }
            }
        }
        let (text, role) = if quiet {
            vp.moment
                .unready
                .as_deref()
                .filter(|_| vp.moment.secret.is_none() && !vp.moment.model_setup_required)
                .map(|hint| (hint.to_owned(), Role::Warning))
                .or_else(|| restart.map(|hint| (hint.to_owned(), Role::Muted)))
                .unwrap_or((text, role))
        } else {
            (text, role)
        };
        // One cell short of the edge. A row written into its last column is one
        // miscounted width away from the console wrapping its last character onto
        // the next row — the composer's rule, which is not redrawn, so the stray
        // character stayed after the tip was gone. That miscount is what a classic
        // Windows console with a CJK font makes of an ambiguous-width `·`.
        El::row(vec![
            El::Spacer,
            El::styled(text, theme::fg(role)),
            El::styled(" ", crate::frame::Style::new()),
        ])
        .lay(w)
        .into_iter()
        .take(1)
        .collect()
    }

    /// Always one row — the point of the module.
    ///
    /// `Hug(1)` and not `Fixed(1)`: both ask for the same row here, but `Hug`
    /// is the honest one, because this row would never want two. And not
    /// `Fill`, which would let a tip grow into whatever the composer had spare
    /// and push the field down as it did.
    ///
    /// The host still arbitrates: on a screen too short to seat the composer as
    /// well, the field takes the row back rather than the box being drawn
    /// without its bottom rule. A module requests; it does not seize. That is
    /// the same bargain the live line's margin strikes, and the reason it is
    /// struck here in `height` rather than defended in `render` is that a
    /// module drawing rows it did not ask for is drawing outside its rect.
    fn height(_state: &State, _moment: &crate::moment::Moment, _width: u16) -> Height {
        Height::Hug(1)
    }

    /// A goal's running time and the countdown to a retry are drawn in seconds;
    /// a few looks a second keep them from skipping one.
    fn tick(_: &State, moment: &crate::moment::Moment) -> Option<std::time::Duration> {
        moment
            .autonomy
            .as_ref()
            .is_some_and(|running| {
                running.recovering
                    || running.waiting_for_quota
                    || (running.kind == "goal" && running.paused.is_none())
            })
            .then_some(std::time::Duration::from_millis(250))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caps::{Caps, Glyph};
    use crate::frame::Rect;
    use crate::module::{Mounted, ViewObject};
    use crate::moment::{Moment, Timestamp};
    use crate::width;

    crate::tui_conformance!(view Tip as tip_conformance);

    fn draw_at(moment: &Moment, w: u16, h: u16) -> Vec<Line> {
        let vp = Viewport::new(Rect::sized(w, h), moment);
        Tip::render(&State, &vp)
    }

    fn draw(w: u16, h: u16) -> Vec<String> {
        draw_at(&Moment::default(), w, h)
            .iter()
            .map(|l| l.plain())
            .collect()
    }

    #[test]
    fn only_a_clock_that_runs_asks_for_frames() {
        let tick = |running: Option<atomcode_host_api::Running>| {
            let moment = Moment {
                autonomy: running,
                ..Moment::default()
            };
            <Tip as View>::tick(&State, &moment).is_some()
        };
        let goal = |edit: fn(&mut atomcode_host_api::Running)| {
            let mut running = atomcode_host_api::Running {
                usage: None,
                recovering: false,
                waiting_for_quota: false,
                retry_in_secs: None,
                goal_stage: None,
                goal_detail: None,
                kind: "goal".into(),
                what: "objective".into(),
                round: 1,
                of: None,
                elapsed_secs: 1,
                paused: None,
            };
            edit(&mut running);
            Some(running)
        };
        assert!(!tick(None));
        assert!(tick(goal(|_| {})));
        assert!(tick(goal(|g| g.recovering = true)));
        assert!(!tick(goal(|g| g.paused = Some(Default::default()))));
        assert!(tick(goal(|g| {
            g.kind = "loop".into();
            g.waiting_for_quota = true;
        })));
    }

    #[test]
    fn sign_in_guidance_sits_above_the_composer_and_precedes_clipboard_tips() {
        let hint = "/login · /provider";
        let moment = Moment {
            unready: Some(hint.into()),
            clipboard_hint: true,
            ..Moment::default()
        };
        let row = draw_at(&moment, 80, 1)[0].plain();
        assert!(row.starts_with(' ') && row.trim() == hint, "{row:?}");
    }

    #[test]
    fn restart_reminder_is_above_the_composer_and_leaves_footer_information_alone() {
        let hint = "当前窗口仍运行旧版本，重启后生效";
        let moment = Moment {
            restart_hint: Some(hint.into()),
            cwd: "~/work/project".into(),
            model: "lumen-alpha".into(),
            ..Moment::default()
        };
        let tip = draw_at(&moment, 100, 1);
        assert_eq!(tip.len(), 1);
        assert!(tip[0].plain().ends_with(&format!("{hint} ")));
        let vp = Viewport::new(Rect::sized(160, 1), &moment);
        let footer =
            crate::modules::status::Status::render(&crate::modules::status::State::default(), &vp);
        let footer = footer[0].plain();
        assert!(!footer.contains(hint));
        assert!(footer.contains("lumen-alpha") && footer.contains("~/work/project"));
        for w in [0, 1, 8, 20, 40] {
            let rows = draw_at(&moment, w, 1);
            assert!(rows.len() <= 1);
            assert!(rows.iter().all(|row| row.width() <= w as usize));
        }
    }

    #[test]
    fn transient_refusal_takes_priority_then_the_restart_reminder_returns() {
        let mut moment = Moment::default().with_notice("copy failed", true, Timestamp::millis(0));
        moment.restart_hint = Some("restart to apply".into());
        let line = draw_at(&moment, 80, 1)[0].plain();
        assert!(line.contains("copy failed") && !line.contains("restart to apply"));
        moment.now = Timestamp::millis(10_000);
        let line = draw_at(&moment, 80, 1)[0].plain();
        assert!(line.ends_with("restart to apply ") && !line.contains("copy failed"));
    }

    #[test]
    fn goal_status_and_tips_share_one_row_even_on_narrow_terminals() {
        let mut m = Moment::default();
        m.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "a long objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 1,
            paused: None,
        });
        m.clipboard_hint = true;
        for w in [1, 8, 14, 30, 80] {
            let rows = draw_at(&m, w, 1);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].width() <= w as usize);
            if w >= 14 {
                assert!(rows[0].plain().contains("目标进行中"));
            }
        }
    }

    #[test]
    fn transient_tips_follow_the_goal_at_the_right_edge_and_expire_in_place() {
        let mut moment = Moment {
            clipboard_hint: true,
            autonomy: Some(atomcode_host_api::Running {
                usage: None,
                recovering: false,
                waiting_for_quota: false,
                retry_in_secs: None,
                goal_stage: None,
                goal_detail: None,
                kind: "goal".into(),
                what: "objective".into(),
                round: 1,
                of: None,
                elapsed_secs: 61,
                paused: None,
            }),
            ..Moment::default()
        };
        let badge = "目标进行中 · 1m01s";
        moment.autonomy_samples.insert(
            moment.viewing.clone(),
            (moment.autonomy.clone().unwrap(), moment.now),
        );
        let clipboard = moment.clipboard_caption().unwrap();
        let row = draw_at(&moment, 100, 1)[0].plain();
        assert!(
            row.starts_with(' ') && row.ends_with(&format!("{badge}  {clipboard}")),
            "{row:?}"
        );

        let copy = t(Msg::CopiedSelection);
        moment = moment.with_notice(copy.as_ref(), false, Timestamp::millis(0));
        let row = draw_at(&moment, 100, 1)[0].plain();
        assert!(
            row.ends_with(&format!("{badge}  {copy}")) && !row.contains(&clipboard),
            "{row:?}"
        );

        let narrow = draw_at(&moment, 14, 1)[0].plain();
        assert_eq!(narrow.trim(), "目标进行中");
        moment.clipboard_hint = false;
        moment.now = Timestamp::millis(3_000);
        let rows = draw_at(&moment, 100, 1);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].plain().ends_with("目标进行中 · 1m04s"));
    }

    #[test]
    fn restart_and_goal_share_a_wide_tip_without_hiding_the_goal_on_narrow_rows() {
        let mut moment = Moment::default();
        moment.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 1,
            paused: None,
        });
        moment.restart_hint = Some("restart to apply".into());
        let wide = draw_at(&moment, 80, 1)[0].plain();
        assert!(
            wide.contains("目标进行中") && wide.ends_with("restart to apply"),
            "{wide:?}"
        );
        let narrow = draw_at(&moment, 14, 1)[0].plain();
        assert!(
            narrow.contains("目标进行中") && !narrow.contains("restart"),
            "{narrow:?}"
        );
    }

    #[test]
    fn quota_wait_has_its_own_countdown_and_checking_label() {
        for kind in ["goal", "loop"] {
            let mut m = Moment::default();
            m.now = Timestamp::millis(1000);
            m.autonomy = Some(atomcode_host_api::Running {
                usage: None,
                recovering: true,
                waiting_for_quota: true,
                retry_in_secs: Some(30),
                goal_stage: Some(atomcode_host_api::GoalStage::Recovering),
                goal_detail: None,
                kind: kind.into(),
                what: "finish".into(),
                round: 1,
                of: None,
                elapsed_secs: 1,
                paused: None,
            });
            m.autonomy_samples
                .insert(m.viewing.clone(), (m.autonomy.clone().unwrap(), m.now));
            m.now = Timestamp::millis(7000);
            assert!(draw_at(&m, 100, 1)[0].plain().contains(
                t(if kind == "loop" {
                    Msg::LoopQuotaWaiting { secs: 24 }
                } else {
                    Msg::GoalQuotaWaiting { secs: 24 }
                })
                .as_ref()
            ));
            m.now = Timestamp::millis(31000);
            assert!(draw_at(&m, 100, 1)[0].plain().contains(
                t(if kind == "loop" {
                    Msg::LoopQuotaChecking
                } else {
                    Msg::GoalQuotaChecking
                })
                .as_ref()
            ));
        }
    }

    #[test]
    fn goal_badge_counts_up_while_running_freezes_when_paused_and_resumes() {
        let mut goal = atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 61,
            paused: None,
        };
        let mut m = Moment {
            now: Timestamp::millis(10_000),
            autonomy: Some(goal.clone()),
            ..Moment::default()
        };
        m.autonomy_samples
            .insert(m.viewing.clone(), (goal.clone(), m.now));
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 1m01s"));

        m.now = Timestamp::millis(11_000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 1m02s"));

        goal.paused = Some("paused by user".into());
        goal.elapsed_secs = 62;
        m.autonomy = Some(goal.clone());
        m.autonomy_samples
            .insert(m.viewing.clone(), (goal.clone(), m.now));
        let frozen = draw_at(&m, 100, 1)[0].plain();
        assert!(
            frozen.contains("目标已暂停 · 1m02s · /goal report"),
            "{frozen:?}"
        );
        m.now = Timestamp::millis(21_000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标已暂停 · 1m02s · /goal report"));

        goal.paused = None;
        goal.elapsed_secs = 62;
        m.autonomy = Some(goal.clone());
        m.autonomy_samples
            .insert(m.viewing.clone(), (goal.clone(), m.now));
        m.now = Timestamp::millis(22_000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 1m03s"));

        goal.elapsed_secs = 3_599;
        m.autonomy = Some(goal.clone());
        m.autonomy_samples.insert(m.viewing.clone(), (goal, m.now));
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 59m59s"));
        m.now = Timestamp::millis(23_000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 1h 00m 00s"));
        m.now = Timestamp::millis(24_000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标进行中 · 1h 00m 01s"));
    }

    #[test]
    fn a_loop_does_not_gain_a_goal_duration_badge() {
        let running = atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "loop".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 61,
            paused: None,
        };
        let mut m = Moment {
            now: Timestamp::millis(10_000),
            autonomy: Some(running.clone()),
            ..Moment::default()
        };
        m.autonomy_samples
            .insert(m.viewing.clone(), (running, m.now));
        let line = draw_at(&m, 100, 1)[0].plain();
        assert!(
            !line.contains("目标进行中") && !line.contains("1m"),
            "{line:?}"
        );
    }

    #[test]
    fn a_narrow_row_drops_the_clock_before_it_drops_the_goal_state() {
        let goal = atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 62,
            paused: Some("paused by user".into()),
        };
        let mut m = Moment {
            now: Timestamp::millis(10_000),
            autonomy: Some(goal.clone()),
            ..Moment::default()
        };
        m.autonomy_samples.insert(m.viewing.clone(), (goal, m.now));
        // 27..=34 columns used to lose `/goal report` along with the clock.
        let narrow = draw_at(&m, 30, 1)[0].plain();
        assert!(narrow.contains("目标已暂停 · /goal report"), "{narrow:?}");
        assert!(!narrow.contains("1m02s"), "{narrow:?}");
        let wide = draw_at(&m, 40, 1)[0].plain();
        assert!(
            wide.contains("目标已暂停 · 1m02s · /goal report"),
            "{wide:?}"
        );
    }

    #[test]
    fn a_running_clock_does_not_crowd_out_the_restart_reminder() {
        let goal = atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 61,
            paused: None,
        };
        let mut m = Moment {
            now: Timestamp::millis(10_000),
            autonomy: Some(goal.clone()),
            restart_hint: Some("restart to apply".into()),
            ..Moment::default()
        };
        m.autonomy_samples
            .insert(m.viewing.clone(), (goal.clone(), m.now));
        // 29..=35 columns: the bare badge plus the reminder still fit.
        let line = draw_at(&m, 30, 1)[0].plain();
        assert!(line.ends_with("restart to apply"), "{line:?}");
        assert!(line.contains("目标进行中"), "{line:?}");
        assert!(!line.contains('·'), "{line:?}");
        assert!(crate::width::str_width(&line) <= 30, "{line:?}");

        let mut goal = goal;
        goal.paused = Some("pause".into());
        m.autonomy = Some(goal.clone());
        m.autonomy_samples.insert(m.viewing.clone(), (goal, m.now));
        let narrow = draw_at(&m, 47, 1)[0].plain();
        assert!(
            narrow.trim_start().starts_with("目标已暂停 · /goal report"),
            "{narrow:?}"
        );
        assert!(narrow.ends_with("restart to apply"), "{narrow:?}");
        let wide = draw_at(&m, 70, 1)[0].plain();
        assert!(
            wide.trim_start()
                .starts_with("目标已暂停 · 1m01s · /goal report"),
            "{wide:?}"
        );
        assert!(wide.ends_with("restart to apply"), "{wide:?}");
    }

    #[test]
    fn the_badge_reads_only_the_sample_that_belongs_to_its_goal() {
        let lead = atomcode_host_api::Running {
            usage: None,
            recovering: false,
            waiting_for_quota: false,
            retry_in_secs: None,
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "lead task".into(),
            round: 1,
            of: None,
            elapsed_secs: 100,
            paused: None,
        };
        let mut member = lead.clone();
        member.what = "member task".into();
        member.elapsed_secs = 200;
        let mut m = Moment {
            lead: "lead".into(),
            viewing: "member".into(),
            now: Timestamp::millis(10_000),
            autonomy: Some(lead.clone()),
            ..Moment::default()
        };
        m.autonomy_samples
            .insert("lead".into(), (lead, Timestamp::millis(0)));
        m.autonomy_samples
            .insert("member".into(), (member, Timestamp::millis(0)));
        // The row is the lead's goal, even though the member's clock is on
        // screen — 100s + 10s, not the member's 200s + 10s.
        let line = draw_at(&m, 100, 1)[0].plain();
        assert!(line.contains("目标进行中 · 1m50s"), "{line:?}");
        assert!(!line.contains("3m30s"), "{line:?}");
    }

    #[test]
    fn recovery_counts_down_without_claiming_the_goal_is_paused() {
        let mut m = Moment::default();
        m.now = Timestamp::millis(1000);
        m.autonomy = Some(atomcode_host_api::Running {
            usage: None,
            recovering: true,
            waiting_for_quota: false,
            retry_in_secs: Some(30),
            goal_stage: None,
            goal_detail: None,
            kind: "goal".into(),
            what: "objective".into(),
            round: 1,
            of: None,
            elapsed_secs: 1,
            // Older hosts used this field for recovery details too.
            paused: Some("retrying provider".into()),
        });
        m.autonomy_samples
            .insert(m.viewing.clone(), (m.autonomy.clone().unwrap(), m.now));
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标正在重试 · 30 秒"));
        m.now = Timestamp::millis(11000);
        assert!(draw_at(&m, 100, 1)[0]
            .plain()
            .contains("目标正在重试 · 20 秒"));
        m.now = Timestamp::millis(31000);
        let line = draw_at(&m, 100, 1)[0].plain();
        assert!(line.contains("正在恢复目标"));
        assert!(!line.contains("暂停"));
        m.autonomy.as_mut().unwrap().goal_stage = Some(atomcode_host_api::GoalStage::Evaluating);
        m.autonomy.as_mut().unwrap().retry_in_secs = Some(0);
        assert!(draw_at(&m, 100, 1)[0].plain().contains("正在评估目标"));
        let goal = m.autonomy.as_mut().unwrap();
        goal.recovering = false;
        goal.retry_in_secs = None;
        goal.paused = Some("provider recovery budget exhausted".into());
        let line = draw_at(&m, 140, 1)[0].plain();
        assert!(line.contains("目标已暂停"));
        assert!(line.contains("provider recovery budget exhausted"));
        assert!(line.contains("/goal report"));
        m.autonomy.as_mut().unwrap().paused = None;
        assert!(draw_at(&m, 100, 1)[0].plain().contains("目标进行中"));
    }

    #[test]
    fn the_row_is_kept_whether_or_not_it_has_anything_to_say() {
        // The property the module exists for. `Hug(0)` is how the live line
        // hands its row back between turns; this row is asked for from the same
        // kind of predicate and deliberately answers the same always — a tip
        // that arrived by pushing the box down would move the field under a
        // hand already reaching for it.
        assert_eq!(Tip::height(&State, &Moment::default(), 80), Height::Hug(1));
        assert_eq!(
            Tip::height(&State, &Moment::default().working(), 80),
            Height::Hug(1),
            "and a turn in flight changes nothing here"
        );
    }

    /// The offer of a picture on the clipboard lands here, against the right
    /// edge, one row above the field — it names the key that takes a picture on
    /// *this* terminal (`ctrl+v`, or `ctrl+alt+v` and `/paste` where the terminal
    /// keeps `ctrl+v` for its own text paste), and nothing on the row below says
    /// which key that is. Moved here from the composer's upper rule: beside the
    /// field it read as chrome about the box, in the same band as the session's
    /// name and competing with it for the one shoulder.
    #[test]
    fn a_picture_on_the_clipboard_is_offered_here_with_the_key_that_takes_it() {
        let mut moment = Moment {
            now: Timestamp::millis(0),
            ..Moment::default()
        };
        assert!(
            draw_at(&moment, 60, 1)[0].plain().trim().is_empty(),
            "nothing offered, nothing said"
        );

        moment.clipboard_hint = true;
        let here = draw_at(&moment, 60, 1);
        assert!(
            here[0].plain().contains("剪贴板有图片") && here[0].plain().contains("ctrl+v"),
            "{:?}",
            here[0].plain()
        );
        assert!(
            here[0].plain().trim_end().ends_with("粘贴"),
            "against the right edge, above the box: {:?}",
            here[0].plain()
        );
        // But never in the last column: one miscounted width there and the
        // console wraps the last character onto the composer's rule.
        assert!(
            here[0].plain().ends_with(' '),
            "the last column is left blank: {:?}",
            here[0].plain()
        );

        // Where the terminal keeps `ctrl+v` for itself, the row names the key
        // that does work here and the command for the rest.
        moment.caps.paste_image = crate::caps::PasteImage::CtrlAltVOrCommand;
        let elsewhere = draw_at(&moment, 80, 1);
        assert!(
            elsewhere[0].plain().contains("ctrl+alt+v") && elsewhere[0].plain().contains("/paste"),
            "{:?}",
            elsewhere[0].plain()
        );

        // Something said for a moment outranks it: a notice answers what the
        // person just did, the offer is ambient, and the row holds one line.
        let said = moment.with_notice("已复制到剪贴板", false, Timestamp::millis(0));
        let out = draw_at(&said, 80, 1);
        assert!(
            out[0].plain().contains("已复制到剪贴板") && !out[0].plain().contains("剪贴板有图片"),
            "{:?}",
            out[0].plain()
        );
    }

    #[test]
    fn an_empty_row_is_still_a_row_of_the_full_width() {
        // Blank, not absent: `Line::empty()` would be a zero-width line, and
        // the host's containment check reads the *lines* a module returned. A
        // row that drew nothing is one the frame has every right to collapse.
        let out = draw(40, 1);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0], " ".repeat(40), "a row of blanks: {out:?}");
        assert_eq!(out[0].len(), 40);
    }

    #[test]
    fn whatever_it_says_will_land_against_the_right_edge() {
        // The alignment is structural, not a number to get right later: the
        // `Spacer` eats the slack. Driven with a real notice through `render`
        // rather than laid out by hand, so what is checked is the row that is
        // actually drawn at widths where the arithmetic could go wrong.
        for w in [8u16, 20, 41, 80] {
            let moment = Moment::default().with_notice("已复制", false, Timestamp::millis(0));
            let out = draw_at(&moment, w, 1);
            let line = out.first().expect("one row");
            assert_eq!(width::str_width(&line.plain()), w as usize, "w={w}");
            // Against the edge but one cell short of it: the last column is
            // left blank (see `render`).
            assert!(
                line.plain().ends_with("已复制 "),
                "w={w}: a tip belongs at the right edge, not adrift: {:?}",
                line.plain()
            );
        }
    }

    #[test]
    fn a_notice_is_drawn_until_its_reading_passes_and_blank_after() {
        // The whole point of carrying the expiry with the text: the row says
        // something for a while and then stops, and the *module* decides that
        // from two injected numbers. A module that read a clock would be right
        // here and wrong in the test loop.
        let says = Moment::default().with_notice("已复制到剪贴板", false, Timestamp::millis(1_000));
        assert!(
            draw_at(&says, 40, 1)[0].plain().contains("已复制到剪贴板"),
            "it is drawn while it is live"
        );

        // One reading before the end: still there. The last live reading is the
        // one below the expiry, which is the boundary worth holding.
        let mut last = says.clone();
        last.now = Timestamp::millis(3_999);
        assert!(
            draw_at(&last, 40, 1)[0].plain().contains("已复制到剪贴板"),
            "live right up to the reading before the expiry"
        );

        // At the expiry: gone, and the row is still a row of blanks rather than
        // nothing — the reservation does not come and go with the news.
        let mut off = says;
        off.now = Timestamp::millis(4_000);
        let out = draw_at(&off, 40, 1);
        assert_eq!(out.len(), 1, "the row is still asked for");
        assert!(
            out[0].plain().trim().is_empty(),
            "the tip is gone at its expiry: {:?}",
            out[0].plain()
        );
    }

    #[test]
    fn a_below_notice_is_the_status_lines_and_not_drawn_here() {
        // The exit hint is a notice too, but it belongs below the box. This row
        // is above it and must stay blank so the two never draw at once.
        let mut moment = Moment::default();
        moment.now = Timestamp::millis(0);
        moment.notice = Some(
            crate::moment::Notice::for_ms("再按 Ctrl+C 退出", false, Timestamp::millis(0), 2_000)
                .below(),
        );
        let out = draw_at(&moment, 60, 1);
        assert_eq!(out.len(), 1);
        assert!(
            out[0].plain().trim().is_empty(),
            "a below-notice is the status line's, not the tip row's: {:?}",
            out[0].plain()
        );
    }

    #[test]
    fn a_refusal_is_not_drawn_in_the_colour_of_a_success() {
        // Same row, two meanings, and the row is small enough that the wording
        // is all there is room for. "已复制" and "没有可复制的内容" must not be
        // the same grey.
        let said = Moment::default().with_notice("已复制到剪贴板", false, Timestamp::millis(0));
        let refused = Moment::default().with_notice("没有可复制的内容", true, Timestamp::millis(0));
        let ink = |m: &Moment| {
            let rows = draw_at(m, 40, 1);
            rows[0]
                .spans
                .iter()
                .find(|s| !s.text.trim().is_empty())
                .map(|s| s.style)
                .expect("the words")
        };
        assert_ne!(
            ink(&said),
            ink(&refused),
            "a refusal wears its own role, not the one good news wears"
        );
        assert_eq!(ink(&refused), theme::fg(Role::Error));
    }

    #[test]
    fn an_empty_row_draws_no_border_of_its_own() {
        // Nothing here draws a rule, a corner or a prompt: those belong to the
        // field below, and a second set would read as a box around nothing.
        let caps = Caps::default();
        let out = draw(30, 1);
        for glyph in [
            Glyph::Horizontal,
            Glyph::Vertical,
            Glyph::TopLeft,
            Glyph::BottomRight,
        ] {
            assert!(
                !out[0].contains(caps.g(glyph)),
                "{glyph:?} is the field's, not this row's: {out:?}"
            );
        }
    }

    #[test]
    fn it_says_nothing_because_nothing_has_been_said() {
        // The state is a fact about the log and the log holds no tips, so the
        // row is blank on every fact in the corpus rather than on the empty
        // state alone. When something does write a tip this is the test that
        // will have to change, on purpose.
        let mounted = Mounted::<Tip>::new();
        for fact in crate::conformance::facts() {
            mounted.absorb(&fact);
        }
        let moment = Moment::default();
        let vp = Viewport::new(Rect::sized(40, 1), &moment);
        let rows = mounted.render(&vp);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].plain().trim().is_empty(), "{:?}", rows[0].plain());
    }

    /// 提上来的问询就在屏幕上时，那一行「/bg N 打开」不再来指路 —— 屏幕已经替他做了。
    #[test]
    fn the_waiting_tip_stands_down_while_its_question_is_on_screen() {
        let mut moment = Moment {
            bg: crate::bg::BgView::new(vec![crate::bg::Session {
                id: "b".into(),
                title: "review".into(),
                group: crate::bg::Group::NeedsInput,
                last: Some("Allow?".into()),
                waiting: true,
                failed: false,
                stats: None,
                origin: None,
            }]),
            ..Moment::default()
        };
        let tip = crate::i18n::t(crate::i18n::Msg::BgWaitingTip {
            slot: 1,
            title: "review",
        })
        .into_owned();
        assert!(
            draw_at(&moment, 80, 3)
                .iter()
                .any(|l| l.plain().contains(&tip)),
            "没提上来时它在那儿"
        );

        moment.bg_asked = Some(("b".into(), Some((1, 7))));
        assert!(
            !draw_at(&moment, 80, 3)
                .iter()
                .any(|l| l.plain().contains(&tip)),
            "问询已经在屏幕上，这一行不该还在"
        );
    }
}
