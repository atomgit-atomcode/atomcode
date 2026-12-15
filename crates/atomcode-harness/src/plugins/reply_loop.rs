//! Telling a reply that has started cycling from one that is still saying
//! something.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};

/// How many recent sentences are judged together.
const SENTENCES: usize = 48;
/// How many of them may be something not said three times already.
const FRESH_SENTENCES: usize = 2;
/// How many recent words must all have been used before.
const WORDS: usize = 200;
/// A reply longer than this many sentences is no longer watched: memory stays
/// bounded whatever the provider streams.
const MAX_REMEMBERED: usize = 50_000;
/// Text with no sentence break this long is taken as a sentence anyway.
const MAX_SENTENCE_CHARS: usize = 2_000;

/// Watches a reply's visible text as it streams.
///
/// A model that has lost the thread can keep printing the same handful of
/// lines — "Done.", "No tool calls. End." — in shifting order and combination
/// until its output budget runs out. No single cycle repeats exactly, so the
/// signal is that nothing new is being said: over the last [`SENTENCES`]
/// sentences, all but [`FRESH_SENTENCES`] were each said at least three times
/// before, and the last [`WORDS`] words are all words the reply already used.
/// Prose, code and tables that move on — even ones that repeat a block —
/// keep introducing new words or new lines and are left alone.
pub(crate) struct ReplyLoopDetector {
    /// Bytes of reply fed so far.
    fed: usize,
    /// The sentence being read, and where in the reply it starts.
    sentence: String,
    sentence_chars: usize,
    sentence_at: Option<usize>,
    after_period: bool,
    said: HashMap<u64, u32>,
    words: HashSet<u64>,
    /// For each recent sentence: was it already said three times?
    recent_sentences: VecDeque<bool>,
    stale_sentences: usize,
    /// For each recent word: was it new?
    recent_words: VecDeque<bool>,
    new_words: usize,
    /// Every sentence so far, in order: where it starts, what it says, and
    /// its words.
    sentences: Vec<(usize, u64, Vec<u64>)>,
    disarmed: bool,
}

impl ReplyLoopDetector {
    pub(crate) fn new() -> Self {
        Self {
            fed: 0,
            sentence: String::new(),
            sentence_chars: 0,
            sentence_at: None,
            after_period: false,
            said: HashMap::new(),
            words: HashSet::new(),
            recent_sentences: VecDeque::with_capacity(SENTENCES + 1),
            stale_sentences: 0,
            recent_words: VecDeque::with_capacity(WORDS + 1),
            new_words: 0,
            sentences: Vec::new(),
            disarmed: false,
        }
    }

    /// Feeds the next piece of the reply. Once it is cycling, returns the byte
    /// offset in the text fed so far where the repetition began: from there on
    /// every sentence is one the reply says more than once.
    pub(crate) fn push(&mut self, delta: &str) -> Option<usize> {
        if self.disarmed {
            return None;
        }
        for c in delta.chars() {
            let at = self.fed;
            self.fed += c.len_utf8();
            let ends = matches!(c, '\n' | '。' | '！' | '？' | '；' | '!' | '?')
                || (c.is_whitespace() && self.after_period);
            self.after_period = c == '.';
            if ends {
                if let Some(cut) = self.finish_sentence() {
                    return Some(cut);
                }
                continue;
            }
            if self.sentence_at.is_none() {
                if c.is_whitespace() {
                    continue;
                }
                self.sentence_at = Some(at);
            }
            self.sentence.push(c);
            self.sentence_chars += 1;
            if self.sentence_chars >= MAX_SENTENCE_CHARS {
                if let Some(cut) = self.finish_sentence() {
                    return Some(cut);
                }
            }
        }
        None
    }

