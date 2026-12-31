//! `image-budget` — how many images, and image bytes, one model request may carry.
//!
//! An image a tool returned (`read_file` on a `.png`) stays in the session log,
//! and the log is what every request is projected from: so every later request
//! sends every earlier picture again. A model checking rendered frames one by
//! one reads eight of them, and the ninth request is over the gateway's body
//! limit — `HTTP 413 ATOMCODE_BODY_TOO_LARGE` — and so is every request after
//! it, because nothing ever leaves the history. The turn stops and the session
//! cannot go on.
//!
//! This row keeps a request under a byte budget by leaving the **oldest**
//! pictures out of it, newest kept, each one left out replaced where it was by a
//! line saying so (the read that produced it still names the file, so the model
//! can read it again). Only the request changes: the log keeps every image, a
//! resume or a later model with more room sees them all. That is how oh-my-pi
//! bounds a request's images (`clampProviderContextImages`); its budget is a
//! count per provider, this one is bytes, because the limit that bites here is
//! a gateway's request body.
//!
//! And when a request comes back too large anyway — the budget was set above
//! what the gateway takes, or the text alone is large — it is sent once more
//! with half the image bytes it actually carried before the failure is let through.
//!
//! A picture can also break a session by being one the provider will not take
//! at all — a file cut short, or a format it does not read: DeepSeek answers
//! `400 … unsupported image`, and since the picture stays in the log, so does
//! every request after it. So a picture that does not decode never leaves this
//! host, and when the provider refuses the pictures anyway the request is sent
//! once more without them. Nothing is remembered about a refusal: which picture
//! it was is not said, and another model may take it.
//!
//! A model that views no pictures gets none, and is told so. The adapters drop
//! them for such a model too, but without a word: a screenshot an MCP tool took
//! became an empty message after a result that says it holds an image, and the
//! model was left to guess what was on it.
//!
//! And a deployment can cap how *many* pictures one request carries: vLLM
//! started with `--limit-mm-per-prompt image=1` answers `400 … At most 1
//! image(s) may be provided in one prompt`. The first picture of a session
//! goes through; the second turn sends it again beside the new one, and from
//! then on every request — text alone included — carries two and is refused.
//! So a count refusal is sent once more with only the newest pictures, as
//! many as the provider said it takes (one when it did not say), and that
//! number is remembered for the model for as long as this process runs: it is
//! the deployment's own figure, not a guess about which picture was at fault,
//! and without it every later request would be refused once before it went
//! through. opencode and codex bound no count; oh-my-pi and deepseek-harness
//! bound a configured one and give up on a refusal — but the person meeting
//! this limit is the one who did not know to configure it.
//!
//! All of it is judged where the request is sent ([`copy_for_send`], called by the
//! agent loop on the final messages), not here: a row nearer the
//! provider may rebuild the request from the log — compaction does — and would
//! bring every left-out picture back. This row only sets the limits for each
//! attempt and reads back what was sent. Like the budget, only the request
//! changes — never the log.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use atomcode_kernel::message::{ImageContent, Message};
use atomcode_plexus::{Context, Next, Plugin, Waterfall};
use serde::Deserialize;
use serde_json::Value;

use crate::events::{AgentRequest, ImageLimits, ModelRequest, ModelResponse, RequestError};

/// What stands where a picture was left out.
pub const IMAGE_LEFT_OUT: &str = "[an earlier image was left out of this request to keep it \
under the size limit — read the file again if you need to see it]";

/// What stands where a picture was left out for the provider's picture count.
pub const IMAGE_OVER_COUNT: &str = "[an earlier image was left out of this request: the model \
service takes only so many images per request — read the file again if you need to see it]";

/// What stands where a picture the provider cannot take was left out.
pub const IMAGE_REFUSED: &str = "[an image was left out of this request: it is damaged or in \
a format the model service does not accept — tell the user, and do not read it again]";

/// What stands where the pictures of a request the provider refused were.
pub const IMAGE_WITHHELD: &str = "[an image was left out of this request: the model service \
refused the images in it]";

/// What stands where a picture was left out for a model that views none.
pub const IMAGE_UNVIEWABLE: &str = "[an image was left out of this request: the current model \
cannot view images. Do not guess what it shows. Work from the text you have or a tool that \
returns text, or tell the user that switching to a model that accepts images will let you \
see it]";

/// How many images are left out at a time.
///
/// The cut moves in steps, not image by image: a request that drops one more
/// old picture every round changes its prefix every round, and a provider's
/// prompt cache — 97% on the session this was reported from — is matched by
/// prefix. Leaving out four at once holds the cut still for the next several
/// pictures, and the cut is still worked out from the log every time, with no
/// state to keep.
const STEP: usize = 4;

/// Leave the oldest images out of `messages` until what is left fits in
/// `budget` bytes (of the encoded data, which is what goes on the wire),
/// leaving them out [`STEP`] at a time. The newest are kept. Returns how many
/// were left out.
pub fn keep_within(messages: &mut Vec<Message>, budget: usize) -> usize {
    // Every image, oldest first, by size.
    let sizes: Vec<usize> = messages
        .iter()
        .flat_map(|m| m.images.iter().map(|image| image.data.len()))
        .collect();
    drop_oldest(messages, byte_cut(&sizes, budget), IMAGE_LEFT_OUT)
}

fn byte_cut(sizes: &[usize], budget: usize) -> usize {
    let total: usize = sizes.iter().sum();
    if total <= budget {
        return 0;
    }
    // The fewest oldest that have to go for the rest to fit…
    let mut over = total - budget;
    let mut fewest: usize = 0;
    for size in sizes {
        if over == 0 {
            break;
        }
        over = over.saturating_sub(*size);
        fewest += 1;
    }
    // …rounded up to a whole step, so the cut stays put while pictures arrive. Not
    // where that takes the newest too, the one the person just sent.
    let stepped = fewest.div_ceil(STEP).saturating_mul(STEP);
    if stepped < sizes.len() {
        stepped
    } else {
        fewest
    }
}

