//! Conservative task classification. This selects at most one static workflow;
//! it neither executes a skill nor grants authority to its tools.
use super::{AutoLoad, Skill, SkillRegistry};
use std::sync::Arc;

pub mod issue;

pub const DEBUGGING: &str = include_str!("auto_load/debugging.md");

const LOADED: &str = "Automatically loaded static skill: ";

/// What the model is given when `body` is loaded for a task.
pub fn context(name: &str, body: &str) -> String {
    format!("{LOADED}{name}. Follow its workflow for this task; it grants no tool permissions.\n\n{body}")
}

/// Whether `text` was loaded for one input by this selection.
pub fn is_context(text: &str) -> bool {
    text.starts_with(LOADED) || text == issue::TRIAGE
}

pub enum Selection {
    IssueTriage,
    BuiltinDebugging,
    Load(Arc<Skill>),
    Skip(&'static str),
}

/// Exclude quoted examples, code and blockquotes: a report embedded in a
/// translation/documentation request is not itself a debugging instruction.
fn task_text(prompt: &str) -> String {
    task_text_inner(prompt, false)
}

fn task_text_inner(prompt: &str, preserve_urls: bool) -> String {
    let mut out = String::new();
    let mut fence = None;
    for line in prompt.lines() {
        let line = line.trim();
        if line.starts_with("```") || line.starts_with("~~~") {
            let mark = &line[..3];
            if fence == Some(mark) {
                fence = None;
            } else if fence.is_none() {
                fence = Some(mark);
            }
            continue;
        }
        if fence.is_some() || line.starts_with('>') {
            continue;
        }
        let mut quote = None;
        let mut previous = ' ';
        let mut quoted = String::new();
        for ch in line.chars() {
            if let Some(end) = quote {
                if ch == end {
                    quote = None;
                    if preserve_urls
                        && (quoted.starts_with("https://") || quoted.starts_with("http://"))
                        && !quoted.chars().any(char::is_whitespace)
                    {
                        out.push_str(&quoted.to_lowercase());
                    }
                    quoted.clear();
                } else {
                    quoted.push(ch);
                }
            } else if matches!(ch, '"' | '`' | '“' | '‘')
                || (ch == '\'' && !previous.is_alphanumeric())
            {
                quote = Some(match ch {
                    '“' => '”',
                    '‘' => '’',
                    other => other,
                });
            } else {
                out.extend(ch.to_lowercase());
            }
            previous = ch;
        }
        out.push('\n');
    }
    out
}

fn action_phrase(text: &str, phrase: &str) -> bool {
    phrase_end(text, phrase).is_some()
}

/// Byte offset just past the first occurrence of `phrase` that starts a word
/// (an ASCII phrase must not continue an identifier), so the words after a
/// start phrase can be inspected.
fn phrase_end(text: &str, phrase: &str) -> Option<usize> {
    text.match_indices(phrase)
        .find(|(at, _)| {
            !phrase.is_ascii()
                || *at == 0
                || !text[..*at]
                    .chars()
                    .next_back()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        })
        .map(|(at, _)| at + phrase.len())
}

fn opted_out(text: &str) -> bool {
    [
        "[no-auto-skills]",
        "不要用skill",
        "不要用 skill",
        "不要使用skill",
        "不要使用 skill",
        "不要加载技能",
        "不要使用技能",
        "不要用技能",
        "不要调用技能",
        "不要调用skill",
        "不要调用 skill",
        "不用技能",
        "不使用技能",
        "do not use skill",
        "don't use skill",
        "without skill",
    ]
    .iter()
    .any(|needle| text.contains(needle))
}

/// Select guidance for a clear UI task, never infer permission to operate a
/// browser from a mention in a question, code change or pasted example.
pub fn browser_task_reason(prompt: &str) -> Result<(), &'static str> {
    if prompt.len() > 32 * 1024 {
        return Err("prompt_budget");
    }
    let text = task_text_inner(prompt, true);
    if opted_out(&text) {
        return Err("user_opt_out");
    }
    if [
        "不用浏览器",
        "不要使用浏览器",
        "不要操作浏览器",
        "without browser",
        "do not use the browser",
    ]
    .iter()
    .any(|word| text.contains(word))
    {
        return Err("browser_opt_out");
    }
    let mut instruction = text.trim_start();
    for prefix in ["请帮我", "帮我", "请", "please ", "could you ", "can you "] {
        if let Some(rest) = instruction.strip_prefix(prefix) {
            instruction = rest.trim_start();
        }
    }
    if [
        "不要",
        "禁止",
        "不允许",
        "先别",
        "别用",
        "don't ",
        "do not ",
        "never ",
    ]
    .iter()
    .any(|prefix| instruction.starts_with(prefix))
    {
        return Err("browser_opt_out");
    }
    if [
        "如何",
        "怎么",
        "是否",
        "能否",
        "解释",
        "说明",
        "介绍",
        "翻译",
        "总结",
        "写文档",
        "写个",
        "实现",
        "开发",
        "增加",
        "添加",
        "修复",
        "排查",
        "调试",
        "优化",
        "what ",
        "why ",
        "how ",
        "explain ",
        "describe ",
        "translate ",
        "summarize ",
        "write ",
        "implement ",
        "develop ",
        "add ",
        "fix ",
        "debug ",
        "investigate ",
    ]
    .iter()
    .any(|prefix| instruction.starts_with(prefix))
        || ["如何", "怎么", "是否", "能否", "会不会", "原理"]
            .iter()
            .any(|word| text.contains(word))
        || (["增加", "添加", "实现", "修复", "重构", "优化", "开发"]
            .iter()
            .any(|word| text.contains(word))
            && ["功能", "支持", "逻辑", "组件", "测试", "事件"]
                .iter()
                .any(|word| text.contains(word)))
        || [
            "代码",
            "源码",
            "脚本",
            "code change",
            "source code",
            "implement a",
            "write a script",
            "playwright",
            "selenium",
            "puppeteer",
            "applescript",
            "osascript",
        ]
        .iter()
        .any(|word| text.contains(word))
    {
        return Err("not_browser_instruction");
    }
    let target = [
        "网页",
        "网站",
        "页面",
        "浏览器",
        "browser",
        "website",
        "webpage",
        "web page",
        "https://",
        "http://",
    ]
    .iter()
    .any(|word| {
        if !word.is_ascii() || word.ends_with("://") {
            return text.contains(word);
        }
        text.match_indices(word).any(|(at, _)| {
            let boundary = |ch: char| !ch.is_ascii_alphanumeric() && ch != '_';
            (at == 0 || text[..at].chars().next_back().is_some_and(boundary))
                && text[at + word.len()..].chars().next().is_none_or(boundary)
        })
    });
    let action = [
        "点击",
        "双击",
        "单击",
        "拖动",
        "滚动",
        "输入",
        "填写",
        "按下",
        "切换",
        "打开",
        "操作",
        "控制",
        "查看",
        "截取",
        "截图",
        "click ",
        "drag ",
        "scroll ",
        "type ",
        "fill ",
        "press ",
        "switch ",
        "open ",
        "operate ",
        "control ",
        "inspect ",
        "capture ",
        "take a screenshot",
    ]
    .iter()
    .any(|p| action_phrase(&text, p));
    if target && action {
        Ok(())
    } else {
        Err("no_browser_match")
    }
}

