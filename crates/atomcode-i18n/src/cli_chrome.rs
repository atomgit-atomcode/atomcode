//! The words the command-line parser (clap) puts around ours, in Chinese.
//!
//! `cli_help` holds what our own definitions say. The headings, the notes in
//! brackets and the sentences about a wrong argument are clap's and cannot be
//! set from outside, so they are replaced in the text it has rendered. A
//! wording that is not listed here stays as clap wrote it.

/// What stands for a command name in a usage line; clap lets us set this one.
pub const COMMAND: &str = "命令";

/// clap's sentence and ours. `{}` stands for a piece that is kept as it is, in
/// the same order on both sides.
const SENTENCES: &[(&str, &str)] = &[
    ("unexpected argument '{}' found", "无法识别的参数「{}」"),
    ("unrecognized subcommand '{}'", "没有「{}」这个命令"),
    (
        "invalid value '{}' for '{}': {}",
        "「{}」不能用作「{}」的值：{}",
    ),
    ("invalid value '{}' for '{}'", "「{}」不能用作「{}」的值"),
    (
        "a value is required for '{}' but none was supplied",
        "「{}」需要一个值",
    ),
    (
        "the following required arguments were not provided:",
        "缺少以下必需的参数：",
    ),
    (
        "the argument '{}' cannot be used multiple times",
        "参数「{}」不能重复使用",
    ),
    (
        "the argument '{}' cannot be used with '{}'",
        "参数「{}」不能与「{}」同时使用",
    ),
    (
        "the argument '{}' cannot be used with:",
        "参数「{}」不能与以下参数同时使用：",
    ),
    (
        "the argument '{}' cannot be used with one or more of the other specified arguments",
        "参数「{}」不能与已给出的其他参数同时使用",
    ),
    (
        "the subcommand '{}' cannot be used with '{}'",
        "命令「{}」不能与「{}」同时使用",
    ),
    (
        "equal sign is needed when assigning values to '{}'",
        "给「{}」赋值要用等号",
    ),
    (
        "'{}' requires a subcommand but one was not provided",
        "「{}」后面还需要一个命令",
    ),
    (
        "unexpected value '{}' for '{}' found; no more were expected",
        "多出的值「{}」：「{}」不需要更多的值",
    ),
    (
        "{} values required by '{}'; only {} was provided",
        "至少要有 {} 个值给「{}」，实际只有 {} 个",
    ),
    (
        "{} values required by '{}'; only {} were provided",
        "至少要有 {} 个值给「{}」，实际只有 {} 个",
    ),
    (
        "{} values required for '{}' but {} was provided",
        "应有 {} 个值给「{}」，实际有 {} 个",
    ),
    (
        "{} values required for '{}' but {} were provided",
        "应有 {} 个值给「{}」，实际有 {} 个",
    ),
    (
        "invalid UTF-8 was detected in one or more arguments",
        "有参数不是有效的 UTF-8 文本",
    ),
    ("a similar argument exists: '{}'", "有一个相近的参数「{}」"),
    (
        "a similar subcommand exists: '{}'",
        "有一个相近的命令「{}」",
    ),
    ("a similar value exists: '{}'", "有一个相近的值「{}」"),
    ("some similar arguments exist: {}", "有几个相近的参数：{}"),
    ("some similar subcommands exist: {}", "有几个相近的命令：{}"),
    ("some similar values exist: {}", "有几个相近的值：{}"),
    (
        "to pass '{}' as a value, use '{}'",
        "要把「{}」当作值，请写成「{}」",
    ),
    (
        "subcommand '{}' exists; to use it, remove the '{}' before it",
        "有「{}」这个命令；要使用它，请去掉它前面的「{}」",
    ),
    ("For more information, try '{}'.", "更多说明请运行「{}」。"),
];

/// What ends a line of help about the flags and the command clap adds itself.
const OWN_FLAGS: &[(&str, &str)] = &[
    (
        "Print help (see more with '--help')",
        "显示帮助（用 --help 查看完整说明）",
    ),
    (
        "Print help (see a summary with '-h')",
        "显示帮助（用 -h 查看简要说明）",
    ),
    ("Print help", "显示帮助"),
    ("Print version", "显示版本"),
    (
        "Print this message or the help of the given subcommand(s)",
        "显示这份说明，或指定命令的帮助",
    ),
];

/// Notes in brackets, and the headings that have a line of their own.
const NOTES: &[(&str, &str)] = &[
    ("[default: ", "[默认："),
    ("[possible values: ", "[可选值："),
    ("[subcommands: ", "[命令："),
    ("[aliases: ", "[别名："),
];
const HEADINGS: &[(&str, &str)] = &[
    ("Commands:", "命令："),
    ("Arguments:", "参数："),
    ("Options:", "选项："),
    ("Possible values:", "可选值："),
];

/// `rendered` (a help page or a complaint about the arguments, with or without
/// colour codes) with clap's own words in Chinese.
pub fn zh(rendered: &str) -> String {
    rendered
        .split('\n')
        .map(line)
        .collect::<Vec<_>>()
        .join("\n")
}