/// Leave the oldest images out of `messages` until at most `max` are left,
/// newest kept. Returns how many were left out.
///
/// In [`STEP`]s like [`keep_within`], but never a step larger than `max`: a
/// whole step past a cap of one would take the newest picture too — the one
/// the person just sent. With the step no larger than the cap, at least one
/// picture is always kept.
pub fn keep_newest(messages: &mut Vec<Message>, max: usize) -> usize {
    let total: usize = messages.iter().map(|m| m.images.len()).sum();
    drop_oldest(messages, count_cut(total, max), IMAGE_OVER_COUNT)
}

fn count_cut(total: usize, max: usize) -> usize {
    if total <= max {
        return 0;
    }
    let step = STEP.min(max).max(1);
    (total - max).div_ceil(step).saturating_mul(step).min(total)
}

fn drop_oldest(messages: &mut Vec<Message>, left_out: usize, note: &str) -> usize {
    let mut to_drop = left_out;
    let mut notes = Vec::new();
    for (index, message) in messages.iter_mut().enumerate() {
        if to_drop == 0 {
            break;
        }
        if message.images.is_empty() {
            continue;
        }
        let dropped = to_drop.min(message.images.len());
        message.images.drain(..dropped);
        to_drop -= dropped;
        notes.push((index, counted(note, dropped)));
    }
    say(messages, notes);
    left_out
}

/// `note`, with how many it stands for when more than one.
fn counted(note: &str, n: usize) -> String {
    if n == 1 {
        note.to_string()
    } else {
        format!("{note} (×{n})")
    }
}

/// Say each note where its pictures were: at the end of that message — or,
/// for a pinned task specification, in a message right after it, because one
/// must reach the provider word for word (`retention::validate_request`
/// refuses the request otherwise).
fn say(messages: &mut Vec<Message>, notes: Vec<(usize, String)>) {
    for (index, note) in notes.into_iter().rev() {
        let message = &mut messages[index];
        if message.internal_origin.as_deref()
            == Some(atomcode_kernel::session::retention::PINNED_ORIGIN)
        {
            let mut beside = Message::user(note);
            beside.synthetic = true;
            messages.insert(index + 1, beside);
        } else if message.text.is_empty() {
            message.text = note;
        } else {
            message.text.push_str("\n\n");
            message.text.push_str(&note);
        }
    }
}

/// A request the provider refused for its size — the body, not the context.
fn too_large(error: &RequestError) -> bool {
    // The code names our own check of the size, whatever words it comes with.
    let code = error.code.as_deref().unwrap_or_default();
    if error.http_status == Some(413) || code.contains("body_too_large") {
        return true;
    }
    let text = error.message.to_ascii_lowercase();
    text.contains("body_too_large")
        || text.contains("payload too large")
        || text.contains("request entity too large")
}

/// Nothing came back before the failure — no text, no reasoning, no tool call
/// begun. Only then is sending the request again this row's to do: once a reply
/// began, a second answer would replace it, and the stream recovery keeps it.
fn nothing_said(error: &RequestError) -> bool {
    error.partial.is_none() && !error.unexecuted_tool_output
}

/// A request the provider refused for a picture in it — not for its size, and
/// before any reply or tool call began (a stream that failed part way is the
/// stream recovery's: sending again here would throw away what was already said).
fn refused_image(error: &RequestError) -> bool {
    if !nothing_said(error) || error.context_overflow || too_large(error) {
        return false;
    }
    if !matches!(error.http_status, None | Some(400) | Some(422)) {
        return false;
    }
    let text = error.message.to_ascii_lowercase();
    text.contains("image")
        && [
            "unsupported",
            "not supported",
            "invalid",
            "format",
            "decode",
            "corrupt",
            "could not process",
        ]
        .iter()
        .any(|word| text.contains(word))
}

/// A request the provider refused for how many pictures it carried, before any
/// reply began: `Some(limit)`, with the count it said it takes when it said one.
///
/// Read from the words, which differ by server — vLLM's `At most 1 image(s) may
/// be provided in one prompt`, `too many images`, `maximum of 5 images`, `image
/// count exceeds the limit of 20`. Only a count: `image must be at most 5 MB` is
/// about size, and the number has to stand before `image` to be one.
fn image_count_limit(error: &RequestError) -> Option<Option<usize>> {
    if !nothing_said(error) || error.context_overflow {
        return None;
    }
    if !matches!(error.http_status, None | Some(400) | Some(413) | Some(422)) {
        return None;
    }
    let text = error.message.to_ascii_lowercase();
    if let Some(limit) = count_before_image(&text) {
        return Some(Some(limit));
    }
    let named = [
        "too many images",
        "image count",
        "number of images",
        "images count",
    ]
    .iter()
    .any(|phrase| text.contains(phrase));
    named.then(|| count_after_limit(&text))
}

/// `N` in "at most N image", "maximum of N images", "limit of N images",
/// "up to N images", "max N images".
fn count_before_image(text: &str) -> Option<usize> {
    const BOUNDS: [&str; 6] = [
        "at most",
        "maximum of",
        "maximum",
        "limit of",
        "up to",
        "max",
    ];
    text.match_indices("image").find_map(|(at, _)| {
        // The word itself — `image`, `images`, `image(s)` — not `image_url`.
        let after = &text[at + "image".len()..];
        let after = after
            .strip_prefix("(s)")
            .or_else(|| after.strip_prefix('s'))
            .unwrap_or(after);
        if after.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        let before = text[..at].trim_end();
        let digits = before.len() - before.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        if digits == 0 {
            return None;
        }
        let (words, number) = before.split_at(before.len() - digits);
        let words = words.trim_end();
        BOUNDS
            .iter()
            .any(|bound| words.ends_with(bound))
            .then(|| number.parse().ok())
            .flatten()
    })
}

/// The first number after a word that bounds it: "too many images: maximum
/// 100", "image count exceeds the limit of 20", "max is 500".
fn count_after_limit(text: &str) -> Option<usize> {
    [
        "at most", "maximum", "limit of", "limit is", "max is", "max",
    ]
    .iter()
    .filter_map(|bound| {
        let rest = &text[text.find(bound)? + bound.len()..];
        let rest = rest.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
        let rest = rest.strip_prefix("of ").unwrap_or(rest);
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
    .next()
}

/// The most pictures one request to each model may carry, as its provider said
/// — for as long as this process runs. See the module docs for why a count is
/// remembered when a refused picture is not.
fn learned_counts() -> &'static Mutex<HashMap<String, usize>> {
    static LEARNED: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();
    LEARNED.get_or_init(Default::default)
}

/// The model this request goes to, by name: the agent whose turn it is.
/// Empty outside a turn — and then nothing is learned or applied, or a count
/// one model said would hold for every model.
fn model_name() -> String {
    crate::agent::current()
        .and_then(|ctx| ctx.service::<crate::seams::LlmSvc>())
        .map(|provider| provider.model_name().to_string())
        .unwrap_or_default()
}

/// Which picture this is, by its bytes.
fn fingerprint(image: &ImageContent) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    image.data.hash(&mut hasher);
    hasher.finish()
}