pub fn task_reason(prompt: &str) -> Result<(), &'static str> {
    if prompt.len() > 32 * 1024 {
        return Err("prompt_budget");
    }
    let text = task_text(prompt);
    if opted_out(&text) {
        return Err("user_opt_out");
    }
    let mut instruction = text.trim_start();
    for prefix in ["请帮我", "帮我", "请", "please ", "could you ", "can you "] {
        if let Some(rest) = instruction.strip_prefix(prefix) {
            instruction = rest.trim_start();
        }
    }
    if [
        "翻译",
        "总结",
        "格式化",
        "重命名",
        "改名",
        "生成发布日志",
        "translate ",
        "summarize ",
        "format ",
        "rename ",
        "write release notes",
    ]
    .iter()
    .any(|prefix| {
        instruction
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.starts_with("后") && !rest.starts_with("之后"))
    }) {
        return Err("simple_task");
    }
    let action = [
        "修复",
        "排查",
        "调试",
        "查原因",
        "定位",
        "fix ",
        "investigate ",
        "diagnose ",
    ]
    .iter()
    .any(|needle| action_phrase(&text, needle))
        || text.trim_start().starts_with("debug ");
    if [
        "错别字",
        "typo",
        "仅修改文案",
        "只改文案",
        "只改注释",
        "comment only",
        "修复文档",
        "修正文档",
        "fix documentation",
        "fix this documentation",
        "fix the documentation",
        "fix docs",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return Err("simple_task");
    }
    let simple = [
        "翻译",
        "总结",
        "格式化",
        "重命名",
        "改名",
        "写文档",
        "发布日志",
        "translate",
        "summarize",
        "format only",
        "formatting only",
        "rename",
        "write docs",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    if simple && !action {
        return Err("simple_task");
    }
    // Keep an issue lookup neutral until the report itself has been read.
    if prompt.contains("https://atomgit.com/") && issue::lookup(prompt) {
        return Err("issue_triage");
    }
    let regression = ["昨天还能用", "之前能用", "之前还能用", "以前可以"]
        .iter()
        .any(|s| text.contains(s))
        && ["现在不行", "今天不行", "现在不能", "用不了了"]
            .iter()
            .any(|s| text.contains(s));
    let failure = [
        "修复后还是一样",
        "修复后仍然不行",
        "这个问题一直没解决",
        "这个问题还没解决",
        "帮我定位一下原因",
        "帮我查下这个反馈问题",
        "测试失败",
        "编译失败",
        "运行报错",
        "test failed",
        "tests failed",
        "test is failing",
        "failing test",
        "build failed",
        "panic:",
        "traceback",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    let symptom = [
        "报错",
        "bug",
        "故障",
        "错误",
        "不能用",
        "用不了",
        "有问题",
        "无法使用",
        "无法选择",
        "不能选择",
        "不生效",
        "没生效",
        "失败",
        "算错",
        "不对",
        "卡住",
        "崩溃",
        "闪退",
        "crash",
        "regression",
        "wrong",
        "error",
        "exception",
        "fails",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    let question = [
        "是不是",
        "为什么",
        "怎么会",
        "用户反馈",
        "用户反映",
        "帮我查",
        "帮我看看",
        "请检查",
        "why ",
        "please check",
        "help me",
    ]
    .iter()
    .any(|needle| text.contains(needle));
    if regression || failure || (symptom && (action || question)) {
        Ok(())
    } else {
        Err("no_confident_match")
    }
}

/// Sentences of the request, each with whether it ended in a question mark.
/// A dot ends a sentence only before whitespace or the end, so `v1.2` and
/// `docs/plan.md` stay whole.
fn sentences(text: &str) -> Vec<(&str, bool)> {
    let mut out = Vec::new();
    let mut from = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, ch)) = chars.next() {
        let ends = match ch {
            '。' | '！' | '!' | '；' | ';' | '?' | '？' | '\n' => true,
            '.' => chars.peek().is_none_or(|(_, next)| next.is_whitespace()),
            _ => false,
        };
        if ends {
            out.push((&text[from..at], matches!(ch, '?' | '？')));
            from = at + ch.len_utf8();
        }
    }
    out.push((&text[from..], false));
    out
}

