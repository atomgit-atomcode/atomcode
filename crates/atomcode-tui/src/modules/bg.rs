//! 后台面板:放到后台的会话,画出来。
//!
//! 与 `/resume` 从同一个地方升起来。顶上一行暗色的说明(怎么打开、怎么回去、怎么
//! 退出),下面三组——`Needs input`(黄 `✱`)、`Working`、`Completed`(绿 `·`)——每行
//! 两列:会话名按组内最宽的对齐,右边一行摘要,超宽截断;选中那一行整行底色、名字
//! 加粗。底下一个输入框(写任务新开一个,或就地回复选中的那个),最底一行按键提示。
//!
//! 住在这儿的是**画**:会话**是什么**在 [`crate::bg::BgView`],按键在
//! [`crate::bg::key`]——这个模块不认宿主控制契约。

use crate::bg::{BgView, Group, Panel};
use crate::frame::{Line, Span, Style};
use crate::i18n::{t, t_verbatim, Msg};
use crate::module::{Height, View};
use crate::modules::chrome::{box_edge, caret_spans, pad_to, panel_edge};
use crate::moment::{Moment, Viewport};
use crate::theme::{self, Role};
use crate::width;

pub const ID: &str = "bg";
/// 列表最多画这么多行(组标题也算),和别的面板占同一块地方。
const MOST: usize = 16;

#[derive(Default)]
pub struct State;

pub struct Bg;

impl View for Bg {
    type State = State;

    fn id() -> &'static str {
        ID
    }

    fn absorb(_state: &mut State, _fact: &atomcode_harness::session::SessionEvent) {}

    fn render(_state: &State, vp: &Viewport<'_>) -> Vec<Line> {
        let Some(panel) = vp.moment.bg_panel.as_ref() else {
            return Vec::new();
        };
        let w = vp.rect.w as usize;
        if w == 0 || vp.rect.h == 0 {
            return Vec::new();
        }
        let view = &vp.moment.bg;
        layout(view, panel, usize::from(vp.rect.h))
            .into_iter()
            .map(|row| draw(view, panel, row, w, vp.moment.caps))
            .collect()
    }

    fn height(_state: &State, moment: &Moment, width: u16) -> Height {
        let Some(panel) = moment.bg_panel.as_ref() else {
            return Height::Hug(0);
        };
        if width == 0 {
            return Height::Hug(0);
        }
        Height::Hug(
            layout(&moment.bg, panel, usize::MAX)
                .len()
                .min(u16::MAX as usize) as u16,
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Rule,
    Top,
    Blank,
    Heading(Group),
    /// 画的顺序里的第几个会话。
    Session(usize),
    Nothing,
    /// 上下各有多少条不在视野里。
    Scroll {
        above: usize,
        below: usize,
    },
    BoxTop,
    Input,
    BoxBottom,
    Legend,
}

fn layout(view: &BgView, panel: &Panel, h: usize) -> Vec<Row> {
    if h == 0 {
        return Vec::new();
    }
    let mut listed = Vec::new();
    for group in Group::ALL {
        let members: Vec<usize> = view
            .sessions()
            .iter()
            .enumerate()
            .filter(|(_, session)| session.group == group)
            .map(|(at, _)| at)
            .collect();
        if !members.is_empty() {
            listed.push(Row::Heading(group));
            listed.extend(members.into_iter().map(Row::Session));
        }
    }
    let header = [Row::Rule, Row::Top, Row::Blank];
    let footer = [
        Row::Blank,
        Row::BoxTop,
        Row::Input,
        Row::BoxBottom,
        Row::Legend,
    ];
    let full_height = header.len() + listed.len().clamp(1, MOST) + footer.len();
    let (mut rows, footer) = if h >= full_height {
        (header.to_vec(), &footer[..])
    } else {
        // Keep the input and give the remaining rows to the session list.
        listed.retain(|row| matches!(row, Row::Session(_)));
        (
            if h >= 3 { vec![Row::Top] } else { Vec::new() },
            &[Row::Input][..],
        )
    };
    let budget = (h - rows.len() - footer.len()).min(MOST);
    if budget > 0 {
        if listed.is_empty() {
            rows.push(Row::Nothing);
        } else if listed.len() <= budget {
            rows.extend(listed);
        } else {
            let here = listed
                .iter()
                .position(|row| *row == Row::Session(panel.cursor))
                .unwrap_or(0);
            let room = if budget > 1 { budget - 1 } else { 1 };
            let from = here.saturating_sub(room / 2).min(listed.len() - room);
            let to = from + room;
            if budget > 1 {
                rows.push(Row::Scroll {
                    above: from,
                    below: listed.len() - to,
                });
            }
            rows.extend_from_slice(&listed[from..to]);
        }
    }
    rows.extend_from_slice(footer);
    rows
}

fn heading(group: Group) -> std::borrow::Cow<'static, str> {
    match group {
        Group::NeedsInput => t(Msg::BgGroupNeedsInput),
        Group::Working => t(Msg::BgGroupWorking),
        Group::Completed => t(Msg::BgGroupCompleted),
    }
}

