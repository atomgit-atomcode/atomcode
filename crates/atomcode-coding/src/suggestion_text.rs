//! Which model answers may stand in the input box as "what to say next".
//!
//! The person sends a suggestion with two keys, as their own words. So a wrong
//! one must not get there: a question, the assistant speaking for itself,
//! thanks, a way of saying "nothing". A right one must not be lost over its
//! dressing either: models put a full stop, a label or quotes around the same
//! words, and `修复 #1938` or `2` is a whole answer.

use crate::next_prompt_suggestion::is_structured_side_output;

const MAX_CHARS: usize = 80;
const MAX_ENGLISH_WORDS: usize = 12;

pub(crate) fn sanitize_next_prompt_suggestion(raw: &str) -> Option<String> {
    if is_structured_side_output(raw) {
        return None;
    }
    // One line of words. Fences and a line that is only a label are dressing;
    // a second line is a second thought.
    let mut lines = raw
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"))
        .map(undress)
        .filter(|line| !line.is_empty());
    let suggestion = lines.next()?;
    if lines.next().is_some() || suggestion.chars().any(is_unprintable) {
        return None;
    }
    let suggestion = suggestion.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars = suggestion.chars().count();
    let usable = chars <= MAX_CHARS
        && suggestion.chars().any(char::is_alphanumeric)
        && !(suggestion.is_ascii() && suggestion.split(' ').count() > MAX_ENGLISH_WORDS)
        && !asks(&suggestion)
        && !says_nothing(&suggestion)
        && !is_the_assistants(&suggestion);
    usable.then_some(suggestion)
}

/// Whether the closing reply asks the person something, so that there is an answer
/// to suggest. After a reply that only reports, 148 of 153 guesses came back empty,
/// and each was paid for like the others.
///
/// A question may stand above the choices it offers, so a question mark counts
/// anywhere near the end. Words that ask without one count in the last paragraph
/// only: further up they mostly tell what was looked into. Code, quotes and headings
/// are not the reply speaking. When in doubt this says yes: that costs one request,
/// and a missed question costs the person the suggestion.
pub(crate) fn asks_the_person(reply: &str) -> bool {
    const LINES: usize = 12;
    const PHRASES: &str = "should i |shall i |would you like|do you want|please confirm|please choose|please provide|please tell me|let me know which|let me know whether|let me know what|let me know how|which one|which of";
    // i18n-exempt: what a model writes, looked for and not shown
    const PHRASES_ZH: &str = "是否|要不要|需要我|请确认|请选择|请决定|请提供|请回复|请告诉|你来定|由你决定|哪个|哪种|哪一";
    let mut fenced = false;
    let mut lines = Vec::new();
    for line in reply.lines().map(str::trim) {
        if line.starts_with("```") {
            fenced = !fenced;
        } else if !fenced && !line.starts_with(['>', '#']) {
            // Every other piece between backticks is code.
            lines.push(line.split('`').step_by(2).collect::<Vec<_>>().join(" "));
        }
    }
    let written = || lines.iter().rev().skip_while(|line| line.is_empty());
    let paragraph = written()
        .take_while(|line| !line.is_empty())
        .map(|line| line.to_lowercase())
        .collect::<Vec<_>>();
    written()
        .filter(|line| !line.is_empty())
        .take(LINES)
        .any(|line| has_question_mark(line))
        || either(PHRASES, PHRASES_ZH)
            .any(|phrase| paragraph.iter().any(|line| line.contains(phrase)))
}

/// A `?` inside an address or a path (`/list?page=2`, `a?.b`) asks nothing.
fn has_question_mark(line: &str) -> bool {
    line.contains(['？', '؟'])
        || line.match_indices('?').any(|(at, _)| {
            line[at + 1..]
                .chars()
                .next()
                .is_none_or(|next| !next.is_alphanumeric() && !"=&/.".contains(next))
        })
}

/// The words without what a model puts around them, applied until nothing more
/// comes off: `- **建议：**「继续。」` is `继续`.
fn undress(line: &str) -> String {
    const PAIRS: &[(char, char)] = &[
        ('"', '"'),
        ('\'', '\''),
        ('`', '`'),
        ('“', '”'),
        ('‘', '’'),
        ('「', '」'),
        ('『', '』'),
    ];
    let mut text = line.trim();
    let bold;
    if text.matches("**").count() % 2 == 0 && text.contains("**") {
        bold = text.replace("**", "");
        text = bold.trim();
    }
    loop {
        let before = text.len();
        for mark in ["- ", "* ", "> ", "• "] {
            text = text.strip_prefix(mark).unwrap_or(text).trim_start();
        }
        text = without_label(text);
        for (open, close) in PAIRS {
            let inner = text
                .strip_prefix(*open)
                .and_then(|text| text.strip_suffix(*close));
            if let Some(inner) = inner.filter(|inner| !inner.contains([*open, *close])) {
                text = inner.trim();
            }
        }
        text = text
            .trim_end_matches(['.', '。', ';', '；', '!', '！', '…', '～'])
            .trim_end();
        if text.len() == before {
            return text.to_owned();
        }
    }
}