    fn finish_sentence(&mut self) -> Option<usize> {
        let at = self.sentence_at.take()?;
        let sentence = std::mem::take(&mut self.sentence);
        self.sentence_chars = 0;
        // Rules, fences and blank lines say nothing either way.
        if !sentence.chars().any(char::is_alphabetic) {
            return None;
        }
        let normal = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.sentences.len() >= MAX_REMEMBERED {
            self.disarmed = true;
            return None;
        }
        let key = hash(&normal);
        let times = self.said.entry(key).or_insert(0);
        let before = *times;
        *times += 1;
        let stale = before >= 3;
        self.recent_sentences.push_back(stale);
        self.stale_sentences += usize::from(stale);
        if self.recent_sentences.len() > SENTENCES {
            self.stale_sentences -= usize::from(self.recent_sentences.pop_front().unwrap_or(false));
        }
        let sentence_words = words(&normal);
        for &word in &sentence_words {
            let new = self.words.insert(word);
            self.recent_words.push_back(new);
            self.new_words += usize::from(new);
            if self.recent_words.len() > WORDS {
                self.new_words -= usize::from(self.recent_words.pop_front().unwrap_or(false));
            }
        }

        self.sentences.push((at, key, sentence_words));

        let cycling = self.recent_sentences.len() == SENTENCES
            && SENTENCES - self.stale_sentences <= FRESH_SENTENCES
            && self.recent_words.len() == WORDS
            && self.new_words == 0;
        if !cycling {
            return None;
        }
        self.disarmed = true;
        // Back to the last sentence that is not part of the cycle. The cycle's
        // lines each appear once before they start coming round again, and
        // lines run together make sentences said only once — but those are
        // made of nothing but words from sentences the reply keeps repeating,
        // which its real content is not.
        let said_once = |key: &u64| self.said.get(key).is_some_and(|times| *times < 2);
        let cycle: HashSet<u64> = self
            .sentences
            .iter()
            .filter(|(_, key, _)| !said_once(key))
            .flat_map(|(_, _, words)| words.iter().copied())
            .collect();
        let start = self
            .sentences
            .iter()
            .rposition(|(_, key, words)| {
                said_once(key) && !words.iter().all(|word| cycle.contains(word))
            })
            .map_or(0, |outside| outside + 1)
            // A reply that was the cycle from its first line keeps that line:
            // an empty reply is not one every provider takes back.
            .max(1);
        self.sentences.get(start).map(|(at, _, _)| *at)
    }
}

