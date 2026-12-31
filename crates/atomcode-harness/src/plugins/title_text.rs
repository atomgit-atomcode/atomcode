//! What a session may be called: a line cut from what the person wrote, or the
//! line a model answered with.
//!
//! Both end up in a session list, on the composer and in the terminal's window
//! title, so neither may carry control characters, and both are one short line.
//! A model's answer needs more than that: asked for "nothing but the title" it
//! still sends `**标题：** …`, a sentence announcing the title, or JSON.

/// A title cut from the person's own prompt. Their wording stays; only what
/// marks a line up (`# `, `- `, quotes around all of it) goes.
pub(super) fn from_prompt(text: &str, max_words: usize, max_bytes: usize) -> Option<String> {
    let text = printable(text);
    let line = lines(&text)
        .map(|line| undress(line, false))
        .find(|line| !line.is_empty())?;
    bounded(&line, max_words, max_bytes)
}

/// The title in a model's answer, or `None` when there is none in it.
pub(super) fn from_answer(raw: &str, max_words: usize, max_bytes: usize) -> Option<String> {
    let text = printable(raw);
    // A model whose thinking leaked into its answer names the session after it.
    let text = text
        .rsplit_once("</think>")
        .map_or(&*text, |(_, rest)| rest);
    let lines: Vec<&str> = lines(text).collect();
    if lines.first().is_some_and(|line| line.starts_with('{')) {
        let object: serde_json::Value = serde_json::from_str(&lines.join("\n")).ok()?;
        let named = ["title", "name"]
            .iter()
            .find_map(|key| object.get(key)?.as_str())?;
        return from_prompt(named, max_words, max_bytes);
    }
    for (at, line) in lines.iter().enumerate() {
        let line = undress(line, true);
        let last = at + 1 == lines.len();
        let Some(line) = without_announcement(&line, last) else {
            continue;
        };
        let line = undress(line, true);
        if !line.is_empty() {
            return bounded(&line, max_words, max_bytes);
        }
    }
    None
}

/// Whether a prompt only answers what was said before it — "可以", "继续", "2",
/// "好的，提交吧" — and so says nothing about what the session is about.
///
/// Short on purpose. A prompt wrongly taken for a reply costs a title its
/// newest detail; one wrongly kept can become the whole title.
pub(super) fn only_replies(text: &str) -> bool {
    const REPLIES: &str = "ok|okay|yes|yep|sure|thanks|thank you|lgtm|continue|go on|go ahead|proceed|next|retry|commit|push|commit it|commit and push|do it";
    // i18n-exempt: what a person types, looked for and not shown
    const REPLIES_ZH: &str = "继续|继续吧|接着做|可以|好的|是的|没问题|同意|确认|开始|开始吧|下一步|重试|再试一次|提交|提交吧|推送|提交并推送|提交推送|合并|谢谢";
    const OPENINGS: &str = "ok|okay|yes|yep|sure";
    // i18n-exempt: what a person types, looked for and not shown
    const OPENINGS_ZH: &str = "可以|好的|好|行|是的|对|嗯|没问题|同意|确认";
    let text = text
        .trim()
        .trim_end_matches(|c: char| c.is_whitespace() || is_end_mark(c))
        .to_lowercase();
    let length = text.chars().count();
    if length <= 2 || either(REPLIES, REPLIES_ZH).any(|reply| reply == text) {
        return true;
    }
    let chore = |a: &str, b: &str| text.contains(a) && text.contains(b);
    // i18n-exempt: what a person types, looked for and not shown
    if length <= 40 && (chore("提交", "推送") || chore("commit", "push")) {
        return true;
    }
    let short = if text.is_ascii() {
        text.split_whitespace().count() <= 5
    } else {
        length <= 12
    };
    short
        && either(OPENINGS, OPENINGS_ZH).any(|opening| {
            text.strip_prefix(opening)
                .is_some_and(|rest| rest.starts_with(is_end_mark))
        })
}

/// The words of two `|`-separated lists, one a language.
fn either(words: &'static str, words_zh: &'static str) -> impl Iterator<Item = &'static str> {
    words.split('|').chain(words_zh.split('|'))
}

fn is_end_mark(c: char) -> bool {
    matches!(
        c,
        '.' | '。' | ',' | '，' | ':' | '：' | ';' | '；' | '!' | '！' | '、' | '~' | '～'
    )
}