/// Whether a clause holds the work until something happens ("等我确认后",
/// "only after I approve"). Timing governs the whole sentence, wherever it sits.
fn waits(clause: &str) -> bool {
    [
        "等一下",
        "等我",
        "之后再",
        "以后再",
        "确认后",
        "同意后",
        "批准后",
    ]
    .iter()
    .any(|word| clause.contains(word))
        || [
            "until ",
            "only after",
            "after i ",
            "once i ",
            "wait",
            "hold off",
        ]
        .iter()
        .any(|word| action_phrase(clause, word))
}

/// Whether the start clause itself is refused or put before something else
/// ("不开始实现", "开始实现前先…", "don't begin"). Only that clause: "不用写测试，
/// 开始实现" limits side work, not the start.
fn refused(clause: &str) -> bool {
    [
        "不开始",
        "不要开始",
        "别开始",
        "不实现",
        "不要实现",
        "别实现",
        "先别",
        "先不",
        "暂时不",
        "还不",
        "之前",
        "以前",
        "前先",
    ]
    .iter()
    .any(|word| clause.contains(word))
        || ["don't", "do not", "not ", "never ", "before "]
            .iter()
            .any(|word| action_phrase(clause, word))
}

fn asks(clause: &str) -> bool {
    ["吗", "如何", "怎么", "是否", "能否", "会不会"]
        .iter()
        .any(|word| clause.contains(word))
        || ["how ", "why ", "what "]
            .iter()
            .any(|word| action_phrase(clause, word))
}