fn draw(view: &BgView, panel: &Panel, row: Row, w: usize, caps: crate::caps::Caps) -> Line {
    match row {
        Row::Rule => panel_edge(w, caps),
        Row::Top => Line::styled(
            format!(
                "  {}",
                if panel.moved.is_some() {
                    t(Msg::BgPanelMoved)
                } else {
                    t(Msg::BgPanelLooking)
                }
            ),
            theme::fg(Role::Muted),
        )
        .truncate(w),
        Row::Blank => Line::empty(),
        Row::Heading(group) => Line::styled(
            format!("  {}", heading(group)),
            theme::fg(Role::Secondary).bold(),
        )
        .truncate(w),
        Row::Nothing => Line::styled(
            width::take_width(&format!("  {}", t(Msg::BgPanelEmpty)), w),
            theme::fg(Role::Muted),
        ),
        Row::Scroll { above, below } => Line::styled(
            width::take_width(&format!("  ↑{above} ↓{below}"), w),
            theme::fg(Role::Muted),
        ),
        Row::Session(at) => session_line(view, panel, at, w),
        Row::BoxTop => box_edge(w, caps, true),
        Row::BoxBottom => box_edge(w, caps, false),
        Row::Input => input_line(view, panel, w, caps),
        Row::Legend if panel.waiting_note => Line::styled(
            format!("  {}", t(Msg::BgReplyWaiting)),
            theme::fg(Role::Warning),
        )
        .truncate(w),
        Row::Legend => Line::styled(
            format!(
                "  {}",
                if panel.keys {
                    t(Msg::BgKeys)
                } else {
                    t(Msg::BgLegend)
                }
            ),
            theme::fg(Role::Muted),
        )
        .truncate(w),
    }
}

