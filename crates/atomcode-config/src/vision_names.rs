//! Whether a model accepts pictures, judged by its name.
//!
//! Used only when nothing better is known: an explicit `supports_vision`, or
//! the inputs the vendor lists for the model, always wins. Both mistakes cost
//! something. A model wrongly called text-only gets a description of the
//! picture, or none of it; a model wrongly called able to see makes the vendor
//! refuse the whole request, on every later turn of that conversation too. So a
//! name this file does not know counts as text-only.
//!
//! Vendors gave up naming such models apart (`gpt-4` / `gpt-4o`) and now add
//! picture input to a whole line from some version on. The rules are therefore
//! "this family, since this version", which also holds for the next release.
//! Checked on 2027-01-02 against the public catalog at <https://models.dev>.

/// Words that say it outright, whatever the family. `vl` is "vision-language":
/// `qwen3-vl`, `qwen2.5vl`, `internvl3`, `cogvlm`.
const SAYS_SO: &[&str] = &[
    "vision",
    "vl",
    "ocr",
    "llava",
    "qvq",
    "pixtral",
    "moondream",
    "minicpm-v",
];

/// Names without a version, which a vendor points at its current model.
const ALIASES: &[&str] = &["kimi-latest", "kimi-for-coding", "deepseek-flash"];

/// One line of models that accepts pictures from version `since` on.
struct Line {
    family: &'static str,
    since: (u8, u8),
    /// Only the models whose name has a word starting with this.
    only: &'static str,
    /// Words that mark a text-only model within the line.
    except: &'static [&'static str],
}

const fn line(
    family: &'static str,
    since: (u8, u8),
    only: &'static str,
    except: &'static [&'static str],
) -> Line {
    Line {
        family,
        since,
        only,
        except,
    }
}

const LINES: &[Line] = &[
    line("gpt", (4, 0), "turbo", &["preview"]),
    line("gpt", (4, 1), "", &["spark"]),
    line("gemma", (3, 0), "", &["1b", "270m"]),
    line("glm", (5, 3), "flash", &[]),
    line("glm", (5, 4), "", &[]),
    line("kimi-k", (2, 5), "", &[]),
    // `a95b` is the open-weight 3.8, which reads text only.
    line("qwen", (3, 5), "", &["max", "a95b"]),
    line("qwen", (3, 8), "", &["a95b"]),
    line("deepseek", (4, 1), "", &[]),
    line("minimax-m", (3, 0), "", &[]),
    line("mimo", (2, 5), "", &["pro"]),
    line("mimo", (2, 6), "", &[]),
    line("seed", (1, 6), "", &[]),
    line("longcat", (2, 5), "", &[]),
    line("hy", (4, 0), "", &["preview"]),
    line("grok", (4, 0), "", &[]),
    line("llama", (4, 0), "", &[]),
    line("mistral-small", (3, 1), "", &[]),
    line("mistral-medium", (3, 0), "", &[]),
    line("mistral-large", (3, 0), "", &[]),
    line("ministral", (3, 0), "", &[]),
    line("step", (3, 7), "", &[]),
    line("agnes", (2, 0), "", &[]),
];

/// Does this model name look like one that accepts pictures? The only copy of
/// this rule: what may be pasted, what `read_file` returns, and what each
/// provider puts in the request all ask here.
pub fn model_name_suggests_vision(name: &str) -> bool {
    let lowered = name.to_lowercase();
    // A gateway that fronts many vendors puts the vendor in front
    // (`anthropic/claude-opus-4.1`; Vertex sends a whole resource path). That
    // is a fact about the route: only the model's own segment decides.
    let name = lowered.rsplit('/').next().unwrap_or(&lowered);
    SAYS_SO.iter().any(|word| name.contains(word))
        || words(name).any(|word| word == "omni" || is_numbered_v(word))
        || ALIASES.iter().any(|alias| name.starts_with(alias))
        || is_openai_o_series(name)
        || family_accepts(name)
}

fn words(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
}

