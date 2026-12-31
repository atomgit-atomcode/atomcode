/// Return the user-authored prompt used for titles, skipping empty input.
/// VS Code and JetBrains append the question after the final inline file block.
/// Match that boundary so the same words inside a file or question are kept.
///
/// The marks a front end puts before the text for each attached picture are not
/// the person's words either.
pub fn user_prompt(text: &str) -> Option<&str> {
    let text = strip_leading_image_markers(text).trim_end();
    let prompt = strip_leading_image_markers(inline_question(text).unwrap_or(text)).trim();
    (!prompt.is_empty()).then_some(prompt)
}

/// [`user_prompt`] without the picture marks inside it, for a name. `None` when
/// the prompt is pictures only: `[Image #1]` says nothing about a conversation.
pub fn prompt_for_name(text: &str) -> Option<String> {
    let mut words = String::new();
    let mut rest = user_prompt(text)?;
    while let Some(at) = rest.find(IMAGE_MARKER) {
        let (before, marked) = rest.split_at(at);
        words.push_str(before);
        match after_image_marker(marked) {
            Some(after) => rest = after,
            None => {
                words.push_str(IMAGE_MARKER);
                rest = &marked[IMAGE_MARKER.len()..];
            }
        }
    }
    words.push_str(rest);
    let words = words.trim();
    (!words.is_empty()).then(|| words.to_owned())
}

const IMAGE_MARKER: &str = "[Image #";

/// What follows the `[Image #n]` that `text` begins with.
fn after_image_marker(text: &str) -> Option<&str> {
    let (number, after) = text.strip_prefix(IMAGE_MARKER)?.split_once(']')?;
    (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())).then_some(after)
}

/// Remove only the generated image marks from the beginning of a prompt. Other
/// bracketed user text (`[workspace]`, Markdown, tags) is content.
pub(crate) fn strip_leading_image_markers(mut text: &str) -> &str {
    loop {
        let trimmed = text.trim_start();
        match after_image_marker(trimmed) {
            Some(after) => text = after,
            None => return trimmed,
        }
    }
}

fn inline_question(text: &str) -> Option<&str> {
    const HEADER: &str = "The user has attached the following file(s)";
    const END_OF_FILE: &str = "\n```\n\n";

    let (header, blocks) = text.strip_prefix(HEADER)?.split_once("\n\n")?;
    let header = header
        .strip_prefix("/selection(s)")
        .unwrap_or(header)
        .strip_prefix(" for context.")?;
    if !matches!(
        header,
        "" | " The content is provided inline below — DO NOT use read_file to re-read them."
            | " The content is provided inline below - DO NOT use read_file to re-read them."
    ) {
        return None;
    }

    let mut remaining = blocks;
    loop {
        let (_, body) = remaining.strip_prefix("File: ")?.split_once('\n')?;
        if body.starts_with("```") {
            // Skip the opening fence, including when no language is specified.
            let (_, content) = body.split_once('\n')?;
            remaining = content.match_indices(END_OF_FILE).find_map(|(at, _)| {
                let after = &content[at + END_OF_FILE.len()..];
                (after.starts_with("File: ") || question_after(after).is_some()).then_some(after)
            })?;
        } else {
            let (notice, after) = body.split_once("\n\n")?;
            if !notice.starts_with("[File too large to attach (")
                || !notice.ends_with("). Use a specific selection instead.]")
            {
                return None;
            }
            remaining = after;
        }
        if let Some(question) = question_after(remaining) {
            return Some(question);
        }
    }
}

fn question_after(text: &str) -> Option<&str> {
    let question = text.strip_prefix("User question:")?;
    if question.is_empty() {
        return Some(question);
    }
    question.strip_prefix(' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picture_marks_are_not_the_persons_words() {
        assert_eq!(
            user_prompt("[Image #1] [Image #2]  看下这个报错"),
            Some("看下这个报错")
        );
        assert_eq!(user_prompt("[Image #1]"), None);
        assert_eq!(user_prompt(" [Image #1]\n[Image #23] "), None);
        assert_eq!(
            prompt_for_name("看下这个：[Image #31] 和 [Image #32]").as_deref(),
            Some("看下这个： 和")
        );
        assert_eq!(prompt_for_name("[Image #1]"), None);
    }

    /// Only the mark a front end writes. A person may write brackets.
    #[test]
    fn other_brackets_are_kept() {
        for text in [
            "[workspace] 修一下",
            "[Image #] 不是标记",
            "[Image #a] 不是标记",
            "[Image #1 没有闭合",
            "解析 [Image #x] 这种文字",
        ] {
            assert_eq!(user_prompt(text), Some(text));
            assert_eq!(prompt_for_name(text).as_deref(), Some(text));
        }
    }

    #[test]
    fn marks_around_an_editor_attachment_are_removed_too() {
        let text = "[Image #1] The user has attached the following file(s) for context.\n\n\
File: a.rs\n```\nx\n```\n\nUser question: [Image #2] 修复登录";
        assert_eq!(user_prompt(text), Some("修复登录"));
    }
}