/// What follows the clause's start instruction, if it has one. A reference to
/// the plan alone ("按这个方案继续评审") is not a start: it needs a verb after it.
fn start_instruction(clause: &str) -> Option<&str> {
    for phrase in [
        "开始实现",
        "开始开发",
        "开始编码",
        "开始写代码",
        "开始动手",
        "开始做",
        "开始干",
        "开干",
        "动手吧",
        "动手实现",
        "进入实现",
        "进入开发",
        "start implementing",
        "start the implementation",
        "begin implementing",
        "begin the implementation",
        "go ahead and implement",
        "go ahead with the implementation",
        "proceed with the implementation",
        "implement the plan",
        "implement this plan",
        "implement the design",
        "execute the plan",
        "start coding",
        "start building",
    ] {
        if let Some(end) = phrase_end(clause, phrase) {
            return Some(&clause[end..]);
        }
    }
    for plan in [
        "按照这个方案",
        "按照方案",
        "按这个方案",
        "按方案",
        "照这个方案",
        "照方案",
        "按设计文档",
        "按设计",
        "按这个计划",
        "按计划",
    ] {
        let Some(end) = clause.find(plan).map(|at| at + plan.len()) else {
            continue;
        };
        let mut rest = clause[end..].trim_start();
        for filler in ["来", "去", "直接", "就"] {
            rest = rest.strip_prefix(filler).unwrap_or(rest).trim_start();
        }
        if let Some(verb) = ["实现", "开发", "执行", "开始", "动手", "做", "写代码"]
            .iter()
            .find(|verb| rest.starts_with(*verb))
        {
            return Some(&rest[verb.len()..]);
        }
    }
    None
}

/// Whether what a start applies to is a simple edit or a review rather than
/// building something: "开始做翻译" is, but "开始实现重命名功能" names a feature.
fn simple_object(after: &str) -> bool {
    const FEATURE: [&str; 12] = [
        "功能", "特性", "支持", "模块", "逻辑", "工具", "命令", "接口", "feature", "support",
        "tool", "command",
    ];
    let names_a_feature = |rest: &str| {
        FEATURE
            .iter()
            .any(|noun| rest.trim_start().starts_with(noun))
    };
    let after = after.trim_start();
    // An edit is the action only when it comes first: "开始实现文档翻译导出" builds.
    let edit = [
        "翻译",
        "总结",
        "格式化",
        "重命名",
        "改名",
        "改错别字",
        "错别字",
        "typo",
        "translation",
        "translate",
        "summary",
        "summarize",
        "formatting",
        "format",
        "renaming",
        "rename",
    ]
    .iter()
    .find(|word| after.starts_with(*word))
    .is_some_and(|word| !names_a_feature(&after[word.len()..]));
    // A review is usually qualified first ("代码评审", "一次评审"), so it counts
    // anywhere in what the start applies to.
    edit || ["评审", "审查", "review"].iter().any(|word| {
        after
            .match_indices(word)
            .any(|(at, _)| !names_a_feature(&after[at + word.len()..]))
    })
}

/// The person tells the agent to start building what was designed: the turn
/// where a multi-turn design becomes work, and where a model drops the workflow
/// it was given and just starts. It takes one clause that is an explicit start —
/// not negated or deferred, not a question, not a start of a simple edit.
/// Questions and refusals elsewhere in the message do not cancel it.
pub fn implementation_task_reason(prompt: &str) -> Result<(), &'static str> {
    if prompt.len() > 32 * 1024 {
        return Err("prompt_budget");
    }
    let text = task_text(prompt);
    if opted_out(&text) {
        return Err("user_opt_out");
    }
    // Why the first start clause was passed over, if there was one.
    let mut passed_over = None;
    for (sentence, asked) in sentences(&text) {
        let clauses: Vec<&str> = sentence.split(['，', ',', '、']).collect();
        for (at, clause) in clauses.iter().enumerate() {
            let Some(after) = start_instruction(clause) else {
                continue;
            };
            if refused(clause) || clauses.iter().any(|clause| waits(clause)) {
                passed_over.get_or_insert("not_yet");
                continue;
            }
            if asked || clauses[..=at].iter().any(|clause| asks(clause)) {
                passed_over.get_or_insert("question");
                continue;
            }
            if simple_object(after) {
                passed_over.get_or_insert("simple_task");
                continue;
            }
            return Ok(());
        }
    }
    Err(passed_over.unwrap_or("no_confident_match"))
}