/// 一行会话:记号、按组内最宽对齐的名字、一行摘要。
fn session_line(view: &BgView, panel: &Panel, at: usize, w: usize) -> Line {
    let Some(session) = view.at(at) else {
        return Line::empty();
    };
    let here = at == panel.cursor;
    let base = if here {
        theme::bg(Role::PanelSelBg).under(theme::fg(Role::PanelFg))
    } else {
        Style::new()
    };
    let (mark, mark_style) = match session.group {
        Group::NeedsInput => ("✱", theme::fg(Role::Warning)),
        Group::Working => ("◦", theme::fg(Role::Accent)),
        Group::Completed => ("·", theme::fg(Role::Success)),
    };
    // 名字这一列按**这一组**最宽的对齐,但不许吃掉超过一半的宽度——否则一个很长的
    // 名字会把摘要挤得一个字也不剩。
    let widest = view
        .sessions()
        .iter()
        .filter(|s| s.group == session.group)
        .map(|s| width::str_width(&s.title))
        .max()
        .unwrap_or(0)
        .min(w / 2);
    let title = width::take_width(&session.title, widest);
    let pad = widest.saturating_sub(width::str_width(&title));
    let title_style = if here {
        base.under(theme::fg(Role::PanelFg)).bold()
    } else {
        base.under(theme::fg(Role::PanelFg))
    };
    let replying = panel.replying.as_deref() == Some(session.id.as_str());
    // 标了待删的那一行说的是「再按一次」:此刻人要读的就是这一句。
    let armed = panel.armed.as_deref() == Some(session.id.as_str());
    let mut last = if armed {
        t(Msg::BgDropArmed).into_owned()
    } else {
        session
            .last
            .clone()
            .unwrap_or_else(|| t(Msg::BgNothingSaid).into_owned())
    };
    // 做完了就把这次活花掉的接在后面(`2 轮 · 2 工具 · 32.7s · …`):它已经是历史,
    // 而这一列本来就是给"这个会话眼下什么状况"看的。
    if session.group == Group::Completed && !armed {
        let figures = crate::bg::figures(session.stats);
        if !figures.is_empty() {
            last = format!("{last}  {figures}");
        }
    }
    let spans = vec![
        Span::styled("  ", base),
        Span::styled(mark, base.under(mark_style)),
        Span::styled(" ", base),
        Span::styled(format!("{title}{}", " ".repeat(pad)), title_style),
        Span::styled("   ", base),
        Span::styled(
            last,
            base.under(theme::fg(if armed {
                Role::Error
            } else if replying {
                Role::Warning
            } else {
                Role::Muted
            })),
        ),
    ];
    pad_to(Line::from_spans(spans).truncate(w), w, base)
}

/// 输入框里那一行:写着的字(带光标),或者占位的那句。
fn input_line(view: &BgView, panel: &Panel, w: usize, caps: crate::caps::Caps) -> Line {
    use crate::caps::Glyph;
    let lead = Span::styled(
        width::take_width(
            &format!("{} ", caps.g(Glyph::Vertical)),
            w.saturating_sub(1),
        ),
        theme::fg(Role::Border),
    );
    let mut spans = vec![lead];
    if let Some(title) = panel
        .replying
        .as_deref()
        .and_then(|id| view.position(id))
        .and_then(|at| view.at(at))
        .map(|s| s.title.clone())
    {
        let left = w.saturating_sub(spans.iter().map(Span::width).sum());
        spans.push(Span::styled(
            width::take_width(
                &format!("{} ", t_verbatim(Msg::BgReplyTo { title: &title })),
                left.saturating_sub(8),
            ),
            theme::fg(Role::Warning),
        ));
    }
    let room = w.saturating_sub(spans.iter().map(Span::width).sum());
    spans.extend(caret_spans(
        &panel.input,
        panel.input.len(),
        theme::fg(Role::PanelFg),
        room,
        caps,
    ));
    if panel.input.is_empty() && panel.replying.is_none() {
        spans.push(Span::styled(
            t(Msg::BgPlaceholder).into_owned(),
            theme::fg(Role::Muted),
        ));
    }
    Line::from_spans(spans).truncate(w)
}

/// 命中测试要的:每一屏行对应画的顺序里的第几个会话。
pub struct Geometry {
    rows: Vec<Option<usize>>,
}

impl Geometry {
    /// 第 `row` 屏行是哪个会话,不在会话行上就是 `None`。
    pub fn session_at(&self, row: usize) -> Option<usize> {
        self.rows.get(row).copied().flatten()
    }
}