fn without_label(text: &str) -> &str {
    const LABELS: &str = "suggestion|suggested prompt|next prompt|next message|next step|user";
    // i18n-exempt: what a model answers, looked for and not shown
    const LABELS_ZH: &str = "建议|下一步建议|下一步|下一句|用户|用户输入";
    either(LABELS, LABELS_ZH)
        .find_map(|label| {
            text.get(..label.len())?
                .eq_ignore_ascii_case(label)
                .then(|| text[label.len()..].trim_start())?
                .strip_prefix([':', '：'])
        })
        .map_or(text, str::trim_start)
}

/// The words of two `|`-separated lists, one a language.
fn either(words: &'static str, words_zh: &'static str) -> impl Iterator<Item = &'static str> {
    words.split('|').chain(words_zh.split('|'))
}

fn is_unprintable(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

/// A question to the person is the assistant's. `?` inside is not one:
/// `修复 a?.b 的报错`.
fn asks(text: &str) -> bool {
    text.ends_with(['?', '？']) || text.contains('？') || text.contains("? ")
}

/// The ways a model says there is no obvious next prompt, `<none>` aside.
fn says_nothing(text: &str) -> bool {
    const WORDS: &str =
        "none|null|nil|n/a|na|nothing|empty|no suggestion|no suggestions|unclear|not obvious";
    // i18n-exempt: what a model answers, looked for and not shown
    const WORDS_ZH: &str = "无|暂无|没有|空|无建议|没有建议|暂无建议|无下一步|没有下一步|不明确";
    const OPENINGS: &str = "no obvious|no clear";
    // i18n-exempt: what a model answers, looked for and not shown
    const OPENINGS_ZH: &str = "无明显|没有明显|无明确|没有明确|暂无明|不明显";
    let lower = text.to_lowercase();
    let bare = lower
        .trim_matches(|c: char| "<>()（）[]【】".contains(c))
        .trim();
    lower.contains("<none>")
        || either(WORDS, WORDS_ZH).any(|word| bare == word)
        || either(OPENINGS, OPENINGS_ZH).any(|opening| bare.starts_with(opening))
}

/// Thanks and praise, and the assistant saying what it will do — also after a
/// "好的，".
fn is_the_assistants(text: &str) -> bool {
    const OPENINGS: &str = "thanks|thank you|looks good|great job|well done|let me|i'll|i’ll|i will|i'm going to|i can|here's|here is|assistant:";
    // i18n-exempt: what a model answers, looked for and not shown
    const OPENINGS_ZH: &str = "谢谢|感谢|多谢|辛苦了|很好|太好了|太棒了|不错|干得好|干得漂亮|做得好|做得不错|我来|我会|我将|我帮你|我这就|我马上|让我|接下来我|助手：|助手:";
    let opens_as_one = |text: &str| {
        OPENINGS_ZH
            .split('|')
            .any(|opening| text.starts_with(opening))
            || OPENINGS.split('|').any(|opening| {
                text.strip_prefix(opening).is_some_and(|rest| {
                    opening.ends_with(':') || !rest.starts_with(char::is_alphanumeric)
                })
            })
    };
    let lower = text.to_lowercase();
    // i18n-exempt: what a model answers, looked for and not shown
    let after_assent = ["好的", "好", "可以", "ok", "okay", "sure"]
        .iter()
        .filter_map(|assent| lower.strip_prefix(assent))
        .find_map(|rest| rest.strip_prefix(['，', ',', '。', '！', '!']));
    opens_as_one(&lower) || after_assent.is_some_and(|rest| opens_as_one(rest.trim_start()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_that_asks_is_told_from_one_that_reports() {
        for asking in [
            "改好了，41 项测试全部通过。要提交吗？",
            "已定位问题，是否直接打补丁",
            "两种格式都行，用哪种由你决定。",
            "Done. Should I push it?",
            "Two ways to fix this. Please choose one.",
            // The choices come after the question, and a code block after them.
            "导出成什么格式？\n\n1. JSON\n2. YAML\n\n```json\n{}\n```",
            "Which port should it use?\n\n- 8080\n- 9090",
        ] {
            assert!(asks_the_person(asking), "{asking:?}");
        }
        for reporting in [
            "",
            "done",
            "改好了，41 项测试全部通过。",
            "已提交为 `7059323`，没有推送。如需调整请直接说。",
            "Fixed the parser and added a test. All 41 pass.",
            // Looked into, quoted, named, or code: not put to the person.
            "先查了是否会重复触发，不会。\n\n已修好，测试通过。",
            "> 要不要加缓存？\n\n这一条已经处理。",
            "## 为什么会崩溃？\n\n空输入没有判断，已补上。",
            "请求 /list?page=2 和 `a?.b` 都已改好。",
            "已加上：\n\n```sh\nread -p \"Continue? \" answer\n```",
        ] {
            assert!(!asks_the_person(reporting), "{reporting:?}");
        }
    }

    #[test]
    fn a_usable_suggestion_is_not_lost_over_its_dressing() {
        for (raw, kept) in [
            ("审计下代码改动", "审计下代码改动"),
            ("run the focused tests", "run the focused tests"),
            ("好，直接把补丁打进去", "好，直接把补丁打进去"),
            // Around it.
            ("继续\n", "继续"),
            ("\n\n继续\r\n", "继续"),
            ("  跑一下测试。 ", "跑一下测试"),
            ("跑一下测试！", "跑一下测试"),
            ("Run the tests.", "Run the tests"),
            ("继续……", "继续"),
            ("「继续」", "继续"),
            ("\"跑一下测试。\"", "跑一下测试"),
            ("`跑一下测试`", "跑一下测试"),
            ("**跑一下测试**", "跑一下测试"),
            ("- 继续", "继续"),
            ("建议：继续", "继续"),
            ("用户：继续", "继续"),
            ("Suggestion: continue", "continue"),
            ("- **下一步：** 「跑一下测试。」", "跑一下测试"),
            ("建议：\n继续", "继续"),
            ("```\n继续\n```", "继续"),
            // Inside it.
            ("修复 #1938", "修复 #1938"),
            ("运行 `cargo fmt`", "运行 `cargo fmt`"),
            ("把 *.log 加进 .gitignore", "把 *.log 加进 .gitignore"),
            ("修复 a?.b 的报错", "修复 a?.b 的报错"),
            ("发布 v5.3.3", "发布 v5.3.3"),
            ("改好！然后跑测试", "改好！然后跑测试"),
            ("/compact", "/compact"),
            // An answer to a choice.
            ("2", "2"),
            ("是", "是"),
            ("A", "A"),
            ("y", "y"),
            // Words that begin like a refusal and are not one.
            ("无效的配置也要提示", "无效的配置也要提示"),
            ("letter 模板也改一下", "letter 模板也改一下"),
            ("好的，提交吧", "好的，提交吧"),
            ("把让我确认的那步去掉", "把让我确认的那步去掉"),
        ] {
            assert_eq!(
                sanitize_next_prompt_suggestion(raw).as_deref(),
                Some(kept),
                "{raw:?}"
            );
        }
    }

    #[test]
    fn what_the_person_would_not_say_is_never_offered() {
        for raw in [
            // Nothing.
            "",
            " \n ",
            "<none>",
            "None",
            "none.",
            "无",
            "暂无",
            "（无）",
            "(none)",
            "N/A",
            "null",
            "无明显下一步",
            "没有明显的下一步",
            "No obvious next step.",
            "建议：无",
            "建议：",
            // A question.
            "下一步做什么？",
            "What next?",
            "要继续吗？还是先提交",
            // Thanks and praise.
            "谢谢",
            "很好",
            "太好了！继续",
            "looks good",
            "Thanks!",
            // The assistant.
            "I will run the tests",
            "I'll commit it",
            "我来跑测试",
            "我会先修复它",
            "让我看看日志",
            "好的，我来修复",
            "Sure, let me check",
            "助手：继续",
            "Assistant: done",
            // Not one line of words.
            "继续\n然后提交",
            "1. 继续\n2. 提交",
            "---",
            "继\t续\u{7}",
            "\u{1b}[31m继续",
            "\u{202e}继续",
        ] {
            assert_eq!(sanitize_next_prompt_suggestion(raw), None, "{raw:?}");
        }
        assert_eq!(sanitize_next_prompt_suggestion(&"长".repeat(81)), None);
        assert_eq!(sanitize_next_prompt_suggestion(&"a ".repeat(13)), None);
    }
}