fn hash(value: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

/// The words of a sentence, hashed: runs of letters and digits, lowercased,
/// and pairs of adjacent characters in Chinese text, which has no spaces to
/// mark its words.
fn words(sentence: &str) -> Vec<u64> {
    let mut out = Vec::new();
    let mut run: Vec<char> = Vec::new();
    let flush = |run: &mut Vec<char>, out: &mut Vec<u64>| {
        match run.as_slice() {
            [] => {}
            [first, ..] if is_cjk(*first) => {
                if run.len() == 1 {
                    out.push(hash(&run[0].to_string()));
                }
                for pair in run.windows(2) {
                    out.push(hash(&pair.iter().collect::<String>()));
                }
            }
            _ => out.push(hash(
                &run.iter()
                    .flat_map(|c| c.to_lowercase())
                    .collect::<String>(),
            )),
        }
        run.clear();
    };
    for c in sentence.chars() {
        if !(c.is_alphanumeric() || c == '_') {
            flush(&mut run, &mut out);
            continue;
        }
        if run.last().is_some_and(|last| is_cjk(*last) != is_cjk(c)) {
            flush(&mut run, &mut out);
        }
        run.push(c);
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::ReplyLoopDetector;

    /// The lines a model printed for minutes while it meant to end its reply.
    const CYCLE: [&str; 14] = [
        "（等审计完成通知续上后再提交。）",
        "No tool calls. End.",
        "Final.",
        "Producing.",
        "I'll write the minimal line now.",
        "（等审计通知；无独立可推进动作，不再轮询。）",
        "No tool calls. End turn.",
        "Done.",
        "OK let me just output. Minimal. No tool calls. End.",
        "（等审计完成通知续上后再提交；无独立动作。）",
        "（等审计完成通知续上后再提交；此刻无独立可推进动作，不再轮询。）",
        "That is my final answer. Producing now.",
        "I will write one short line and make NO tool calls. Done.",
        "No tool calls",
    ];
    const LEAD: &str = "审计已在后台运行，完成后我会提交 PCB 修改。";

    /// A fixed pseudo-random order: a real loop does not walk its lines in turn.
    fn looping_reply(lines: usize, per_line: usize) -> String {
        let mut state: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            CYCLE[(state % CYCLE.len() as u64) as usize]
        };
        let mut text = format!("{LEAD}\n\n");
        for _ in 0..lines {
            let line: Vec<&str> = (0..per_line).map(|_| next()).collect();
            text.push_str(&line.join(" "));
            text.push_str("\n\n");
        }
        text
    }

    /// Feeds `text` in `chunk`-char pieces; where it fired, in bytes of `text`.
    fn feed(text: &str, chunk: usize) -> Option<(usize, usize)> {
        let chars: Vec<char> = text.chars().collect();
        let mut detector = ReplyLoopDetector::new();
        let mut fed = 0;
        for piece in chars.chunks(chunk) {
            let piece: String = piece.iter().collect();
            fed += piece.len();
            if let Some(at) = detector.push(&piece) {
                return Some((at, fed));
            }
        }
        None
    }

    #[test]
    fn a_reply_cycling_through_the_same_lines_is_caught_early() {
        let text = looping_reply(4000, 1);
        for chunk in [1, 7, 64, 4096] {
            let (at, fed) = feed(&text, chunk).expect("a cycling reply is caught");
            assert!(fed < 8_000, "caught after {fed} bytes, chunk {chunk}");
            assert_eq!(
                text[..at].trim_end(),
                LEAD,
                "the reply's own content is kept, and none of the cycle"
            );
        }
    }

    #[test]
    fn a_cycle_that_strings_its_lines_together_is_caught() {
        let text = looping_reply(4000, 2);
        let (at, fed) = feed(&text, 16).expect("a cycling reply is caught");
        assert!(fed < 8_000, "caught after {fed} bytes");
        assert_eq!(text[..at].trim_end(), LEAD);
    }

    #[test]
    fn a_long_reply_that_keeps_saying_new_things_is_left_alone() {
        let text: String = (0..2000)
            .map(|i| {
                format!(
                    "Checked file src/module_{i}.rs: it defines handler_{i} and returns {}.\n",
                    i * 7
                )
            })
            .collect();
        assert_eq!(feed(&text, 13), None);
        let text: String = (0..2000)
            .map(|i| {
                format!(
                    "第 {i} 项检查：文件 模块{i} 的结果与第 {} 项不同。\n",
                    i + 1
                )
            })
            .collect();
        assert_eq!(feed(&text, 13), None);
    }

    #[test]
    fn showing_the_same_block_again_is_not_a_cycle() {
        let block: String = (0..60)
            .map(|i| format!("    let value_{i} = compute(input_{i});\n"))
            .collect();
        let text = format!("Before:\n```\n{block}```\nAfter the fix:\n```\n{block}```\nAnd once more, unchanged:\n```\n{block}```\n");
        assert_eq!(feed(&text, 9), None);
    }

    #[test]
    fn a_reply_that_is_nothing_but_the_cycle_keeps_its_first_line() {
        let text = looping_reply(4000, 1);
        let text = text.trim_start_matches(LEAD).trim_start();
        let (at, _) = feed(text, 7).expect("a cycling reply is caught");
        let kept = text[..at].trim_end();
        assert!(
            CYCLE.iter().any(|line| kept == *line),
            "one line is kept, so the reply is never empty: {kept:?}"
        );
    }

    #[test]
    fn a_reply_without_sentence_breaks_stays_bounded() {
        let mut detector = ReplyLoopDetector::new();
        for i in 0..10_000 {
            assert_eq!(detector.push(&format!("item_{i} checked,")), None);
        }
        assert!(detector.sentence.chars().count() <= super::MAX_SENTENCE_CHARS);
    }

    #[test]
    fn a_cycle_without_sentence_breaks_is_still_caught() {
        let mut detector = ReplyLoopDetector::new();
        assert!((0..10_000).any(|_| detector.push("Done,no tool calls,end,").is_some()));
    }

    #[test]
    fn a_short_reply_never_fires() {
        let text = "Done.\nDone.\nDone.\nDone.\nDone.\nDone.\n";
        assert_eq!(feed(text, 1), None);
    }
}