/// The lines that say something: no blank ones, no code fences.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("```"))
}

/// Text without anything a terminal acts on: escape sequences are removed
/// whole, other control characters become spaces, and the marks that reorder
/// or hide text go.
fn printable(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(&c) = chars.get(at) {
        at += 1;
        match c {
            '\u{1b}' => at += escape_len(&chars[at..]),
            '\n' | '\r' => out.push('\n'),
            '\u{200b}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}' => {}
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// How many characters after an ESC belong to its sequence. One without an end
/// takes only its opening, so it cannot swallow the rest of the text.
fn escape_len(rest: &[char]) -> usize {
    match rest.first() {
        // CSI: up to its final byte.
        Some('[') => rest[1..]
            .iter()
            .position(|c| matches!(c, '\u{40}'..='\u{7e}'))
            .map_or(1, |end| end + 2),
        // OSC and the other strings: up to BEL or ESC \.
        Some(']' | 'P' | '^' | '_') => rest
            .iter()
            .position(|c| matches!(c, '\u{7}' | '\u{1b}'))
            .map_or(1, |end| match rest[end] {
                '\u{1b}' if rest.get(end + 1) == Some(&'\\') => end + 2,
                '\u{1b}' => end,
                _ => end + 1,
            }),
        Some(c) if c.is_ascii() && !c.is_control() => 1,
        _ => 0,
    }
}

/// A line without what is around the words: heading, list and quote marks, and
/// quotes that enclose all of it. `answer` also takes off what only a model
/// adds: bold marks, a `标题：` label, a `<title>` tag, book-title brackets.
fn undress(line: &str, answer: bool) -> String {
    const QUOTES: &[(&str, &str)] = &[
        ("\"", "\""),
        ("'", "'"),
        ("`", "`"),
        ("“", "”"),
        ("‘", "’"),
        ("「", "」"),
        ("『", "』"),
    ];
    const BRACKETS: &[(&str, &str)] = &[
        ("《", "》"),
        ("【", "】"),
        ("__", "__"),
        ("*", "*"),
        ("_", "_"),
    ];
    let mut text = line.trim().to_owned();
    if answer {
        if text.matches("**").count() % 2 == 0 {
            text = text.replace("**", "");
        }
        text = without_tags(&text);
    }
    loop {
        let before = text.len();
        text = without_line_mark(&text).to_owned();
        if answer {
            text = without_label(&text).to_owned();
        }
        let brackets = if answer { BRACKETS } else { &[] };
        for (open, close) in QUOTES.iter().chain(brackets) {
            text = without_pair(&text, open, close).trim().to_owned();
        }
        if text.len() == before {
            return text;
        }
    }
}

/// `text` without a pair that encloses all of it, or an end of one that has no
/// other end. `《甲》和《乙》` and `` `cargo fmt` 报错 `` stay as they are.
fn without_pair<'a>(text: &'a str, open: &str, close: &str) -> &'a str {
    let after = text.strip_prefix(open);
    let before = text.strip_suffix(close);
    if let Some(inner) = after.and_then(|text| text.strip_suffix(close)) {
        if !inner.contains(open) && !inner.contains(close) {
            return inner;
        }
        return text;
    }
    // Emphasis marks and underscores belong to the words when they are alone.
    if matches!(open, "*" | "_" | "__") {
        return text;
    }
    match (after, before) {
        (Some(rest), _) if !rest.contains(close) => rest,
        (_, Some(rest)) if !rest.contains(open) => rest,
        _ => text,
    }
}

fn without_line_mark(text: &str) -> &str {
    let heading = text.trim_start_matches('#');
    if heading.len() < text.len() && (heading.is_empty() || heading.starts_with(' ')) {
        return heading.trim_start();
    }
    ["- ", "* ", "+ ", "> ", "• "]
        .iter()
        .find_map(|mark| text.strip_prefix(mark))
        .unwrap_or(text)
        .trim_start()
}

fn without_tags(text: &str) -> String {
    let mut out = text.to_owned();
    for tag in ["<title>", "</title>"] {
        while let Some(at) = out.to_ascii_lowercase().find(tag) {
            out.replace_range(at..at + tag.len(), " ");
        }
    }
    out.trim().to_owned()
}

fn without_label(text: &str) -> &str {
    const LABELS: &str = "session title|conversation title|session name|title|name";
    // i18n-exempt: what a model puts before a title, looked for and not shown
    const LABELS_ZH: &str = "会话标题|对话标题|会话名称|对话名称|标题|名称";
    either(LABELS, LABELS_ZH)
        .find_map(|label| {
            let head = text.get(..label.len())?;
            let rest = head
                .eq_ignore_ascii_case(label)
                .then(|| text[label.len()..].trim_start())?;
            rest.strip_prefix([':', '：'])
        })
        .map_or(text, str::trim_start)
}

/// `line` without a sentence that only announces the title. `None` when it is
/// nothing else and the title comes on a later line.
fn without_announcement(line: &str, last: bool) -> Option<&str> {
    const FILLERS: &str = "sure|okay|ok|certainly";
    // i18n-exempt: what a model says before a title, looked for and not shown
    const FILLERS_ZH: &str = "好的|当然|没问题";
    const ANNOUNCES: &str = "here is|here's|here are";
    // i18n-exempt: what a model says before a title, looked for and not shown
    const ANNOUNCES_ZH: &str = "以下是|标题如下";
    let starts = |words, words_zh, then: fn(char) -> bool| {
        either(words, words_zh).any(|word| {
            line.get(..word.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(word))
                && line[word.len()..].chars().next().is_none_or(then)
        })
    };
    if starts(FILLERS, FILLERS_ZH, is_end_mark) || starts(ANNOUNCES, ANNOUNCES_ZH, |_| true) {
        return match line.split_once([':', '：']) {
            Some((_, title)) if !title.trim().is_empty() => Some(title.trim()),
            _ => last.then_some(line),
        };
    }
    (last || !line.ends_with([':', '：'])).then_some(line)
}

/// Cut to a title's length: whole words, whole characters, and no punctuation
/// the cut left dangling.
fn bounded(line: &str, max_words: usize, max_bytes: usize) -> Option<String> {
    let mut title = line
        .split_whitespace()
        .take(max_words)
        .collect::<Vec<_>>()
        .join(" ");
    if title.len() > max_bytes {
        let mut end = max_bytes;
        while !title.is_char_boundary(end) {
            end -= 1;
        }
        title.truncate(end);
    }
    // A comma at word eight, the period a model puts on everything.
    let mut title = title.trim_end_matches(is_end_mark).to_owned();
    // The cut can take the second half of a pair.
    for mark in ['`', '"'] {
        if title.matches(mark).count() % 2 == 1 {
            if let Some(at) = title.rfind(mark) {
                title.remove(at);
            }
        }
    }
    let title = title.trim().trim_end_matches(is_end_mark).trim_end();
    (!title.is_empty()).then(|| title.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(raw: &str) -> Option<String> {
        from_answer(raw, 8, 80)
    }

    #[test]
    fn a_models_answer_is_reduced_to_its_title() {
        for raw in [
            "修复登录超时",
            "标题：修复登录超时",
            "**标题：** 修复登录超时",
            "**标题**：修复登录超时",
            "Title: 修复登录超时",
            "session title:修复登录超时。",
            "# 修复登录超时",
            "## 标题：修复登录超时",
            "- 修复登录超时",
            "**修复登录超时**",
            "《修复登录超时》",
            "【修复登录超时】",
            "「修复登录超时」",
            "\"修复登录超时。\"",
            "`修复登录超时`",
            "<title>修复登录超时</title>",
            "<title>修复登录超时",
            "标题：\n修复登录超时",
            "好的，标题如下：\n\n修复登录超时",
            "好的，标题如下。\n修复登录超时",
            "好的，标题如下：修复登录超时",
            "以下是标题：\n**修复登录超时**",
            "Here is the title: 修复登录超时",
            "Sure!\n修复登录超时",
            "```\n修复登录超时\n```",
            "```json\n{\"title\": \"修复登录超时\"}\n```",
            "{\n  \"title\": \"修复登录超时\"\n}",
            "<think>先想一下</think>\n修复登录超时",
            "\u{1b}[31m修复登录超时\u{1b}[0m",
            "\u{1b}]0;别的\u{7}修复登录超时",
            "\u{202e}修复登录超时\u{202c}",
            "修复登录超时\u{7}",
        ] {
            assert_eq!(answer(raw).as_deref(), Some("修复登录超时"), "{raw:?}");
        }
    }

    /// What looks like dressing but belongs to the words.
    #[test]
    fn words_that_only_look_marked_up_are_kept() {
        for title in [
            "`cargo fmt` 报错",
            "修复 `cargo fmt`",
            "《红楼梦》读后感",
            "比较《甲》和《乙》",
            "[Bug] 登录超时",
            "#1938 微信截图粘贴",
            "__init__.py 导入顺序",
            "2 * 3 * 4 溢出",
            "好的产品文档写法",
            "标题栏颜色",
            "Understanding <tool_call> tags",
            "C++ 模板",
            "什么是所有权？",
        ] {
            assert_eq!(answer(title).as_deref(), Some(title));
            assert_eq!(from_prompt(title, 8, 80).as_deref(), Some(title));
        }
    }

    #[test]
    fn an_answer_with_no_title_in_it_names_nothing() {
        for raw in [
            "",
            "  \n ",
            "标题：",
            "```\n```",
            "\u{1b}[0m",
            "{\"a\": 1}",
            "{",
        ] {
            assert_eq!(answer(raw), None, "{raw:?}");
        }
    }

    /// The person's words are not searched for a label or a preamble.
    #[test]
    fn a_prompt_keeps_its_own_wording() {
        for (prompt, title) in [
            ("标题：改成蓝色", "标题：改成蓝色"),
            ("好的，标题如下：修复登录", "好的，标题如下：修复登录"),
            ("帮我改这段：\nlet x = 1;", "帮我改这段"),
            ("# 需求\n做一个登录页", "需求"),
            ("```rust\nfn main() {}\n```", "fn main() {}"),
            ("\"make it fast\"", "make it fast"),
            (
                "错误是 \u{1b}[31mE0382\u{1b}[0m 怎么改",
                "错误是 E0382 怎么改",
            ),
        ] {
            assert_eq!(from_prompt(prompt, 8, 80).as_deref(), Some(title));
        }
    }

    #[test]
    fn an_escape_without_an_end_does_not_swallow_the_text() {
        assert_eq!(answer("\u{1b}]0;修复登录").as_deref(), Some("0;修复登录"));
        assert_eq!(answer("修复\u{1b}[31").as_deref(), Some("修复31"));
        assert_eq!(answer("修复登录\u{1b}").as_deref(), Some("修复登录"));
    }

    #[test]
    fn byte_limits_keep_the_longest_whole_utf8_prefix() {
        let cut = |text: &str, words, bytes| from_prompt(text, words, bytes);
        assert_eq!(cut(&"a".repeat(81), 8, 80), Some("a".repeat(80)));
        assert_eq!(cut(&"中".repeat(30), 8, 80), Some("中".repeat(26)));
        assert_eq!(cut("ab中🙂cdef", 8, 8).as_deref(), Some("ab中"));
        assert_eq!(cut("ab中🙂cdef", 8, 9).as_deref(), Some("ab中🙂"));
        assert_eq!(cut("中", 8, 2), None);
        assert_eq!(cut("anything", 8, 0), None);
        assert_eq!(cut("one two three", 2, 80).as_deref(), Some("one two"));
        // Half of a pair the cut left behind.
        assert_eq!(cut("fix `a b` now", 2, 80).as_deref(), Some("fix a"));
    }

    #[test]
    fn a_reply_is_told_from_a_request() {
        for reply in [
            "2",
            "是",
            "A",
            "继续",
            "继续。",
            "可以",
            "OK",
            "好的，提交吧",
            "可以，修好并补测试",
            "可以，提交并推送",
            "测试通过后提交并推送到release/v5.3.3",
            "ok, commit it",
            "Yes, please go ahead.",
            "commit and push",
        ] {
            assert!(only_replies(reply), "{reply}");
        }
        for request in [
            "修复登录超时",
            "现在改成优化算子性能",
            "好的，现在改成优化算子性能",
            "可以的话把登录页改成蓝色",
            "对比两个方案",
            "行内代码的样式不对",
            "yesterday's build fails",
            "ok, now make the login page blue and add a logout button",
            "fix the build",
        ] {
            assert!(!only_replies(request), "{request}");
        }
    }
}