/// `glm-4v`, `glm-4.6v`, `step-1v`: the version number with a `v` behind it.
fn is_numbered_v(word: &str) -> bool {
    word.strip_suffix('v')
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

/// `o1`, `o3`, `o3-pro`, `o4-mini`. Of the small ones only the last reads
/// pictures. Looked for at the front only: other makers name models `…-o1` too.
fn is_openai_o_series(name: &str) -> bool {
    let name = name.strip_prefix("openai-").unwrap_or(name);
    let mut words = words(name);
    match words.next() {
        Some("o1" | "o3") => !words.any(|word| matches!(word, "mini" | "preview")),
        Some("o4") => true,
        _ => false,
    }
}

/// Judge by the first family the name mentions. A later one is what the model
/// was trained from (`qwen3-14b-claude-sonnet-4.5-distill`), not what runs.
fn family_accepts(name: &str) -> bool {
    let starts = name
        .char_indices()
        .filter(|&(at, c)| {
            c.is_ascii_alphabetic()
                && !name[..at].ends_with(|before: char| before.is_ascii_alphanumeric())
        })
        .map(|(at, _)| &name[at..]);
    for rest in starts {
        // Every Claude since 3 and every Gemini reads pictures. Claude also puts
        // the version behind a tier name, and new tiers keep coming.
        if let Some(rest) = after_family(rest, "claude") {
            return !rest.starts_with("-instant")
                && version(rest).is_none_or(|(version, _)| version >= (3, 0));
        }
        if after_family(rest, "gemini").is_some() {
            return true;
        }
        if let Some(rest) = after_family(rest, "gpt").or_else(|| after_family(rest, "chatgpt")) {
            if version(rest).is_some_and(|(version, rest)| version == (4, 0) && is_4o(rest)) {
                return true;
            }
        }
        let mut lines = LINES
            .iter()
            .filter_map(|line| Some((line, after_family(rest, line.family)?)))
            .peekable();
        if lines.peek().is_some() {
            return lines.any(|(line, rest)| line.accepts(rest));
        }
    }
    false
}

/// The `o` of `gpt-4o`.
fn is_4o(rest: &str) -> bool {
    words(rest).next() == Some("o") && rest.starts_with('o')
}

impl Line {
    /// `rest` is the name behind the family.
    fn accepts(&self, rest: &str) -> bool {
        let Some((version, rest)) = version(rest) else {
            return false;
        };
        // A letter right behind the version makes it another line: `gemma3n`,
        // `qwen3guard`.
        version >= self.since
            && !rest.starts_with(|c: char| c.is_ascii_alphabetic())
            && !words(rest).any(|word| self.except.contains(&word))
            && (self.only.is_empty() || words(rest).any(|word| word.starts_with(self.only)))
    }
}

/// What follows `family` at the front of `name`, unless the word goes on
/// (`hydra` is not `hy`).
fn after_family<'a>(name: &'a str, family: &str) -> Option<&'a str> {
    name.strip_prefix(family)
        .filter(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// Read a version at the front of `text`, and what is left behind it. Gateways
/// write 5.3 as `5.3`, `5-3` or `5p3`. Not versions: a size (`-8b`), a date
/// (`-0905`), and two digits run together (Azure's `gpt-35`, meaning 3.5).
fn version(text: &str) -> Option<((u8, u8), &str)> {
    let text = text
        .strip_prefix(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(text);
    let text = text.strip_prefix('v').unwrap_or(text);
    let (major, rest) = number(text, 1)?;
    let minor = if let Some(rest) = rest.strip_prefix('.') {
        number(rest, 2)
    } else {
        rest.strip_prefix(['-', '_', 'p'])
            .and_then(|rest| number(rest, 1))
            .filter(|(_, rest)| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
    };
    Some(match minor {
        Some((minor, rest)) => ((major, minor), rest),
        None => ((major, 0), rest),
    })
}

/// A number of at most `longest` digits at the front of `text`.
fn number(text: &str, longest: usize) -> Option<(u8, &str)> {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > longest {
        return None;
    }
    Some((text[..digits].parse().ok()?, &text[digits..]))
}

#[cfg(test)]
mod tests {
    use super::model_name_suggests_vision;

    fn check(accepts: bool, names: &[&str]) {
        let wrong: Vec<_> = names
            .iter()
            .filter(|name| model_name_suggests_vision(name) != accepts)
            .collect();
        assert!(wrong.is_empty(), "accepts pictures = {accepts}: {wrong:?}");
    }

    #[test]
    fn a_name_that_says_it_reads_pictures_is_believed() {
        check(
            true,
            &[
                "gpt-4-vision-preview",
                "llama3.2-vision:11b",
                "qwen2-vl-7b",
                "qwen2.5vl:7b",
                "qwen3-vl-plus",
                "vl-max",
                "internvl3-78b",
                "cogvlm2",
                "got-ocr2",
                "llava-1.6",
                "qvq-72b",
                "pixtral-12b",
                "moondream:1.8b",
                "minicpm-v:8b",
                "qwen3.5-omni-flash",
                "glm-4v",
                "glm-4v-plus",
                "glm-4.5v",
                "glm-4.6v-flash",
                "glm-5v-turbo",
                "grok-4v",
                "step-4.1v",
            ],
        );
    }

    #[test]
    fn current_models_that_read_pictures_are_known() {
        check(
            true,
            &[
                // OpenAI
                "gpt-4o-mini",
                "chatgpt-4o-latest",
                "gpt-4-turbo",
                "gpt-4.1",
                "gpt-4.1-nano",
                "gpt-5",
                "gpt-5-mini",
                "gpt-5.1",
                "gpt-5.3-codex",
                "gpt-6-astra",
                "o1",
                "o3",
                "o3-2025-04-16",
                "o3-pro",
                "o4-mini",
                // Anthropic
                "claude-3-5-sonnet",
                "claude-sonnet-4-6",
                "claude-opus-4-8",
                "claude-haiku-4-5",
                "claude-fable-5-2",
                "claude-mythos-5-2",
                // Google
                "gemini-2.0-flash",
                "gemma-3-27b-it",
                "gemma3:12b",
                "gemma3",
                "gemma4:31b",
                // Zhipu
                "glm-5.3-flash",
                "glm-5.3-flashx",
                "glm-5.4",
                // Moonshot
                "kimi-k2.5",
                "kimi-k2.7-code",
                "kimi-k3",
                "kimi-latest",
                "kimi-for-coding",
                // Alibaba
                "qwen3.5-plus",
                "qwen3.6-35b-a3b",
                "qwen3.8-max",
                "qwen4-max",
                // The other built-in vendors
                "deepseek-flash",
                "deepseek-v4.1-flash",
                "MiniMax-M3",
                "minimax-m3.1-flash",
                "mimo-v2.5",
                "mimo-v2.6-pro",
                "doubao-seed-1-6-251015",
                "doubao-seed-2.0-code",
                "LongCat-2.5",
                "hy4-flash",
                // Seen behind gateways, or run locally
                "grok-4",
                "grok-4.20-reasoning",
                "llama4:scout",
                "mistral-small3.1:24b",
                "mistral-medium-3.5",
                "ministral-3:8b",
                "step-3.7-flash",
                "agnes-2.0-flash",
            ],
        );
    }

    /// A picture sent to one of these fails the whole request, on every later
    /// turn too, so a neighbour that reads pictures must not carry it along.
    #[test]
    fn text_only_neighbours_stay_text_only() {
        check(
            false,
            &[
                "gpt-3.5-turbo",
                // Azure writes 3.5 as `35`.
                "gpt-35-turbo",
                "gpt-4",
                "gpt-4-0613",
                "gpt-4-32k",
                "gpt-4-1106-preview",
                "gpt-4-turbo-preview",
                "gpt-5.3-codex-spark",
                "gpt-oss:120b",
                "o1-mini",
                "o1-preview",
                "o3-mini",
                "claude-2.1",
                "claude-v2",
                "claude-instant-1.2",
                "gemma-2-27b-it",
                "gemma3:1b",
                "gemma-3-1b-it",
                "gemma3:270m",
                "gemma3n:e4b",
                "glm-4.6",
                "glm-4.7-flash",
                "glm-5.2",
                "glm-5.3",
                "kimi-k2",
                "kimi-k2-0905-preview",
                "kimi-k2-thinking",
                "qwen-plus",
                "qwen3:32b",
                "qwen3-8b",
                "qwen3-235b-a22b-instruct-2507",
                "qwen3-coder-next",
                "qwen3.6-max-preview",
                "qwen3.7-max",
                "deepseek-chat",
                "deepseek-v3.2",
                "deepseek-v4",
                "deepseek-v4-flash",
                "deepseek-v4-flash-0731",
                "deepseek-v4-pro-0813",
                "MiniMax-M2.7",
                "mimo-v2-flash",
                "mimo-v2.5-pro",
                "doubao-1.5-pro-32k",
                "seed-oss-36b-instruct",
                "LongCat-2.0",
                "hy3",
                "hy4-preview",
                "grok-3-mini",
                "grok-code-fast-1",
                "llama3.3:70b",
                "llama-3.1-8b-instruct",
                "mistral-nemo",
                "mistral-small-24b-instruct-2501",
                "minicpm5-2b",
                "step-3.5-flash",
                "marco-o1",
                "",
            ],
        );
    }

    /// The same model is spelled differently by each gateway: a vendor path in
    /// front, a vendor word, a dash or a `p` for the dot, a tag behind.
    #[test]
    fn a_model_is_recognized_however_a_gateway_spells_it() {
        check(
            true,
            &[
                "anthropic/claude-opus-4.1",
                "anthropic/claude-sonnet-4-6",
                "openai/gpt-4o",
                "mistralai/pixtral-12b",
                "us.anthropic.claude-fable-5-2",
                "openai/gpt-5.1",
                "databricks-gpt-5-1",
                "google/gemini-2.0-flash-exp:free",
                "projects/p/locations/us-central1/publishers/google/models/gemini-2.5-pro",
                "moonshotai/Kimi-K2.5",
                "accounts/fireworks/models/kimi-k2p5",
                "ZHIPU/GLM-5.3-Flash",
                "glm-5-3-flash-260828",
                "deepseek-v4-1-flash-1214",
                "Qwen/Qwen3.5-35B-A3B",
            ],
        );
        check(
            false,
            &[
                "anthropic/claude-2.1",
                "openai/o3-mini",
                "deepseek/deepseek-v4",
                "accounts/fireworks/models/glm-5p2",
                "glm-5-2-260617",
                // The vendor cannot make a model read pictures.
                "vision-plus/gpt-3.5",
                "gemini-relay/deepseek-v3.2",
            ],
        );
    }

    /// A name can mention a second model: the one it was trained from. The
    /// first one is what runs.
    #[test]
    fn a_model_trained_on_another_is_judged_by_its_own_family() {
        check(
            false,
            &[
                "qwen3-14b-claude-sonnet-4.5-distill",
                "llama-3-8b-gpt-4o-ru1.0",
                "deepseek-r1-distill-llama-70b",
            ],
        );
        check(true, &["qwen3.5-9b-deepseek-v4-flash"]);
    }
}