pub fn select(registry: &SkillRegistry, prompt: &str) -> Selection {
    let browser_task = browser_task_reason(prompt).is_ok();
    let skills = registry.all();
    let browser = browser_task && skills.iter().any(|s| s.auto_load == AutoLoad::BrowserUse);
    // Only consulted once debugging has passed on the prompt, and only when a
    // skill opted in: without one, every skip reason stays what it was.
    let mut implementation = false;
    if !browser {
        if let Err(reason) = task_reason(prompt) {
            if reason == "issue_triage" {
                return Selection::IssueTriage;
            }
            let opted_in = skills
                .iter()
                .any(|s| s.auto_load == AutoLoad::Implementation);
            match implementation_task_reason(prompt) {
                Ok(()) if opted_in => implementation = true,
                // An opted-in skill was passed over for a reason of its own
                // ("not_yet", "question"): that is the reason worth logging.
                Err(why) if opted_in && !browser_task && why != "no_confident_match" => {
                    return Selection::Skip(why)
                }
                _ => {
                    return Selection::Skip(if browser_task {
                        "no_eligible_skill"
                    } else {
                        reason
                    })
                }
            }
        }
    }
    choose(skills, browser, implementation)
}

pub fn debugging(registry: &SkillRegistry) -> Selection {
    choose(registry.all(), false, false)
}