/// 和 `render` 同一份布局,所以点到的就是画在那儿的。
pub fn geometry(moment: &Moment, h: usize) -> Geometry {
    let Some(panel) = moment.bg_panel.as_ref() else {
        return Geometry { rows: Vec::new() };
    };
    Geometry {
        rows: layout(&moment.bg, panel, h)
            .into_iter()
            .map(|row| match row {
                Row::Session(at) => Some(at),
                _ => None,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bg::Session;

    fn session(id: &str, title: &str, group: Group, last: &str) -> Session {
        Session {
            id: id.into(),
            title: title.into(),
            group,
            last: Some(last.into()),
            waiting: false,
            failed: false,
            origin: None,
            stats: None,
        }
    }

    fn text(view: &BgView, panel: &Panel, w: usize) -> Vec<String> {
        layout(view, panel, usize::MAX)
            .into_iter()
            .map(|row| draw(view, panel, row, w, crate::caps::Caps::default()).plain())
            .collect()
    }

    /// 三组按固定顺序出现,空组不画标题;名字按组内最宽的对齐。
    #[test]
    fn groups_come_in_order_and_titles_line_up() {
        let view = BgView::new(vec![
            session("a", "短", Group::Completed, "改完了"),
            session("b", "Rewind 计算问题", Group::Completed, "三处都修了"),
            session("c", "跑测试", Group::NeedsInput, "可以改 src/lib.rs 吗?"),
        ]);
        let panel = Panel::new(None);
        let lines = text(&view, &panel, 80);
        let find = |needle: &str| lines.iter().position(|l| l.contains(needle));
        let needs = find(&t(Msg::BgGroupNeedsInput)).expect("needs-input heading");
        let done = find(&t(Msg::BgGroupCompleted)).expect("completed heading");
        assert!(needs < done, "{lines:#?}");
        assert!(
            find(&t(Msg::BgGroupWorking)).is_none(),
            "空组不画标题:{lines:#?}"
        );
        let column = |needle: &str| {
            let line = &lines[find(needle).unwrap()];
            width::str_width(line.split(needle).next().unwrap_or(""))
        };
        assert_eq!(column("改完了"), column("三处都修了"), "{lines:#?}");
        assert!(lines.iter().any(|l| l.contains('✱')), "{lines:#?}");
    }

    #[test]
    fn the_box_says_what_it_is_for_until_something_is_typed() {
        let view = BgView::new(Vec::new());
        let mut panel = Panel::new(None);
        let shown = text(&view, &panel, 80).join("\n");
        assert!(shown.contains(&*t(Msg::BgPlaceholder)), "{shown}");
        assert!(shown.contains(&*t(Msg::BgPanelEmpty)), "{shown}");
        panel.input = "跑一遍测试".into();
        let shown = text(&view, &panel, 80).join("\n");
        assert!(!shown.contains(&*t(Msg::BgPlaceholder)), "{shown}");
        assert!(shown.contains("跑一遍测试"), "{shown}");
    }

    #[test]
    fn short_background_panels_keep_the_input_and_selected_session() {
        let view = BgView::new(
            (0..30)
                .map(|at| session(&at.to_string(), "task", Group::Working, "running"))
                .collect(),
        );
        let mut panel = Panel::new(None);
        panel.cursor = 24;
        let moment = Moment {
            bg: view,
            bg_panel: Some(panel),
            ..Moment::default()
        };
        let panel = moment.bg_panel.as_ref().unwrap();
        for height in 1..=24 {
            let rows = layout(&moment.bg, panel, height);
            assert!(rows.len() <= height);
            assert!(rows.contains(&Row::Input));
            if height >= 2 {
                let at = rows
                    .iter()
                    .position(|row| *row == Row::Session(panel.cursor))
                    .unwrap();
                assert_eq!(geometry(&moment, height).session_at(at), Some(panel.cursor));
            }
        }
    }

    #[test]
    fn input_carets_survive_long_background_reply_titles() {
        let view = BgView::new(vec![session(
            "a",
            &"long title ".repeat(10),
            Group::NeedsInput,
            "question",
        )]);
        let mut panel = Panel::new(None);
        for replying in [None, Some("a".to_string())] {
            panel.replying = replying;
            for value in ["", "long reply ".repeat(10).as_str()] {
                panel.input = value.into();
                for w in [1, 8, 20, 80] {
                    let line = input_line(&view, &panel, w, crate::caps::Caps::default());
                    assert!(line.width() <= w);
                    assert!(
                        line.spans.iter().any(|s| s.style.reverse && s.width() > 0),
                        "{line:?}"
                    );
                }
            }
        }
    }
}