/// Take the pictures `keep` refuses out of `messages`, saying `note` where they
/// were. `keep` may also correct a picture it keeps.
fn leave_out(
    messages: &mut Vec<Message>,
    note: &str,
    mut keep: impl FnMut(&mut ImageContent) -> bool,
) {
    let mut notes = Vec::new();
    for (index, message) in messages.iter_mut().enumerate() {
        let before = message.images.len();
        message.images.retain_mut(&mut keep);
        let gone = before - message.images.len();
        if gone > 0 {
            notes.push((index, counted(note, gone)));
        }
    }
    say(messages, notes);
}

// Only verdicts, never image data. A direct-mapped cache has a hard size
// limit and collisions between slots merely cause a fresh decode.
const CACHE_SLOTS: usize = 1024;
type Verdict = Option<&'static str>;
type Slot = Option<(u64, Verdict)>;

fn media_type(image: &ImageContent) -> Verdict {
    static CACHE: OnceLock<Mutex<Vec<Slot>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(vec![None; CACHE_SLOTS]));
    let key = fingerprint(image);
    let index = key as usize % CACHE_SLOTS;
    let entry = cache.lock().unwrap_or_else(|e| e.into_inner())[index];
    if let Some((known, verdict)) = entry {
        if known == key {
            return verdict;
        }
    }
    let verdict = atomcode_capabilities::image_normalize::base64_image_media_type(&image.data);
    cache.lock().unwrap_or_else(|e| e.into_inner())[index] = Some((key, verdict));
    verdict
}

/// Whether the request goes out without any picture, whatever they are.
fn withheld(limits: &ImageLimits) -> bool {
    limits.none || limits.unviewable
}

// Decide before copying payloads. Broken images consume neither byte nor count budget.
struct ImagePlan {
    types: Vec<Verdict>,
    bytes_cut: usize,
    count_cut: usize,
}

impl ImagePlan {
    fn new(messages: &[Message], limits: &ImageLimits) -> Self {
        let mut sizes = Vec::new();
        let mut types = Vec::new();
        if !withheld(limits) {
            for image in messages.iter().flat_map(|m| &m.images) {
                let verdict = media_type(image);
                if verdict.is_some() {
                    sizes.push(image.data.len());
                }
                types.push(verdict);
            }
        }
        let bytes_cut = limits.max_bytes.map_or(0, |max| byte_cut(&sizes, max));
        let count_cut = limits
            .max_count
            .map_or(0, |max| count_cut(sizes.len() - bytes_cut, max));
        Self {
            types,
            bytes_cut,
            count_cut,
        }
    }

    fn apply(self, messages: &mut Vec<Message>, limits: &mut ImageLimits) {
        if limits.unviewable {
            leave_out(messages, IMAGE_UNVIEWABLE, |_| false);
        } else if limits.none {
            leave_out(messages, IMAGE_WITHHELD, |_| false);
        } else if !self.types.is_empty() {
            let mut types = self.types.into_iter();
            let mut broken = 0;
            leave_out(messages, IMAGE_REFUSED, |image| {
                if let Some(mime) = types.next().expect("one verdict per image") {
                    if image.media_type != mime {
                        image.media_type = mime.into();
                    }
                    true
                } else {
                    broken += 1;
                    false
                }
            });
            if broken > 0 {
                tracing::warn!(broken, "images that do not decode left out of the request");
            }
            drop_oldest(messages, self.bytes_cut, IMAGE_LEFT_OUT);
            drop_oldest(messages, self.count_cut, IMAGE_OVER_COUNT);
        }
        let sent = messages.iter().flat_map(|m| &m.images);
        limits.sent = sent.clone().count();
        limits.sent_bytes = sent.map(|image| image.data.len()).sum();
    }
}

/// Apply the provider limits to an already owned request.
pub fn finalize(messages: &mut Vec<Message>, limits: &mut ImageLimits) {
    ImagePlan::new(messages, limits).apply(messages, limits);
}

/// Preserve the retry input. Only copy bytes for images the provider will see.
/// Empty slots preserve positions for the same omission notes as `finalize`.
pub(super) fn copy_for_send(messages: &mut [Message], limits: &mut ImageLimits) -> Vec<Message> {
    let plan = ImagePlan::new(messages, limits);
    let mut types = plan.types.iter();
    let mut skip = plan.bytes_cut + plan.count_cut;
    let mut sent = Vec::with_capacity(messages.len());
    for message in messages {
        if message.images.is_empty() {
            sent.push(message.clone());
            continue;
        }
        let images = std::mem::take(&mut message.images);
        let mut copy = message.clone();
        message.images = images;
        for image in &message.images {
            let valid = !withheld(limits) && types.next().expect("one verdict per image").is_some();
            if valid && skip == 0 {
                copy.images.push(image.clone());
            } else {
                if valid {
                    skip -= 1;
                }
                copy.images.push(ImageContent {
                    media_type: String::new(),
                    data: String::new(),
                });
            }
        }
        sent.push(copy);
    }
    plan.apply(&mut sent, limits);
    sent
}

struct ImageBudget {
    max_bytes: usize,
}

impl ImageBudget {
    fn new(max_bytes: usize) -> Self {
        Self { max_bytes }
    }
}