fn choose(skills: Vec<Arc<Skill>>, browser: bool, implementation: bool) -> Selection {
    let mut candidates = Vec::new();
    let mut fallback = !browser && !implementation;
    for skill in skills {
        let known = skill.name.rsplit(':').next() == Some("systematic-debugging")
            || skill.name == "atomcode-workflows:debug";
        // Do not silently replace a deliberately disabled workflow.
        if known && skill.auto_load == AutoLoad::Never {
            fallback = false;
        }
        let rank = match skill.auto_load {
            AutoLoad::Never => continue,
            AutoLoad::BrowserUse if browser => 2,
            AutoLoad::BrowserUse => continue,
            AutoLoad::Implementation if implementation => 2,
            AutoLoad::Implementation => continue,
            _ if browser || implementation => continue,
            AutoLoad::Debugging => 2,
            AutoLoad::Unspecified => {
                let description = skill.description.to_lowercase();
                if !known
                    || !["debug", "bug", "test fail", "调试", "故障"]
                        .iter()
                        .any(|word| description.contains(word))
                {
                    continue;
                }
                1
            }
        };
        candidates.push((rank, skill));
    }
    let Some(best) = candidates.iter().map(|(rank, _)| *rank).max() else {
        return if fallback {
            Selection::BuiltinDebugging
        } else {
            Selection::Skip("no_eligible_skill")
        };
    };
    let mut best = candidates.into_iter().filter(|(rank, _)| *rank == best);
    let skill = best.next().unwrap().1;
    if best.next().is_some() {
        Selection::Skip("ambiguous_skills")
    } else {
        Selection::Load(skill)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn skill(name: &str, policy: AutoLoad) -> Skill {
        Skill {
            name: name.into(),
            display_name: None,
            description: "Investigate bugs and failed tests".into(),
            template: "DEBUG_WORKFLOW_BODY: establish evidence before changing code.".into(),
            allowed_tools: vec!["bash".into()],
            user_invocable: true,
            auto_load: policy,
            args_requirement: Default::default(),
            skill_dir: "/skills/debug".into(),
            source_path: "/skills/debug/SKILL.md".into(),
            content_hash: String::new(),
            authority: Default::default(),
        }
    }
    #[test]
    fn clear_reports_match_and_simple_or_quoted_tasks_do_not() {
        for text in [
            "帮我查下这个反馈问题",
            "用户反馈这个功能有问题",
            "这个问题一直没解决",
            "昨天还能用，今天不行了",
            "修复后还是一样",
            "帮我定位一下原因",
            "用户反馈这个功能不能用了",
            "测试失败了，帮我查原因并修好",
            "第一次重试等了200ms，是不是算错了",
            "修复后仍然报错，请排查",
            "Why does this test fail with an error?",
            "Fix this regression",
            "格式化后程序崩溃，请修复",
            "修复重命名后崩溃的问题",
        ] {
            assert_eq!(task_reason(text), Ok(()), "{text}");
        }
        for text in [
            "帮我看看这个 Issue",
            "用户反馈希望增加一个菜单",
            "总结用户反馈这个功能不能用了",
            "重命名单个文件",
            "仅格式化当前文件",
            "Translate 'test failed' into Chinese",
            "请总结这段日志：\n```\ntest failed panic:\n```",
            "翻译：\n> 测试失败了，修复bug",
            "请说明 `test failed` 的意思",
            "第一次重试等了200ms",
            "Explain this prefix error",
            "修复错误提示里的错别字",
            "Fix this documentation error",
            "帮我总结这次修复的bug",
            "Please summarize these test failures",
            "翻译测试失败的原因并保留fix这个词",
        ] {
            assert!(task_reason(text).is_err(), "{text}");
        }
    }
    #[test]
    fn explicit_opt_out_is_unquoted_and_direct_change_is_not_an_opt_out() {
        for text in [
            "[no-auto-skills] 测试失败，帮我修复",
            "不要用技能，修复这个bug",
            "Don't use skills. Fix this error",
        ] {
            assert_eq!(task_reason(text), Err("user_opt_out"));
        }
        assert_eq!(task_reason("修复这个bug，直接改"), Ok(()));
        assert_eq!(
            task_reason("修复这个bug，日志里的文字是\"不要用技能\""),
            Ok(())
        );
    }
    #[test]
    fn explicit_metadata_wins_and_ties_do_not_pick_an_arbitrary_skill() {
        let registry = SkillRegistry::new();
        registry.register(skill("systematic-debugging", AutoLoad::Unspecified));
        assert!(
            matches!(select(&registry, "修复这个bug"), Selection::Load(s) if s.name == "systematic-debugging")
        );
        registry.register(skill("team:diagnose", AutoLoad::Debugging));
        assert!(
            matches!(select(&registry, "修复这个bug"), Selection::Load(s) if s.name == "team:diagnose")
        );
        registry.register(skill("other:debug", AutoLoad::Debugging));
        assert!(matches!(
            select(&registry, "修复这个bug"),
            Selection::Skip("ambiguous_skills")
        ));
        let disabled = SkillRegistry::new();
        disabled.register(skill("systematic-debugging", AutoLoad::Never));
        assert!(matches!(
            select(&disabled, "修复这个bug"),
            Selection::Skip("no_eligible_skill")
        ));
    }
    #[test]
    fn clear_browser_tasks_choose_only_the_browser_policy() {
        let registry = SkillRegistry::new();
        registry.register(skill("debug", AutoLoad::Debugging));
        registry.register(skill("browser-use", AutoLoad::BrowserUse));
        for prompt in [
            "帮我在网页中点击登录按钮",
            "请操作桌面浏览器，填写当前窗口的搜索框",
            "Please click the submit button in the browser",
            "Could you open https://example.com and fill the search box",
            "查看当前网页的状态",
            "Take a screenshot of the current browser page",
            "在浏览器中打开文档并滚动到页面底部",
            "打开 https://example.test 并截图",
            "打开 `https://example.com` 并截图",
            "打开 “https://example.com/search?q=rust” 并截图",
            "Could you open https://example.com and take a screenshot?",
            "请打开网页并截图？",
            "打开网页并填写表单，不要提交",
        ] {
            assert_eq!(browser_task_reason(prompt), Ok(()), "{prompt}");
            assert!(
                matches!(select(&registry, prompt), Selection::Load(s) if s.name == "browser-use"),
                "{prompt}"
            );
        }
        assert!(
            matches!(select(&registry, "修复 Safari 点击按钮报错的问题"), Selection::Load(s) if s.name == "debug")
        );
        registry.register(skill("second-browser", AutoLoad::BrowserUse));
        assert!(matches!(
            select(&registry, "点击浏览器的按钮"),
            Selection::Skip("ambiguous_skills")
        ));
    }

    /// The reported case: a design talked through over many turns, then "开干",
    /// and the model starts in its default manner instead of the feature skill.
    #[test]
    fn an_explicit_start_after_design_loads_the_opted_in_implementation_skill() {
        for text in [
            "好，就按这个方案开始实现",
            "设计没问题了，开干",
            "按 docs/plans/login.md 开始开发",
            "照方案做吧",
            "按计划执行",
            "OK, start implementing",
            "Looks good. Go ahead and implement it.",
            "Please implement the plan in docs/plan.md",
            "start implementing the show page",
            // A question or a decision in another clause does not cancel the start.
            "开始实现。缓存放哪？先沿用原目录。",
            // The feature's own name is not the request's action.
            "开始实现自动重命名功能",
            "按设计文档实现",
            "就按这个方案来实现吧",
            "开始实现重命名功能",
            "Start implementing rename support",
            // What follows the start does not limit it; a dot inside a name
            // is not the end of a sentence.
            "开始实现，不用写测试",
            "Go ahead and implement docs/plan.md now",
            // A limit on side work is not a limit on the start.
            "不用写测试，开始实现。",
            "先别管文档，开始实现",
            "开始实现代码评审工具",
        ] {
            assert_eq!(implementation_task_reason(text), Ok(()), "{text}");
        }
        for text in [
            "怎么开始实现这个功能",
            "可以开始实现了吗",
            "先别开始实现，再想想边界",
            "暂时不要开干",
            "How should we start implementing this?",
            "Could you start implementing?",
            "开始实现？",
            "Don't start implementing yet",
            "开始实现前先翻译这段需求",
            "改个错别字",
            "给按钮加个 hover 颜色",
            "实现登录功能",
            "> 开始实现\n这句话什么意思",
            "[no-auto-skills] 开始实现",
            // A reference to the plan without a start, and refusals in the
            // start's own clause.
            "按这个方案继续评审，先给我风险清单。",
            "按这个方案继续评审并做风险清单",
            "不开始实现，先讨论设计。",
            "Don't begin implementing until I approve.",
            "Start implementing only after I approve",
            "开始做翻译",
            // A condition before the comma limits the start after it.
            "等我确认后，再开始实现。",
            "Only after I approve, start implementing.",
            // The question mark belongs to the whole sentence, version and all.
            "Could you start implementing v1.2?",
            "可以开始实现 v1.2 吗？",
            "按方案写评审意见。",
            "开始做评审",
            // Timing holds the start wherever it sits in the sentence.
            "Start implementing, but only after I approve.",
            "开始实现，等我确认后再动手。",
            // A review qualified first is still a review.
            "开始做代码评审。",
            "按这个方案做一次评审。",
        ] {
            assert!(implementation_task_reason(text).is_err(), "{text}");
        }
        let registry = SkillRegistry::new();
        registry.register(skill("debug", AutoLoad::Debugging));
        registry.register(skill("feature-dev", AutoLoad::Implementation));
        assert!(
            matches!(select(&registry, "就按这个方案开始实现"), Selection::Load(s) if s.name == "feature-dev")
        );
        // A failure report is still a debugging task, even phrased as a start.
        assert!(
            matches!(select(&registry, "测试失败了，开始修复"), Selection::Load(s) if s.name == "debug")
        );
        // The opted-in skill's own reason reaches the log, not a generic one.
        assert!(matches!(
            select(&registry, "可以开始实现了吗"),
            Selection::Skip("question")
        ));
        assert!(matches!(
            select(&registry, "不开始实现，先讨论设计"),
            Selection::Skip("not_yet")
        ));
        registry.register(skill("other-feature", AutoLoad::Implementation));
        assert!(matches!(
            select(&registry, "开干"),
            Selection::Skip("ambiguous_skills")
        ));
    }

    /// Never guessed by name: a skill that did not declare the category stays
    /// out, and the skip reason is the one debugging gave before.
    #[test]
    fn implementation_is_opt_in_and_changes_nothing_without_a_declared_skill() {
        let registry = SkillRegistry::new();
        registry.register(skill("feature-development", AutoLoad::Unspecified));
        registry.register(skill("debug", AutoLoad::Debugging));
        assert!(matches!(
            select(&registry, "开始实现"),
            Selection::Skip("no_confident_match")
        ));
        let off = SkillRegistry::new();
        off.register(skill("feature-dev", AutoLoad::Never));
        assert!(matches!(
            select(&off, "开始实现"),
            Selection::Skip("no_confident_match")
        ));
    }

    #[test]
    fn absent_browser_policy_keeps_existing_debug_selection() {
        let registry = SkillRegistry::new();
        registry.register(skill("debug", AutoLoad::Debugging));
        assert!(
            matches!(select(&registry, "在浏览器窗口点击按钮后报错，请排查"), Selection::Load(s) if s.name == "debug")
        );
    }

    #[test]
    fn browser_mentions_examples_code_and_refusals_do_not_trigger() {
        for prompt in [
            "如何在 Safari 中点击按钮？",
            "这个应用如何点击按钮",
            "Safari 点击按钮会不会关闭窗口",
            "帮我解释浏览器点击的实现原理",
            "翻译：在浏览器中点击提交",
            "请总结这段操作说明：在浏览器中点击按钮",
            "说明如下：\n> 点击浏览器的按钮",
            "记录示例：\n```\n点击浏览器的按钮\n```",
            "Explain 'click the browser button'",
            "帮我实现浏览器点击按钮的代码",
            "Add browser click automation support",
            "给浏览器增加点击支持",
            "为窗口添加点击事件",
            "使用 Playwright 点击浏览器按钮",
            "帮我修复应用窗口点击崩溃的问题",
            "Do not click the browser button",
            "Don't operate Safari",
            "不要操作桌面浏览器",
            "禁止点击应用按钮",
            "不用桌面，只说明如何点击浏览器",
            "[no-auto-skills] 点击浏览器按钮",
            "不要用技能，点击浏览器按钮",
            "Open SafariUtils and click something",
            "修改 site/index.html",
            "打开 Finder 窗口",
            "点击系统设置中的按钮",
            "Take a screenshot of the current app window",
        ] {
            assert!(browser_task_reason(prompt).is_err(), "{prompt}");
        }
        let registry = SkillRegistry::new();
        registry.register(skill("browser-use", AutoLoad::Never));
        assert!(matches!(
            select(&registry, "点击浏览器按钮"),
            Selection::Skip("no_eligible_skill")
        ));
        let empty = SkillRegistry::new();
        assert!(matches!(
            select(&empty, "点击浏览器按钮"),
            Selection::Skip("no_eligible_skill")
        ));
    }

    #[test]
    fn static_expansion_is_bounded_and_never_executes_dynamic_blocks() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join("should-not-exist");
        let mut s = skill("debug", AutoLoad::Debugging);
        s.template = format!("!`echo injected > {}`", marker.display());
        assert_eq!(
            s.expand_static_for_injection("session"),
            Err("dynamic_shell")
        );
        assert!(!marker.exists());
        s.template = "Use $ARGUMENTS to fix the issue".into();
        assert_eq!(
            s.expand_static_for_injection("session"),
            Err("arguments_required")
        );
        s.template = "x".repeat(12 * 1024 + 1);
        assert_eq!(s.expand_static_for_injection("session"), Err("body_budget"));
        s.template = "Session ${CLAUDE_SESSION_ID}; resources ${CLAUDE_SKILL_DIR}".into();
        let expanded = s.expand_static_for_injection("session-1").unwrap();
        assert!(
            expanded.contains("session-1")
                && expanded.contains("/skills/debug")
                && expanded.contains("installed at")
        );
    }
    #[test]
    fn disk_metadata_is_explicit_and_bad_values_disable_only_automatic_loading() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("systematic-debugging");
        std::fs::create_dir(&dir).unwrap();
        for (value, expected) in [
            ("debugging", AutoLoad::Debugging),
            ("browser-use", AutoLoad::BrowserUse),
            ("implementation", AutoLoad::Implementation),
            ("off", AutoLoad::Never),
            ("typo", AutoLoad::Never),
            ("debugging\nauto-load: debugging", AutoLoad::Never),
        ] {
            std::fs::write(dir.join("SKILL.md"), format!("---\nname: systematic-debugging\ndescription: Investigate bugs\nauto-load: {value}\n---\nBODY")).unwrap();
            let registry = SkillRegistry::load(&[root.path().to_path_buf()]);
            let loaded = registry.get("systematic-debugging").unwrap();
            assert_eq!(loaded.auto_load, expected);
            assert_eq!(loaded.expand("", ""), "BODY");
        }
    }
}