fn line(text: &str) -> String {
    let bare = uncoloured(text);
    let bare = bare.trim();
    for (en, zh) in HEADINGS {
        if bare == *en {
            return text.replacen(en, zh, 1);
        }
    }
    // The label, its colour codes, and the space that a full-width colon needs no more.
    for (en, zh) in [
        ("Usage:", "用法："),
        ("error:", "错误："),
        ("tip:", "提示："),
    ] {
        if !bare.starts_with(en) {
            continue;
        }
        let (before, after) = text.split_once(en).unwrap_or((text, ""));
        let (codes, rest) = after.split_once(' ').unwrap_or((after, ""));
        let rest = match en {
            "Usage:" => rest.replace("[OPTIONS]", "[选项]"),
            _ => sentence(rest).unwrap_or_else(|| rest.to_owned()),
        };
        return format!("{before}{zh}{codes}{rest}");
    }
    if let Some(said) = sentence(text) {
        return said;
    }
    let mut text = text.to_owned();
    for (en, zh) in OWN_FLAGS {
        let own = text
            .strip_suffix(en)
            .filter(|before| before.is_empty() || before.ends_with("  "));
        if let Some(before) = own {
            text = format!("{before}{zh}");
            break;
        }
    }
    for (en, zh) in NOTES {
        text = text.replace(en, zh);
    }
    text
}

fn sentence(text: &str) -> Option<String> {
    SENTENCES.iter().find_map(|(en, zh)| {
        let kept = kept(en, text)?;
        let mut said = String::new();
        let mut kept = kept.into_iter();
        for (at, words) in zh.split("{}").enumerate() {
            if at > 0 {
                said.push_str(kept.next()?);
            }
            said.push_str(words);
        }
        Some(said)
    })
}

/// The pieces of `text` that stand where `pattern` has `{}`.
fn kept<'t>(pattern: &str, text: &'t str) -> Option<Vec<&'t str>> {
    let mut words = pattern.split("{}");
    let mut rest = text.strip_prefix(words.next()?)?;
    let mut found = Vec::new();
    let mut words = words.peekable();
    while let Some(next) = words.next() {
        let at = match words.peek() {
            None => rest.strip_suffix(next)?.len(),
            Some(_) => rest.find(next)?,
        };
        found.push(&rest[..at]);
        rest = &rest[at + next.len()..];
    }
    rest.is_empty().then_some(found)
}

/// `text` without the colour codes (`ESC [ … m`).
fn uncoloured(text: &str) -> String {
    let mut bare = String::new();
    let mut rest = text;
    while let Some((before, code)) = rest.split_once("\u{1b}[") {
        bare.push_str(before);
        rest = code.split_once('m').map_or("", |(_, after)| after);
    }
    bare.push_str(rest);
    bare
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_keep_the_same_pieces() {
        for (en, zh) in SENTENCES {
            assert_eq!(en.matches("{}").count(), zh.matches("{}").count(), "{en}");
        }
    }

    #[test]
    fn a_page_of_help_is_chinese_and_its_own_text_is_left_alone() {
        let page = "\
管理服务器

\u{1b}[1m\u{1b}[4mUsage:\u{1b}[0m \u{1b}[1matomcode mcp\u{1b}[0m [OPTIONS] <NAME>

Commands:
  help  Print this message or the help of the given subcommand(s)

Options:
  -t, --transport <T>  [default: stdio] [possible values: stdio, http]
      --keep           说明里写着 Print help 也不动
  -h, --help           Print help (see more with '--help')
";
        assert_eq!(
            zh(page),
            "\
管理服务器

\u{1b}[1m\u{1b}[4m用法：\u{1b}[0m\u{1b}[1matomcode mcp\u{1b}[0m [选项] <NAME>

命令：
  help  显示这份说明，或指定命令的帮助

选项：
  -t, --transport <T>  [默认：stdio] [可选值：stdio, http]
      --keep           说明里写着 Print help 也不动
  -h, --help           显示帮助（用 --help 查看完整说明）
"
        );
    }

    #[test]
    fn a_wrong_argument_is_explained_in_chinese_with_its_colours_kept() {
        let said = "\
\u{1b}[31merror:\u{1b}[0m invalid value '\u{1b}[33mnope\u{1b}[0m' for '--festive <HOLIDAY>'
  [possible values: newyear, spring]

  \u{1b}[32mtip:\u{1b}[0m a similar argument exists: '--resume'

For more information, try '--help'.
";
        assert_eq!(
            zh(said),
            "\
\u{1b}[31m错误：\u{1b}[0m「\u{1b}[33mnope\u{1b}[0m」不能用作「--festive <HOLIDAY>」的值
  [可选值：newyear, spring]

  \u{1b}[32m提示：\u{1b}[0m有一个相近的参数「--resume」

更多说明请运行「--help」。
"
        );
    }

    #[test]
    fn an_unknown_wording_stays_as_it_was() {
        assert_eq!(zh("error: something new\n"), "错误：something new\n");
        assert_eq!(zh("atomcode 5.3.2"), "atomcode 5.3.2");
    }
}