#[async_trait]
impl Waterfall<AgentRequest> for ImageBudget {
    async fn handle(
        &self,
        req: &mut ModelRequest,
        next: Next<'_, AgentRequest>,
    ) -> Result<ModelResponse, RequestError> {
        // Every request, pictures or not: a row nearer the provider may add
        // them. The limits apply to what is sent; the recoveries go by what
        // was. Each once: at most three sends. A retry goes out with the
        // request as the rows left it — compaction rewrites it once a turn —
        // and changes only what may be done with its pictures.
        let mut halved = false;
        let mut refused = false;
        let mut recounted = false;
        let model = model_name();
        req.images = ImageLimits {
            max_bytes: Some(self.max_bytes),
            max_count: (!model.is_empty())
                .then(|| {
                    learned_counts()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .get(&model)
                        .copied()
                })
                .flatten(),
            ..ImageLimits::default()
        };
        loop {
            // What this attempt sends is what the loop records for it — or
            // nothing, if it never reaches the provider.
            req.images.sent = 0;
            req.images.sent_bytes = 0;
            let result = next.run(req).await;
            let carried = req.images.sent > 0;
            let count_limit = match &result {
                Err(error) if !error.policy_denied => image_count_limit(error),
                _ => None,
            };
            match result {
                // A host policy refused it before any provider saw it.
                Err(error) if error.policy_denied => return Err(error),
                // Before the size arm: a gateway may say 413 for a count.
                Err(_) if req.images.sent > 1 && !recounted && count_limit.is_some() => {
                    // The newest the provider said it takes — fewer than were
                    // sent, or the second send would be refused the same way.
                    let limit = count_limit
                        .flatten()
                        .unwrap_or(1)
                        .clamp(1, req.images.sent - 1);
                    recounted = true;
                    req.images.max_count = Some(limit);
                    if !model.is_empty() {
                        learned_counts()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .entry(model.clone())
                            .and_modify(|known| *known = (*known).min(limit))
                            .or_insert(limit);
                    }
                    tracing::warn!(
                        sent = req.images.sent,
                        limit,
                        model = %model,
                        "the provider refused this request's image count; sending it again with the newest only"
                    );
                }
                Err(error) if carried && !halved && nothing_said(&error) && too_large(&error) => {
                    // Halve what was actually sent, not just the configured
                    // ceiling: a gateway may reject a request below it already.
                    halved = true;
                    req.images.max_bytes = Some(req.images.sent_bytes / 2);
                }
                Err(error) if carried && !refused && refused_image(&error) => {
                    // Which picture it was is not said in a form that maps
                    // back to a message, so the request goes again with none.
                    refused = true;
                    req.images.none = true;
                    tracing::warn!(
                        refused = req.images.sent,
                        "the provider refused this request's images; sending it again without them"
                    );
                }
                other => return other,
            }
        }
    }
}

pub struct ImageBudgetPlugin;

