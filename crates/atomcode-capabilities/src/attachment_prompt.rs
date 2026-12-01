/// Return the user-authored prompt used for titles, skipping empty input.
/// VS Code and JetBrains append the question after the final inline file block.
/// Match that boundary so the same words inside a file or question are kept.
pub fn user_prompt(text: &str) -> Option<&str> {
    let text = text.trim();
    let prompt = inline_question(text).unwrap_or(text).trim();
    (!prompt.is_empty()).then_some(prompt)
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