#[async_trait]
impl Plugin for ImageBudgetPlugin {
    fn name(&self) -> &'static str {
        "image-budget"
    }
    fn description(&self) -> &'static str {
        "how many images and image bytes one model request carries; the oldest are left out first"
    }
    async fn apply(&self, ctx: &Context, config: &Value) -> Result<(), String> {
        #[derive(Deserialize)]
        struct Row {
            #[serde(default = "default_max_bytes")]
            max_bytes: usize,
        }
        fn default_max_bytes() -> usize {
            8 * 1024 * 1024
        }
        let max_bytes = if config.is_null() {
            default_max_bytes()
        } else {
            serde_json::from_value::<Row>(config.clone())
                .map_err(|e| format!("bad config: {e}"))?
                .max_bytes
        };
        let _ = ctx.on_waterfall::<AgentRequest>(Arc::new(ImageBudget::new(max_bytes)), false);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(bytes: usize) -> ImageContent {
        ImageContent {
            media_type: "image/png".into(),
            data: "x".repeat(bytes),
        }
    }

    /// A picture of `bytes` encoded bytes that decodes: a PNG followed by zeros,
    /// which a decoder stops reading at `IEND`. `bytes` is 96 plus a multiple of 4.
    fn decodable(bytes: usize) -> ImageContent {
        const UNPADDED_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4zwAE/wEHAAH/4iOeWQAAAABJRU5ErkJgggAA";
        assert!(bytes >= UNPADDED_PNG.len() && (bytes - UNPADDED_PNG.len()) % 4 == 0);
        ImageContent {
            media_type: "image/png".into(),
            data: format!("{UNPADDED_PNG}{}", "A".repeat(bytes - UNPADDED_PNG.len())),
        }
    }

    fn carrying(text: &str, images: Vec<ImageContent>) -> Message {
        Message::user_with_images(text, images)
    }

    #[test]
    fn sending_only_survivors_preserves_retry_input_and_omission_notes() {
        let original = vec![
            carrying("first", vec![picture(50), decodable(96)]),
            carrying("next", (1..=7).map(|i| decodable(96 + i * 4)).collect()),
        ];
        for none in [true, false] {
            let mut limits = ImageLimits {
                none,
                max_bytes: Some(750),
                max_count: Some(1),
                ..Default::default()
            };
            let mut expected = original.clone();
            finalize(&mut expected, &mut limits);
            let mut input = original.clone();
            let sent = copy_for_send(&mut input, &mut limits);
            assert_eq!(input, original);
            assert_eq!(sent, expected);
            assert_eq!(limits.sent, usize::from(!none));
            assert_eq!(limits.sent_bytes, if none { 0 } else { 124 });
        }
    }

    /// What a tool's screenshot becomes for a text-only model: the message that
    /// carried it says so instead of going out empty.
    #[test]
    fn a_model_that_views_no_images_is_told_one_was_left_out() {
        let mut messages = vec![
            carrying("", vec![decodable(96)]),
            carrying("two", vec![decodable(96), picture(50)]),
            Message::user("none"),
        ];
        let original = messages.clone();
        let mut limits = ImageLimits {
            unviewable: true,
            ..Default::default()
        };
        let sent = copy_for_send(&mut messages, &mut limits);
        assert_eq!(messages, original, "a later model may view them");
        assert_eq!(images_in(&sent), 0);
        assert_eq!(sent[0].text, IMAGE_UNVIEWABLE);
        assert_eq!(sent[1].text, format!("two\n\n{IMAGE_UNVIEWABLE} (×2)"));
        assert_eq!(sent[2], original[2]);
        assert_eq!((limits.sent, limits.sent_bytes), (0, 0));
    }

    #[test]
    fn the_oldest_pictures_are_left_out_first_and_said_so() {
        let mut messages: Vec<Message> = (0..6)
            .map(|n| carrying(&format!("frame {n}"), vec![picture(4)]))
            .collect();
        // 24 bytes over a 20-byte budget: one has to go, so a whole step goes.
        assert_eq!(keep_within(&mut messages, 20), 4);
        for gone in &messages[..4] {
            assert!(gone.images.is_empty());
            assert!(gone.text.ends_with(IMAGE_LEFT_OUT), "{}", gone.text);
        }
        assert_eq!(messages[4].images.len(), 1);
        assert_eq!(messages[5].images.len(), 1, "the newest stays");
        assert_eq!(messages[5].text, "frame 5", "a kept one is untouched");
    }

    /// The cut holds still while pictures keep arriving, so the request's
    /// prefix — what a prompt cache matches — does not change every round.
    #[test]
    fn the_cut_moves_a_step_at_a_time_not_every_round() {
        let cut = |n: usize| {
            let mut messages: Vec<Message> =
                (0..n).map(|_| carrying("", vec![picture(4)])).collect();
            keep_within(&mut messages, 20)
        };
        assert_eq!(cut(5), 0);
        assert_eq!([cut(6), cut(7), cut(8), cut(9)], [4, 4, 4, 4]);
        assert_eq!(cut(10), 8, "and then a whole step more");
    }

    #[test]
    fn within_one_message_the_oldest_go_first() {
        let mut messages = vec![carrying("two", vec![picture(5), picture(5)])];
        assert_eq!(
            keep_within(&mut messages, 6),
            1,
            "a whole step would take the newest too"
        );
        assert_eq!(messages[0].images.len(), 1);
        assert_eq!(messages[0].text, format!("two\n\n{IMAGE_LEFT_OUT}"));
        // One that is too large by itself still goes.
        assert_eq!(keep_within(&mut messages, 4), 1);
        assert!(messages[0].images.is_empty());
    }

    #[test]
    fn under_budget_nothing_changes() {
        let mut messages = vec![
            carrying("a", vec![picture(3)]),
            carrying("b", vec![picture(3)]),
        ];
        let before = messages.clone();
        assert_eq!(keep_within(&mut messages, 100), 0);
        assert_eq!(messages, before);
    }

    /// A 2×1 PNG, and the same file cut short: the header still parses, the
    /// pixels do not.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAADUlEQVR4nGP4zwAE/wEHAAH/4iOeWQAAAABJRU5ErkJggg==";
    const CUT_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjd";

    fn png(data: &str) -> ImageContent {
        ImageContent {
            media_type: "image/png".into(),
            data: data.into(),
        }
    }

    fn request(messages: Vec<Message>) -> ModelRequest {
        ModelRequest {
            messages,
            tools: vec![],
            options: Default::default(),
            turn: 1,
            round: 1,
            answering_a_nudge: false,
            omitted_reasoning_rounds: Vec::new(),
            empty_bad_requests: 0,
            images: Default::default(),
        }
    }

    fn images_in(messages: &[Message]) -> usize {
        messages.iter().map(|m| m.images.len()).sum()
    }

    /// DeepSeek's words for a picture it will not take, as the user saw them.
    const REFUSED: &str = "HTTP 400: [invalid_request_error/invalid_request_error] \
        .messages[10].content[0]: You have uploaded an unsupported image. Please make sure \
        your image is valid and in a supported image format.";

    fn refused() -> RequestError {
        let mut error = RequestError::message(REFUSED);
        error.http_status = Some(400);
        error
    }

    /// What one request went through: its result, how many pictures each
    /// attempt sent, what the last attempt sent, and the request afterwards.
    struct Sent {
        result: Result<ModelResponse, RequestError>,
        seen: Vec<usize>,
        last: Vec<Message>,
        req: ModelRequest,
    }

    /// Run one request through `row` — and through `inner`, rows that sit
    /// between it and the provider — to an end that does what the agent loop
    /// does with a request (`finalize` a copy, send that), the provider
    /// answering with `answer` given how many pictures it was sent.
    async fn send_through(
        row: Arc<ImageBudget>,
        inner: Vec<Arc<dyn Waterfall<AgentRequest>>>,
        messages: Vec<Message>,
        answer: fn(usize) -> Result<(), RequestError>,
    ) -> Sent {
        use atomcode_plexus::{App, ConfigTree, PluginRegistry};
        let app = App::new(PluginRegistry::new(), ConfigTree::from_layers([]).unwrap());
        let mut guards = vec![app.context().on_waterfall::<AgentRequest>(row, false)];
        for listener in inner {
            guards.push(app.context().on_waterfall::<AgentRequest>(listener, false));
        }
        let mut req = request(messages);
        let seen = Mutex::new(Vec::new());
        let last = Mutex::new(Vec::new());
        let result = app
            .context()
            .waterfall::<AgentRequest, _>(&mut req, |req| {
                let mut sent = req.messages.clone();
                finalize(&mut sent, &mut req.images);
                let carried = images_in(&sent);
                seen.lock().unwrap().push(carried);
                *last.lock().unwrap() = sent;
                Box::pin(async move { answer(carried).map(|()| ModelResponse::default()) })
            })
            .await;
        drop(guards);
        Sent {
            result,
            seen: seen.into_inner().unwrap(),
            last: last.into_inner().unwrap(),
            req,
        }
    }

    async fn send(
        row: Arc<ImageBudget>,
        messages: Vec<Message>,
        answer: fn(usize) -> Result<(), RequestError>,
    ) -> Sent {
        send_through(row, vec![], messages, answer).await
    }

    fn row() -> Arc<ImageBudget> {
        Arc::new(ImageBudget::new(8 * 1024 * 1024))
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_413_below_the_configured_budget_retries_with_fewer_images() {
        fn too_large(_: usize) -> Result<(), RequestError> {
            let mut error = RequestError::message("payload too large");
            error.http_status = Some(413);
            Err(error)
        }
        let frames = vec![carrying("frames", vec![decodable(100); 6])];
        let sent = send(row(), frames, too_large).await;
        assert!(sent.result.is_err(), "a second refusal must propagate");
        assert_eq!(sent.seen, [6, 2], "600 bytes, then half: two");
        assert_eq!(
            sent.req.messages[0].images.len(),
            6,
            "the request as projected is untouched"
        );
        assert_eq!(sent.last[0].text.matches(IMAGE_LEFT_OUT).count(), 1);
    }

    /// The reported session: a picture that does not decode was sent, refused,
    /// and — being in the history — sent and refused on every request after.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_picture_that_does_not_decode_is_never_sent() {
        let messages = vec![
            carrying("good", vec![png(PNG)]),
            carrying("", vec![png(CUT_PNG)]),
        ];
        let sent = send(row(), messages, |_| Ok(())).await;
        assert!(sent.result.is_ok());
        assert_eq!(sent.seen, [1], "only the good picture goes, in one request");
        assert!(
            sent.last[1].text.contains(IMAGE_REFUSED),
            "{}",
            sent.last[1].text
        );
        assert_eq!(sent.last[0].images.len(), 1);
    }

    /// A row between this one and the provider may rebuild the request from the
    /// log — compaction does — and so bring back every picture this row left
    /// out. What goes to the provider is checked where it is sent.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_rebuilt_request_cannot_bring_a_broken_picture_back() {
        struct Rebuild;
        #[async_trait]
        impl Waterfall<AgentRequest> for Rebuild {
            async fn handle(
                &self,
                req: &mut ModelRequest,
                next: Next<'_, AgentRequest>,
            ) -> Result<ModelResponse, RequestError> {
                req.messages = vec![carrying("summary", vec![png(CUT_PNG)])];
                next.run(req).await
            }
        }
        let messages = vec![carrying("look", vec![png(PNG)])];
        let sent = send_through(row(), vec![Arc::new(Rebuild)], messages, |_| Ok(())).await;
        assert_eq!(sent.seen, [0]);
        assert!(sent.last[0].text.contains(IMAGE_REFUSED));
    }

    /// A picture that does not decode takes no room in the budget: the good one
    /// it would have pushed out still goes.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_broken_picture_does_not_take_a_good_ones_place() {
        let messages = vec![
            carrying("older", vec![decodable(100)]),
            carrying("newer", vec![png(CUT_PNG)]),
        ];
        let sent = send(Arc::new(ImageBudget::new(100)), messages, |_| Ok(())).await;
        assert_eq!(sent.seen, [1]);
        assert!(
            !sent.last[0].text.contains(IMAGE_LEFT_OUT),
            "{}",
            sent.last[0].text
        );
    }

    /// A picture this host decodes but the provider will not take: the request
    /// goes again without pictures — every time, since nothing says which one
    /// it was or whether the next model would take it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_picture_the_provider_refuses_does_not_end_the_session() {
        fn deepseek(carried: usize) -> Result<(), RequestError> {
            if carried == 0 {
                Ok(())
            } else {
                Err(refused())
            }
        }
        let row = row();
        let history = vec![carrying("look", vec![png(PNG)])];
        let sent = send(row.clone(), history.clone(), deepseek).await;
        assert!(sent.result.is_ok(), "{:?}", sent.result);
        assert_eq!(sent.seen, [1, 0]);
        assert!(sent.last[0].text.contains(IMAGE_WITHHELD));
        let sent = send(row, history, deepseek).await;
        assert!(sent.result.is_ok());
        assert_eq!(
            sent.seen,
            [1, 0],
            "and the next request recovers the same way"
        );
    }

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refusal_that_is_not_about_a_picture_is_let_through() {
        fn bad_request(_: usize) -> Result<(), RequestError> {
            let mut error = RequestError::message("HTTP 400: invalid tool_call_id");
            error.http_status = Some(400);
            Err(error)
        }
        let messages = vec![carrying("look", vec![png(PNG)])];
        let sent = send(row(), messages, bad_request).await;
        assert!(sent.result.is_err());
        assert_eq!(sent.seen, [1], "not retried");
    }

    fn pinned(text: &str, images: Vec<ImageContent>) -> Message {
        let mut message = carrying(text, images);
        message.internal_origin =
            Some(atomcode_kernel::session::retention::PINNED_ORIGIN.to_string());
        message
    }

    /// A pinned task specification must reach the provider word for word —
    /// `validate_request` refuses the request otherwise — so what is said about
    /// its picture goes beside it, not into it.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_pinned_message_keeps_its_words_when_its_picture_is_left_out() {
        let messages = vec![pinned("the spec", vec![png(CUT_PNG)])];
        let sent = send(row(), messages, |_| Ok(())).await;
        assert!(sent.result.is_ok());
        assert_eq!(sent.last[0].text, "the spec");
        assert!(sent.last[0].images.is_empty());
        assert!(
            sent.last.iter().any(|m| m.text.contains(IMAGE_REFUSED)),
            "said beside it"
        );
    }

    #[test]
    fn a_pinned_message_keeps_its_words_when_the_budget_cuts_its_pictures() {
        let mut messages = vec![pinned("the spec", vec![picture(4); 6])];
        assert_eq!(keep_within(&mut messages, 8), 4);
        assert_eq!(messages[0].text, "the spec");
        assert!(messages.iter().any(|m| m.text.contains(IMAGE_LEFT_OUT)));
    }

    /// Refused with two pictures, the provider said nothing about which: the
    /// one it did take must still go next time.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refusal_of_a_batch_does_not_shut_out_its_good_pictures() {
        fn refuses_the_pair(carried: usize) -> Result<(), RequestError> {
            if carried < 2 {
                Ok(())
            } else {
                Err(refused())
            }
        }
        let row = row();
        let pair = vec![carrying("two", vec![png(PNG), decodable(100)])];
        let sent = send(row.clone(), pair, refuses_the_pair).await;
        assert!(sent.result.is_ok());
        assert_eq!(sent.seen, [2, 0]);
        let good = vec![carrying("one", vec![decodable(100)])];
        let sent = send(row, good, refuses_the_pair).await;
        assert_eq!(sent.seen, [1], "the good picture is not shut out");
    }

    /// Too large first, then a refused picture: both recoveries apply, in turn.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refused_picture_after_a_413_is_still_recovered() {
        fn gateway(carried: usize) -> Result<(), RequestError> {
            match carried {
                0 => Ok(()),
                6 => {
                    let mut error = RequestError::message("payload too large");
                    error.http_status = Some(413);
                    Err(error)
                }
                _ => Err(refused()),
            }
        }
        let frames = vec![carrying("frames", vec![decodable(100); 6])];
        let sent = send(row(), frames, gateway).await;
        assert!(sent.result.is_ok(), "{:?}", sent.result);
        assert_eq!(sent.seen, [6, 2, 0]);
    }

    /// A refusal that arrives after the reply began is the stream recovery's to
    /// handle: sending again here would throw away what was already said.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refusal_after_output_began_is_not_resent() {
        fn mid_stream(_: usize) -> Result<(), RequestError> {
            let mut error = refused();
            error.partial = Some(Box::new(ModelResponse {
                text: "half a reply".into(),
                ..Default::default()
            }));
            Err(error)
        }
        let messages = vec![carrying("look", vec![png(PNG)])];
        let sent = send(row(), messages, mid_stream).await;
        assert_eq!(sent.seen, [1]);
        assert_eq!(
            sent.result.unwrap_err().partial.unwrap().text,
            "half a reply"
        );
    }

    /// Nor after the model began writing a tool call, with nothing else yet.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_refusal_after_a_tool_call_began_is_not_resent() {
        fn mid_call(_: usize) -> Result<(), RequestError> {
            let mut error = refused();
            error.unexecuted_tool_output = true;
            Err(error)
        }
        let messages = vec![carrying("look", vec![png(PNG)])];
        let sent = send(row(), messages, mid_call).await;
        assert_eq!(sent.seen, [1]);
        assert!(sent.result.unwrap_err().unexecuted_tool_output);
    }

    /// Compaction rewrites the request once per turn, nearer the provider than
    /// this row: a retry must go out with what it made of the request, not with
    /// what this row was handed.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_retry_keeps_what_a_row_nearer_the_provider_made_of_the_request() {
        struct CompactOnce(std::sync::atomic::AtomicBool);
        #[async_trait]
        impl Waterfall<AgentRequest> for CompactOnce {
            async fn handle(
                &self,
                req: &mut ModelRequest,
                next: Next<'_, AgentRequest>,
            ) -> Result<ModelResponse, RequestError> {
                if !self.0.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    req.messages = vec![carrying("the summary", vec![png(PNG)])];
                }
                next.run(req).await
            }
        }
        fn deepseek(carried: usize) -> Result<(), RequestError> {
            if carried == 0 {
                Ok(())
            } else {
                Err(refused())
            }
        }
        let messages = vec![carrying("the long history", vec![png(PNG)])];
        let compact = Arc::new(CompactOnce(Default::default()));
        let sent = send_through(row(), vec![compact], messages, deepseek).await;
        assert!(sent.result.is_ok(), "{:?}", sent.result);
        assert_eq!(sent.seen, [1, 0]);
        assert!(
            sent.last[0].text.starts_with("the summary"),
            "the retry undid the compaction: {}",
            sent.last[0].text
        );
    }

    /// A row nearer the provider may add the pictures itself: the budget and
    /// the recoveries still hold for what is actually sent.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn pictures_added_nearer_the_provider_are_held_to_the_budget() {
        struct AddFrames;
        #[async_trait]
        impl Waterfall<AgentRequest> for AddFrames {
            async fn handle(
                &self,
                req: &mut ModelRequest,
                next: Next<'_, AgentRequest>,
            ) -> Result<ModelResponse, RequestError> {
                if req.messages.iter().all(|m| m.images.is_empty()) {
                    req.messages
                        .push(carrying("frames", vec![decodable(96); 6]));
                }
                next.run(req).await
            }
        }
        let text_only = vec![carrying("look", vec![])];
        let sent = send_through(
            Arc::new(ImageBudget::new(320)),
            vec![Arc::new(AddFrames)],
            text_only.clone(),
            |_| Ok(()),
        )
        .await;
        assert_eq!(sent.seen, [2], "576 bytes over 320: a step of four goes");

        fn deepseek(carried: usize) -> Result<(), RequestError> {
            if carried == 0 {
                Ok(())
            } else {
                Err(refused())
            }
        }
        let sent = send_through(row(), vec![Arc::new(AddFrames)], text_only, deepseek).await;
        assert!(sent.result.is_ok(), "{:?}", sent.result);
        assert_eq!(sent.seen, [6, 0]);
    }

    /// A 413 that arrives after the reply began is not sent again either: the
    /// second answer would replace what was already said.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_413_after_output_began_is_not_resent() {
        fn mid_stream(_: usize) -> Result<(), RequestError> {
            let mut error = RequestError::message("payload too large");
            error.http_status = Some(413);
            error.partial = Some(Box::new(ModelResponse {
                text: "half a reply".into(),
                ..Default::default()
            }));
            Err(error)
        }
        let frames = vec![carrying("frames", vec![decodable(100); 6])];
        let sent = send(row(), frames, mid_stream).await;
        assert_eq!(sent.seen, [6]);
        assert_eq!(
            sent.result.unwrap_err().partial.unwrap().text,
            "half a reply"
        );
    }

    /// An attempt that never reached the provider sent nothing: a host policy
    /// refusing it is not the provider refusing pictures, and is not resent.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_policy_refusal_before_the_provider_is_not_taken_for_its_answer() {
        /// Lets the first attempt through, refuses the second, and would let
        /// a third through.
        struct DenySecond(std::sync::atomic::AtomicUsize);
        #[async_trait]
        impl Waterfall<AgentRequest> for DenySecond {
            async fn handle(
                &self,
                req: &mut ModelRequest,
                next: Next<'_, AgentRequest>,
            ) -> Result<ModelResponse, RequestError> {
                if self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                    let mut denied =
                        RequestError::message("denied by host policy: unsupported image");
                    denied.policy_denied = true;
                    return Err(denied);
                }
                next.run(req).await
            }
        }
        fn too_large_once(carried: usize) -> Result<(), RequestError> {
            if carried < 6 {
                return Ok(());
            }
            let mut error = RequestError::message("payload too large");
            error.http_status = Some(413);
            Err(error)
        }
        let frames = vec![carrying("frames", vec![decodable(100); 6])];
        let deny = Arc::new(DenySecond(Default::default()));
        let sent = send_through(row(), vec![deny], frames, too_large_once).await;
        assert_eq!(sent.seen, [6], "the provider was asked once");
        assert!(sent.result.unwrap_err().policy_denied);
    }

    /// The label a picture arrived with is not trusted: it goes out named by
    /// its bytes.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_picture_goes_out_named_by_its_bytes() {
        let mislabeled = ImageContent {
            media_type: "image/jpeg".into(),
            data: PNG.into(),
        };
        let sent = send(row(), vec![carrying("look", vec![mislabeled])], |_| Ok(())).await;
        assert_eq!(sent.last[0].images[0].media_type, "image/png");
    }

    #[test]
    fn a_refused_picture_is_recognised_by_what_it_says() {
        let refused = |text: &str| {
            let mut error = RequestError::message(text);
            error.http_status = Some(400);
            refused_image(&error)
        };
        assert!(refused(REFUSED));
        assert!(refused("Invalid image data"));
        assert!(refused("Could not process image"));
        assert!(!refused("invalid tool_call_id"));
        assert!(!refused("context_length_exceeded"));
    }

    #[test]
    fn a_body_too_large_is_recognised_by_status_or_by_what_it_says() {
        let mut by_status = RequestError::message("whatever");
        by_status.http_status = Some(413);
        assert!(too_large(&by_status));
        let mut by_code = RequestError::message("whatever");
        by_code.code = Some("request_body_too_large".into());
        assert!(too_large(&by_code));
        assert!(too_large(&RequestError::message(
            "HTTP 413: [ATOMCODE_BODY_TOO_LARGE] 请求体超过 20MB 限制"
        )));
        assert!(too_large(&RequestError::message("Payload Too Large")));
        assert!(!too_large(&RequestError::message(
            "context_length_exceeded"
        )));
    }

    /// The words of the reported session: the AtomGit gateway in front of a
    /// vLLM deployment started with one picture per prompt.
    const ONE_PER_PROMPT: &str = "HTTP 400: [400] litellm.BadRequestError: OpenAIException - \
        At most 1 image(s) may be provided in one prompt. (parameter=image)No fallback model \
        group found for original model_group=Qwen4-35B-A3B.";

    fn bad_request(text: &str) -> RequestError {
        let mut error = RequestError::message(text);
        error.http_status = Some(400);
        error
    }

    #[test]
    fn a_count_refusal_is_recognised_and_its_count_read() {
        let limit = |text: &str| image_count_limit(&bad_request(text));
        assert_eq!(limit(ONE_PER_PROMPT), Some(Some(1)));
        assert_eq!(
            limit("A maximum of 5 images may be provided"),
            Some(Some(5))
        );
        assert_eq!(limit("too many images: maximum 100"), Some(Some(100)));
        assert_eq!(limit("image count exceeds the limit of 20"), Some(Some(20)));
        assert_eq!(limit("Too many images in request"), Some(None));
        // Size, format and everything else are not a count.
        assert_eq!(limit("image must be at most 5 MB"), None);
        assert_eq!(limit("at most 2 image_url parts per message"), None);
        assert_eq!(limit(REFUSED), None);
        assert_eq!(limit("invalid tool_call_id"), None);
        let mut overflow = bad_request(ONE_PER_PROMPT);
        overflow.context_overflow = true;
        assert_eq!(image_count_limit(&overflow), None);
    }

    #[test]
    fn a_count_cap_keeps_the_newest_and_never_all_of_them_out() {
        let mut two = vec![
            carrying("old", vec![picture(4)]),
            carrying("new", vec![picture(4)]),
        ];
        assert_eq!(
            keep_newest(&mut two, 1),
            1,
            "a cap of one takes one, not a step"
        );
        assert!(two[0].images.is_empty());
        assert!(two[0].text.ends_with(IMAGE_OVER_COUNT), "{}", two[0].text);
        assert_eq!(two[1].images.len(), 1, "the newest is the one kept");

        let mut seven: Vec<Message> = (0..7).map(|_| carrying("", vec![picture(4)])).collect();
        assert_eq!(
            keep_newest(&mut seven, 5),
            4,
            "a whole step, no larger than the cap"
        );
        assert_eq!(images_in(&seven), 3);

        let mut under = vec![carrying("", vec![picture(4)])];
        assert_eq!(keep_newest(&mut under, 1), 0);
    }

    /// The reported session: the second turn sends the first turn's picture
    /// beside its own and is refused — and so would every request after it be.
    /// It goes again with the newest only. (Remembering the count needs the
    /// model's name, which only a running agent has: see the coding test
    /// `a_deployment_that_takes_one_picture_per_prompt_does_not_end_the_session`.)
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_count_the_provider_refuses_does_not_end_the_session() {
        fn one_per_prompt(carried: usize) -> Result<(), RequestError> {
            if carried > 1 {
                Err(bad_request(ONE_PER_PROMPT))
            } else {
                Ok(())
            }
        }
        let row = row();
        let history = vec![
            carrying("first", vec![decodable(100)]),
            carrying("second", vec![png(PNG)]),
        ];
        let sent = send(row.clone(), history.clone(), one_per_prompt).await;
        assert!(sent.result.is_ok(), "{:?}", sent.result);
        assert_eq!(sent.seen, [2, 1]);
        assert!(
            sent.last[0].text.contains(IMAGE_OVER_COUNT),
            "{}",
            sent.last[0].text
        );
        assert_eq!(
            sent.last[1].images,
            vec![png(PNG)],
            "the picture just sent is seen"
        );
        assert_eq!(
            sent.req.messages[0].images.len(),
            1,
            "the request as projected is untouched"
        );

        let sent = send(row, history, one_per_prompt).await;
        assert!(sent.result.is_ok());
        assert_eq!(
            sent.seen,
            [2, 1],
            "with no model to hold it to, nothing is remembered"
        );
    }

    /// One picture refused for a count of one cannot be helped by sending
    /// fewer: the refusal goes through as it came.
    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn a_count_refusal_of_a_single_picture_is_let_through() {
        fn refuse(_: usize) -> Result<(), RequestError> {
            Err(bad_request(ONE_PER_PROMPT))
        }
        let sent = send(row(), vec![carrying("look", vec![png(PNG)])], refuse).await;
        assert!(sent.result.is_err());
        assert_eq!(sent.seen, [1], "not retried");
    }
}
