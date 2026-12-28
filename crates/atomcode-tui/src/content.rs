//! The six things a conversation says, as semantic values.
//!
//! Not pre-rendered lines: freezing the width at fold time would make a resize
//! impossible without changing content, which the freeze rule forbids. Keeping
//! them semantic is exactly what lets presentation stay mutable while content
//! does not.

use crate::block::{hash_of, Content, ContentHash, RenderCtx, ShapeCaps};
use crate::caps::{Caps, Glyph};
use crate::frame::{Color, Line, Span, Style};
use crate::i18n::product::{t as pt, Msg as PMsg};
use crate::i18n::{t, Msg};
use crate::theme::{self, Role};
use crate::width;
use atomcode_capabilities::tools::bash::{
    failed_exit, polled_status, started_job, stopped_status, PolledStatus,
};
use atomcode_capabilities::tools::request_user_input::{
    parse_batch, read_result, ReadAnswer, REQUEST_USER_INPUT_KIND,
};
use atomcode_harness::seams::StopReason;

/// Metadata: the mark on a line, a tool's `· 6 行`, a folded thought.
///
/// A role, not SGR 2. `Style::dim` — "let the terminal decide how much darker"
/// — is what this used to be, and it is why so much of the screen was grey: the
/// contrast was chosen by the terminal, after the palette had done arithmetic
/// to guarantee it, and nothing in the tree could measure the result. The role
/// recedes by a measured amount instead, and `--probe-terminal` reports it.
fn muted() -> Style {
    Style::new().fg(Color::role(Role::Muted))
}

/// The thought's own ink: [`Role::Faint`], halfway from the terminal's text back
/// to the surface — the brightness the classic front end gives its `resumed:`
/// rule. The reasoning channel is skimmed rather than read, so it sits one clear
/// step behind the metadata around it.
fn faint() -> Style {
    Style::new().fg(Color::role(Role::Faint))
}
fn user() -> Style {
    Style::new().fg(Color::role(Role::Accent))
}
fn tool() -> Style {
    Style::new().fg(Color::role(Role::ToolName))
}
fn bad() -> Style {
    Style::new().fg(Color::role(Role::Error))
}
fn ok() -> Style {
    Style::new().fg(Color::role(Role::Success))
}
/// A call that has receded behind a fold.
///
/// A light grey (#A8A8A8), so a folded line reads as scaffolding over the answer rather
/// than as one more thing being said: an expanded call is a fact the reader is
/// looking at, a folded one is a fact they have chosen not to, so it recedes
/// like the rest of the chrome. The whole summary takes it — name, subject and
/// mark alike — because a line that stated two colours would be saying two
/// things. (An accent here read as *louder* than the open call, the opposite of
/// receding.)
///
/// It overrides the state a call is in, deliberately. A run that is still going
/// is [`warn`] *while it is open*, where the reader is watching it; folded, it
/// has already told the reader it exists, and the live line below is where "in
/// flight" is stated.
fn fold() -> Style {
    Style::new().fg(Color::role(Role::Muted))
}

/// The ink a click is announced in — the tail a lid ends with (`点击展开` on a
/// folded row, `点击收起` on an open one).
///
/// The terminal's own foreground — white on a dark screen — against the muted
/// grey of the row it ends: a tail in the same grey said "this row opens" to
/// nobody, it read as more of the metadata beside it. Not the accent: the
/// person asked for it plain, and plain ink on a grey row is already the one
/// thing that stands out. Used by every such tail — and by the
/// `已折叠 N 行，点击展开` seam in a call's preview (`host.rs`) — so "click
/// here" looks the same wherever it is said.
///
/// A *thought's* row is the exception, and by measure: there the whole row is
/// the click target rather than something a tail is appended to, so it takes
/// [`lid_ink`] — this ink, in bold.
pub(crate) fn tail_ink() -> Style {
    Style::new()
}

/// The ink a thought's lid row is drawn in — its words and the tail on them.
///
/// The terminal's own foreground ([`tail_ink`]), in **bold**. That is not a
/// shortcut around the palette: nothing in this theme is brighter than the
/// terminal's own text — [`Role::Secondary`] and [`Role::ToolName`] *are* that
/// foreground (`resolve` returns `None` for them, and
/// `body_text_keeps_the_terminals_own_foreground` holds that) — and every other
/// role is a measured step *below* it. Weight is the one lever left above the
/// prose, and this row is the handle.
fn lid_ink() -> Style {
    tail_ink().bold()
}

fn wrapped(text: &str, w: u16, style: Style, prefix: &str) -> Vec<Line> {
    if w == 0 {
        return Vec::new();
    }
    let indent = width::str_width(prefix);
    let body = (w as usize).saturating_sub(indent).max(1);
    let mut out = Vec::new();
    for (i, piece) in width::wrap(text, body).into_iter().enumerate() {
        let lead = if i == 0 {
            prefix.to_string()
        } else {
            " ".repeat(indent)
        };
        // Truncate unconditionally at the end: at a width narrower than the
        // prefix itself, the prefix alone would overflow. Content must never
        // exceed the width it was given, whatever the reason.
        out.push(
            Line::from_spans(vec![
                Span::styled(lead, muted()),
                Span::styled(piece, style),
            ])
            .truncate(w as usize),
        );
    }
    out
}

/// What the user said.
#[derive(Debug)]
pub struct UserSaid {
    text: String,
    /// When it was said (ms since the epoch); `0` when nobody recorded it.
    at_ms: u64,
}

impl UserSaid {
    pub fn new(text: String) -> Self {
        Self::at(text, 0)
    }
    pub fn at(text: String, at_ms: u64) -> Self {
        Self { text, at_ms }
    }
}

/// The opening block of a new session: the brand, the mascot, where you are, and
/// a few commands worth knowing.
///
/// A **stream producer**'s block, not a view module's: it happens once, it has
/// history, and a reader who scrolls back up should still find it
/// (`docs/adr/0004`). That is also why it refuses to fold.
///
/// The tips are decided when the block is built, never in `lines`: `lines` is
/// called every frame and must be pure, so a block that rolled its tips there
/// would change under the reader and its `content_hash` would move every frame.
/// Tuix needed a persisted `welcome_tip_indices` to work around exactly that;
/// deciding once is the cheaper way to the same property.
#[derive(Debug)]
pub struct WelcomeBlock {
    /// Already a display string — the caller folds the home directory away.
    pub cwd: String,
    pub model: Option<String>,
    pub version: &'static str,
    /// The heading above the tips, as the words in force wrote it.
    ///
    /// Settled here rather than read from a constant in `lines`, for the same
    /// reason the tips are: `lines` runs every frame, and the heading is one of
    /// the things the block *says* — so it belongs to the block, not to the
    /// layout.
    pub heading: String,
    /// The tips to show, as `(command, what it does)`.
    pub tips: Vec<(String, String)>,
    /// What this build calls itself. Handed in by the row that mounts the
    /// producer, so a downstream build changes it in the config tree rather
    /// than in this file.
    pub brand: std::sync::Arc<Brand>,
    /// A dim line under the working directory and the model
    /// (`OpeningNotices::welcome_note`).
    pub note: Option<String>,
    pub model_setup: Option<crate::model_setup::SetupView>,
    /// The holiday decoration under the header. Only its paint animates.
    pub season: Option<crate::festive::Season>,
}

/// What the welcome block says, in the language in force.
///
/// **A seam, not a table.** A build that ships one language writes the words in
/// its own rows (see `modules::welcome`'s shipped set); a product that already
/// has a localisation — this one keeps its in `atomcode-config` — hands an
/// implementation in and the block follows `/language` with the rest of the
/// product rather than growing a second, hand-kept copy of the same sentences.
///
/// That copy is the thing this trait exists to prevent: a second list of
/// descriptions is how the welcome screen comes to describe a command
/// differently from the command's own help, and it is the reason `about` is
/// asked by name instead of the block owning a list.
///
/// A command this build has no words for gets `None`, and the tip falls back to
/// the command's own description — never a blank one, and never a translation
/// invented at the call site.
pub trait WelcomeWords: Send + Sync + 'static {
    /// The heading above the tips.
    fn heading(&self) -> String;

    /// One short line for `command`, without the leading slash.
    fn about(&self, command: &str) -> Option<String>;

    /// Whether what `command`'s tip suggests is already done for this person —
    /// `/login` on a machine that is signed in. Such a tip is left out: the
    /// block would otherwise greet a signed-in person with "领取免费额度" every
    /// launch. Only the launcher knows (the screen reads no credentials), so the
    /// default suggests everything.
    fn already_done(&self, _command: &str) -> bool {
        false
    }
}

/// What the launcher has to say about *this launch*, the moment the screen opens.
///
/// Not a fact in the session log and not an answer the host can be asked: these
/// are known before either exists. What reaches a person this way today is a
/// configuration file that did not parse, a `resume` whose session lives in
/// another project and so quietly moved the working directory (and with it that
/// project's hooks and MCP servers), and a session that was forked because the
/// one asked for was busy.
///
/// **stderr is not an answer.** Entering the alternate screen wipes whatever was
/// written before it, so a launcher that prints one of these and then opens a
/// full-screen UI has said nothing at all.
///
/// Said **once per launch**, unlike the welcome block above it, which every
/// session gets: these are not about the session, they are about how this
/// process started.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OpeningNotices {
    /// One block each, under the welcome — said once it is drawn, or without
    /// it when it does not come in time (`plugin::OPENING_NOTICE_WAIT`).
    pub notices: Vec<String>,
    /// One line at the foot of this launch's first welcome block, under the
    /// working directory and the model — a quiet aside that belongs with the
    /// block that says how the session starts (the first-launch keys hint),
    /// not a piece of news standing over it.
    pub welcome_note: Option<String>,
}

/// Told when [`OpeningNotices::welcome_note`] has actually been drawn.
///
/// The note is a one-time thing on the launcher's side (the first-launch keys
/// line records that it was shown), and only the screen knows when it was: it
/// waits for the agent to describe itself, and a welcome can stand down for a
/// session that already has history. A launcher that recorded it as shown when
/// the screen merely came up could spend it on a launch that never drew it.
pub trait WelcomeNoteSeen: Send + Sync + 'static {
    fn seen(&self);
}

/// What this build calls itself, as data rather than as constants.
///
/// A fork's whole visible identity is these few fields. The previous shape —
/// `let brand = "◆ AtomCode"` in the middle of the layout code and the art in a
/// `const` beside it — cost the one downstream that tried it a rewrite of the
/// mascot module, three width calculations that had the cell count baked in,
/// and a legend whitelist in a test. None of that is a decision about their
/// product; it is all this file refusing to be told.
///
/// So: a value, with a `Default` that is what this build ships, reached through
/// `BrandSvc` and set from the config tree (`crate::rows::BrandRow`). Nothing
/// below reads a brand constant, and the mascot's width comes from the art.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brand {
    /// The word in the welcome block's top-left, mark and all.
    pub name: String,
    /// What is shown beside the version, top-right.
    pub licence: String,
    /// The art, when there is any. `None` is a build with no mascot — not a
    /// blank one: the tips then have the whole width.
    pub mascot: Option<Mascot>,
}

impl Default for Brand {
    fn default() -> Self {
        Self {
            name: "◆ AtomCode".into(),
            licence: "MIT".into(),
            mascot: Some(Mascot::default()),
        }
    }
}

/// A mascot: rows of half-pixel cells, and the legend that colours them.
///
/// Each row is two characters per cell — the cell's **upper and lower**
/// half-pixels, drawn as `▀` with the foreground above and the background
/// below. A legend character the palette does not name is transparent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mascot {
    pub rows: Vec<String>,
    /// Legend character -> 256-colour index.
    pub palette: std::collections::BTreeMap<char, u8>,
}

impl Mascot {
    /// How many cells wide the art is — **from the art**, not from a constant
    /// beside it. The old `MASCOT_CELLS` had to be kept in step by hand with
    /// three width calculations, which is one of the things a fork had to
    /// rediscover the hard way.
    pub fn cells(&self) -> usize {
        self.rows
            .iter()
            .map(|row| row.chars().count() / 2)
            .max()
            .unwrap_or(0)
    }

    /// A cell's two pixels, as colours.
    fn cell(&self, row: &str, cell: usize) -> (Option<u8>, Option<u8>) {
        let chars: Vec<char> = row.chars().collect();
        let colour = |c: Option<&char>| c.and_then(|c| self.palette.get(c)).copied();
        (colour(chars.get(cell * 2)), colour(chars.get(cell * 2 + 1)))
    }
}

/// The pixel cat a terminal without pictures draws in place of `mascot.png`.
///
/// **It is coarse, and that is the art.** 9 x 4 cells is enough for two ears,
/// two eyes and a chin. A redraw at the picture's size, with its headphones and
/// jacket, shipped in v5.3.1 and was taken back: at this resolution the extra
/// detail reads worse, not better.
///
/// **The palette is literal on purpose.** I first wrote these as roles and it
/// produced a magenta cat that read as a bug — the reason is worth keeping:
/// `Role::Brand` resolves to xterm slot 13 *to mean "the brand"*, and this art
/// is not asking for a meaning, it is a picture of an orange cat. There is no
/// role in the vocabulary that means "orange", so the picture states its own
/// colours and the capability gate in `mascot` is what protects a terminal that
/// cannot show them.
impl Default for Mascot {
    fn default() -> Self {
        Self {
            rows: [
                "oooo.o.o.o.o.ooooo",
                "ooooooewekooewekoo",
                "ooooookokoookokooo",
                "..o.ooooooooooo...",
            ]
            .iter()
            .map(|row| (*row).to_string())
            .collect(),
            palette: [
                ('o', 202u8), // orange        #ff5f00
                ('e', 166),   // eyebrow       #d75f00
                ('w', 231),   // highlight     white
                ('k', 232),   // pupil         near-black
            ]
            .into_iter()
            .collect(),
        }
    }
}

impl Content for WelcomeBlock {
    fn kind(&self) -> &'static str {
        "welcome"
    }

    fn content_hash(&self) -> ContentHash {
        // Shape is not in the hash — same class as width. `Content` promises the
        // hash covers what the block *says* and never the bytes it renders, and
        // "did the cat get drawn" is rendered bytes.
        let branch = crate::git_branch::current(&self.cwd);
        let mut parts: Vec<&str> = vec!["welcome", self.version, &self.cwd, &self.heading];
        if let Some(branch) = branch.as_deref() {
            parts.push(branch);
        }
        if let Some(model) = &self.model {
            parts.push(model);
        }
        if let Some(note) = &self.note {
            parts.push(note);
        }
        for (command, about) in &self.tips {
            parts.push(command);
            parts.push(about);
        }
        let greeting = self.season.map(crate::festive::greeting);
        if let Some(greeting) = greeting.as_deref() {
            parts.push(greeting);
        }
        use crate::model_setup::SetupView;
        match &self.model_setup {
            Some(SetupView::Choose { second, expired }) => {
                if *expired {
                    parts.push("expired");
                }
                parts.push(if *second {
                    "setup-provider"
                } else {
                    "setup-login"
                });
            }
            Some(SetupView::Authorize { url, .. }) => {
                parts.push("setup-authorize");
                if let Some(url) = url {
                    parts.push(url);
                }
            }
            Some(SetupView::Completing) => parts.push("setup-completing"),
            Some(SetupView::Provider) => parts.push("setup-provider-form"),
            None => {}
        }
        hash_of(&parts)
    }

    /// It refuses to fold.
    ///
    /// Its whole point is "this is how the session started" — a one-line summary
    /// of that is the point folded away. The same reasoning as a loaded skill's.
    fn always_open(&self) -> bool {
        true
    }

    fn animate_opening(&self, ctx: &RenderCtx, elapsed: u64, lines: &mut [Line]) {
        let Some(season) = self.season else { return };
        // The banner is the section between the header and the mascot.
        // Repaint only its ornaments, never reflow tips or rebuild a login QR.
        let Some(banner) = lines.split_mut(|line| line.spans.is_empty()).nth(1) else {
            return;
        };
        let Some(first) = banner.first() else { return };
        let inset = first.spans[0].width();
        let width = first.width() - inset;
        let (phase, _) = crate::festive::welcome_frame(season, elapsed);
        let art = crate::festive::rows(season, width, (&ctx.caps).into(), Some(phase));
        if art.len() > 1 && art.len() == banner.len() {
            for (row, frame) in banner.iter_mut().zip(art) {
                row.spans.truncate(1);
                row.spans.extend(frame.spans);
            }
        }
    }

    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width as usize;
        // Nothing fits inside the padding, so there is no block — not a block of
        // blank rows. A zero-row block still occupies a slot and `blank_between`
        // would leave a blank row for it, so the screen would gain a stray line.
        if w <= PAD * 2 {
            return Vec::new();
        }
        let content_w = w - PAD * 2;
        let pad = " ".repeat(PAD);

        // ---- The left column: the mascot, then the two bullets ----
        let mut left: Vec<Line> = mascot(ctx, content_w, self.brand.mascot.as_ref());

        // cwd and model are rendered BELOW the whole block, never zipped into the
        // left column beside the tips. Tuix learned this: when the tips are taller
        // than the mascot the spare rows landed on these two, and the screen read
        // `∙ proj` and `set a goal…` on one line.
        let mut below: Vec<Line> = Vec::new();
        let bullet = ctx.caps.g(Glyph::Bullet);
        for (index, text) in std::iter::once(Some(self.cwd.as_str()))
            .chain(std::iter::once(self.model.as_deref()))
            .flatten()
            .enumerate()
        {
            below.extend(wrapped(
                text,
                content_w as u16,
                Style::default(),
                &format!("{bullet} "),
            ));
            if index == 0 {
                if let Some(branch) = crate::git_branch::current(&self.cwd) {
                    let suffix = format!(" [{branch}]");
                    let fits = below.last().is_some_and(|line| {
                        let used: usize = line
                            .spans
                            .iter()
                            .map(|span| width::str_width(&span.text))
                            .sum();
                        used + width::str_width(&suffix) <= content_w
                    });
                    if fits {
                        below
                            .last_mut()
                            .unwrap()
                            .spans
                            .push(Span::styled(suffix, theme::fg(Role::Brand)));
                    } else {
                        below.extend(wrapped(
                            &format!("[{branch}]"),
                            content_w as u16,
                            theme::fg(Role::Brand),
                            "  ",
                        ));
                    }
                }
            }
        }
        let facts_end = below.len();
        // Under them, dim and without a bullet: an aside about the screen, not
        // a fact about the session.
        // Separate the asides from the session facts with one blank row.
        if let Some(note) = self.note.as_deref().filter(|n| !n.trim().is_empty()) {
            below.push(Line::default());
            for line in note.lines().filter(|line| !line.trim().is_empty()) {
                below.extend(wrapped(line, content_w as u16, muted(), ""));
            }
        }

        // ---- The right column: a heading and the tips ----
        let image_mascot = uses_image_mascot(ctx, content_w, self.brand.mascot.as_ref());
        // Preserve the pixel layout's three random tips plus optional login.
        let limit = if image_mascot {
            5
        } else {
            3 + usize::from(self.tips.first().is_some_and(|(name, _)| name == "/login"))
        };
        let tips = &self.tips[..self.tips.len().min(limit)];
        let mut right: Vec<Line> = Vec::new();
        if !tips.is_empty() {
            right.push(Line::styled(
                width::take_width(&self.heading, content_w),
                muted(),
            ));
            if image_mascot {
                right.push(Line::empty());
            }
            let command_w = tips
                .iter()
                .map(|(command, _)| width::str_width(command))
                .max()
                .unwrap_or(0);
            for (command, about) in tips {
                // The columns line up on the widest command, but never at the cost
                // of the row: command, gap and description together are clipped to
                // `content_w`. A tip that does not fit is cut, never drawn past the
                // edge. (The two-column test above already refuses to place these
                // beside the mascot when they would not fit there.)
                let command = width::take_width(command, content_w);
                let command_w_here = width::str_width(&command);
                let remaining = content_w.saturating_sub(command_w_here);
                let want_gap = command_w.saturating_sub(command_w_here) + 2;
                let gap = want_gap.min(remaining);
                let room = remaining - gap;

                let mut spans = vec![
                    Span::styled(command, Style::new().fg(Color::role(Role::Accent)).bold()),
                    Span::raw(" ".repeat(gap)),
                ];
                // No span at all when nothing of the description fits: an empty
                // styled span is a style with no text, which the encoder would
                // still have to look at.
                if room > 0 {
                    spans.push(Span::styled(width::take_width(about, room), muted()));
                }
                right.push(Line::from_spans(spans));
            }
        }

        // ---- Two columns only when the widest tip actually fits ----
        //
        // Tuix's criterion, and its reason: tip rows are not truncated, so two
        // columns that do not fit get hard-wrapped by the terminal and the
        // alignment of the column breaks. It used a fixed underestimate once and
        // that is precisely what happened on a narrow terminal.
        let gap = 4usize;
        let left_w = if left.is_empty() {
            PAD
        } else {
            // From the art, so a fork's taller or wider mascot lines the tips
            // up beside it without touching this calculation.
            if uses_image_mascot(ctx, content_w, self.brand.mascot.as_ref()) {
                PAD + crate::terminal_image::MASCOT_WIDTH as usize
            } else {
                PAD + self.brand.mascot.as_ref().map_or(0, Mascot::cells)
            }
        };
        let tips_col = left_w + gap;
        let tips_w = right.iter().map(Line::width).max().unwrap_or(0);
        let two_columns = !left.is_empty() && !right.is_empty() && content_w >= tips_col + tips_w;

        let mut rows: Vec<Line> = Vec::new();

        // ---- The header: brand on the left, version · licence on the right ----
        //
        // Clipped to `content_w`, and that clipping is not decoration: a rect
        // narrower than the two strings would otherwise be drawn past its own
        // edge, which the frame's containment check catches per block but a reader
        // sees as a row running into its neighbour.
        let right_txt = format!("v{}  {}", self.version, self.brand.licence);
        let brand = self.brand.name.as_str();
        let brand_w = width::str_width(brand);
        let right_w = width::str_width(&right_txt);
        let brand_style = Style::new().fg(Color::role(Role::Brand));
        // Keep the header aligned with the tips even on a wide terminal.
        let body_w = if two_columns {
            tips_col - PAD + tips_w
        } else {
            (left_w - PAD).max(tips_w)
        };
        let group_w = if self.season.is_some() {
            body_w.max(brand_w + right_w + 4).max(44).min(content_w)
        } else {
            content_w
        };
        if group_w > brand_w + right_w {
            let fill = group_w - brand_w - right_w;
            rows.push(Line::from_spans(vec![
                Span::raw(pad.clone()),
                Span::styled(brand.to_string(), brand_style),
                Span::raw(" ".repeat(fill)),
                Span::styled(right_txt, muted()),
            ]));
        } else {
            // Too narrow for both on one row: two rows beat a truncated line, and
            // beat the two colliding. Each is still clipped to what there is.
            rows.push(Line::from_spans(vec![
                Span::raw(pad.clone()),
                Span::styled(width::take_width(brand, content_w), brand_style),
            ]));
            rows.push(Line::styled(
                format!("{pad}{}", width::take_width(&right_txt, content_w)),
                muted(),
            ));
        }
        rows.push(Line::empty());

        if let Some(season) = self.season {
            centre_welcome(&mut rows, w, group_w, PAD);
            // Let the centred banner use the full inner width independently
            // of the mascot and tips. The artwork fits up to three pairs.
            let art = crate::festive::rows(season, content_w, (&ctx.caps).into(), None);
            if let Some(first) = art.first() {
                let inset = w.saturating_sub(first.width()) / 2;
                for mut line in art {
                    line.spans
                        .insert(0, Span::raw(" ".repeat(inset)).decoration());
                    rows.push(line);
                }
                rows.push(Line::empty());
            }
        }

        let body_start = rows.len();
        if two_columns {
            for i in 0..left.len().max(right.len()) {
                let mut line = left.get(i).cloned().unwrap_or_else(Line::empty);
                let have = line.width();
                if have < tips_col {
                    line.push(Span::raw(" ".repeat(tips_col - have)));
                }
                if let Some(row) = right.get(i) {
                    for span in &row.spans {
                        line.push(span.clone());
                    }
                }
                rows.push(line);
            }
        } else {
            rows.append(&mut left);
            for row in right {
                let mut line = Line::from_spans(vec![Span::raw(pad.clone())]);
                for span in &row.spans {
                    line.push(span.clone());
                }
                rows.push(line);
            }
        }
        if self.season.is_some() {
            centre_welcome(&mut rows[body_start..], w, body_w, PAD);
            let (facts, notes) = below.split_at_mut(facts_end);
            centre_welcome(facts, w, group_w, 0);
            centre_welcome(notes, w, group_w, 0);
        }
        rows.append(&mut below);
        let setup_start = rows.len();
        use crate::model_setup::SetupView;
        if let Some(setup) = self.model_setup.as_ref() {
            // Keep instructions readable without narrowing the QR and URL below.
            let content_w = if self.season.is_some() {
                content_w.min(76)
            } else {
                content_w
            };
            rows.push(Line::empty());
            let heading = if matches!(setup, SetupView::Provider) {
                Msg::ModelSetupProvider
            } else if matches!(setup, SetupView::Authorize { .. } | SetupView::Completing) {
                Msg::ModelSetupLogin
            } else if matches!(setup, SetupView::Choose { expired: true, .. }) {
                Msg::RecoveryTitle
            } else {
                Msg::ModelSetupTitle
            };
            rows.extend(wrapped(&t(heading), content_w as u16, muted(), &pad));
            match setup {
                SetupView::Choose {
                    second: selected,
                    expired,
                } => {
                    for (second, label, about) in [
                        (
                            false,
                            if *expired {
                                Msg::RecoveryLogin
                            } else {
                                Msg::ModelSetupLogin
                            },
                            Msg::ModelSetupLoginAbout,
                        ),
                        (
                            true,
                            if *expired {
                                Msg::RecoveryProvider
                            } else {
                                Msg::ModelSetupProvider
                            },
                            Msg::ModelSetupProviderAbout,
                        ),
                    ] {
                        rows.push(Line::empty());
                        let active = second == *selected;
                        let marker = if active {
                            ctx.caps.g(Glyph::Prompt)
                        } else {
                            " "
                        };
                        let prefix = format!("{pad}{marker} {}. ", if second { 2 } else { 1 });
                        let style = if active {
                            theme::fg(Role::Accent).bold()
                        } else {
                            Style::default()
                        };
                        rows.extend(wrapped(&t(label), content_w as u16, style, &prefix));
                        if *expired {
                            continue;
                        }
                        rows.extend(wrapped(
                            &t(about),
                            content_w as u16,
                            muted(),
                            &format!("{pad}     "),
                        ));
                    }
                    rows.push(Line::empty());
                    rows.extend(wrapped(
                        &t(Msg::ModelSetupKeys),
                        content_w as u16,
                        muted(),
                        &pad,
                    ));
                }
                SetupView::Authorize { .. } => {
                    rows.push(Line::empty());
                    rows.extend(wrapped(
                        &t(Msg::ModelSetupWaiting),
                        content_w as u16,
                        Style::default(),
                        &pad,
                    ));
                }
                SetupView::Provider => {
                    rows.push(Line::empty());
                    rows.extend(wrapped(
                        &t(Msg::ModelSetupProviderAbout),
                        content_w as u16,
                        muted(),
                        &pad,
                    ));
                }
                SetupView::Completing => {
                    rows.push(Line::empty());
                    rows.extend(wrapped(
                        &t(Msg::ModelSetupCompleting),
                        content_w as u16,
                        muted(),
                        &pad,
                    ));
                }
            }
        }
        if let Some(SetupView::Authorize { url, screen_rows }) = &self.model_setup {
            let cancel = wrapped(
                &t(if url.is_some() {
                    Msg::LoginLinkKeys
                } else {
                    Msg::LoginCancelKey
                }),
                content_w as u16,
                muted(),
                &pad,
            );
            if let Some(url) = url {
                rows.push(Line::empty());
                let url_rows = crate::markdown::wrap_spans(
                    &[Span::linked(
                        url,
                        theme::fg(Role::Accent).underline(),
                        url.as_str(),
                    )],
                    content_w as u16,
                    &pad,
                    muted(),
                );
                let qr_rows = crate::qr::CodeBlock::new(url).map_or_else(Vec::new, |qr| {
                    qr.lines(&RenderCtx {
                        width: content_w as u16,
                        ..*ctx
                    })
                });
                let scan = wrapped(&t(Msg::ScanOrOpen), content_w as u16, muted(), &pad);
                // Include the gap before the cancel hint and the trailing blank.
                let with_code =
                    rows.len() + scan.len() + qr_rows.len() + url_rows.len() + cancel.len() + 2;
                if !qr_rows.is_empty() && with_code <= usize::from(*screen_rows) {
                    rows.extend(scan);
                    rows.extend(qr_rows);
                } else {
                    rows.extend(wrapped(
                        &t(Msg::ModelSetupOpenLink),
                        content_w as u16,
                        muted(),
                        &pad,
                    ));
                }
                rows.extend(url_rows);
            }
            rows.push(Line::empty());
            rows.extend(cancel);
        }

        if self.season.is_some() {
            centre_welcome(&mut rows[setup_start..], w, group_w, PAD);
        }

        // A trailing blank, so whatever arrives next (a connection notice, an
        // upgrade hint) does not butt against the last row. Tuix keeps one too.
        rows.push(Line::empty());

        // Nothing fit: no block at all, rather than a block of blank rows. A
        // zero-row block still occupies a slot and `blank_between` would leave a
        // blank row for it, so the screen would gain a stray empty line.
        if rows.iter().all(|line| line.plain().trim().is_empty()) {
            return Vec::new();
        }
        rows
    }
}

/// Keep a section's internal columns intact. An unusually long path or
/// notice can use extra room without moving the banner or clipping text.
fn centre_welcome(rows: &mut [Line], width: usize, group: usize, existing_pad: usize) {
    let widest = rows
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .saturating_sub(existing_pad);
    let shift = (width.saturating_sub(group.max(widest)) / 2).saturating_sub(existing_pad);
    if shift == 0 {
        return;
    }
    for row in rows {
        if row.spans.is_empty() {
            continue;
        }
        row.spans
            .insert(0, Span::raw(" ".repeat(shift)).decoration());
        if let Some(image) = &mut row.image {
            image.rect.x += shift as u16;
        }
    }
}

/// How far the block is set in from the rect it was given.
const PAD: usize = 2;

fn uses_image_mascot(ctx: &RenderCtx, content_w: usize, art: Option<&Mascot>) -> bool {
    crate::terminal_image::supported(ctx.caps.graphics)
        && content_w >= crate::terminal_image::MASCOT_WIDTH as usize
        && art.is_some_and(|art| *art == Mascot::default())
}

/// The mascot, as cells of two vertical pixels each.
///
/// **With `cell_background`** the two pixels are the cell's foreground and
/// background, which is what makes the cat recognisable: `▀` for a cell with an
/// upper pixel only, `▀` (fg upper, bg lower) for both, `▄` for a lower pixel
/// only, blank for neither — tuix's `mascot_cell`, unchanged.
///
/// **Without it** the gate below refuses to draw at all, and that is tuix's
/// behaviour rather than a degradation this code invented. Its condition is
/// `colors && unicode_symbols && (modern_emulator || jediterm)`, and the comment
/// next to it says why: on a terminal that drops backgrounds the art **fragments**.
/// A version of this that "coped" by filling both pixels with the upper colour
/// drew a solid orange rectangle for weeks and looked like a loading placeholder.
///
/// This screen uses `colors != None`, Unicode/basic glyph support, and the
/// `cell_background` capability, including xterm declarations over SSH.
///
/// Cut to `content_w`, like every other row: art wider than the rect it was given
/// is a row running into its neighbour.

fn mascot(ctx: &RenderCtx, content_w: usize, art: Option<&Mascot>) -> Vec<Line> {
    let Some(art) = art else {
        return Vec::new();
    };
    if uses_image_mascot(ctx, content_w, Some(art)) {
        let mut rows =
            vec![
                Line::raw(" ".repeat(PAD + crate::terminal_image::MASCOT_WIDTH as usize));
                crate::terminal_image::MASCOT_HEIGHT as usize
            ];
        rows[0].image = Some(crate::terminal_image::Image {
            rect: crate::frame::Rect::new(
                PAD as u16,
                0,
                crate::terminal_image::MASCOT_WIDTH,
                crate::terminal_image::MASCOT_HEIGHT,
            ),
            png: crate::terminal_image::Png::Static(crate::terminal_image::MASCOT_PNG),
        });
        return rows;
    }
    // `▀` and `▄` are all the art is made of, and a basic console font has
    // both ([`crate::caps::console_safe`]).
    let drawable = ctx.caps.colors != crate::caps::Colors::None
        && (ctx.caps.unicode || ctx.caps.basic_glyphs)
        && ctx.caps.cell_background;
    if !drawable {
        return Vec::new();
    }
    // The art needs PAD plus its own width. Showing a sliced cat is worse than
    // showing none, and the caller's width is the one thing that decides.
    let cells = art.cells();
    if cells == 0 || content_w < cells {
        return Vec::new();
    }
    let lower_only = ctx.caps.basic_glyphs && !ctx.caps.unicode;
    art.rows
        .iter()
        .map(|row| {
            let mut spans: Vec<Span> = vec![Span::raw(" ".repeat(PAD))];
            let mut run = String::new();
            let mut run_style = Style::new();
            for cell in 0..cells {
                let (top, bottom) = art.cell(row, cell);
                // tuix's `mascot_cell`, decision for decision. `▄` where the TOP
                // pixel is the transparent one, so the ears' empty half does not
                // paint a default-foreground bar across them — the bug that line
                // exists to prevent.
                //
                // A basic console font has `▄` but not `▀` (GBK stops at U+2581),
                // so there every cell is `▄`: the lower pixel in the foreground,
                // the upper in the background — and an upper pixel over a
                // transparent one has the ground itself as its foreground.
                let (glyph, style) = match (top, bottom, lower_only) {
                    (None, None, _) => (" ", Style::new()),
                    (None, Some(b), _) => ("\u{2584}", ink(b)),
                    (Some(t), None, false) => ("\u{2580}", ink(t)),
                    (Some(t), Some(b), false) => ("\u{2580}", ink(t).bg(Color::picture(b))),
                    (Some(t), None, true) => (
                        "\u{2584}",
                        Style::new().fg(Color::Ground).bg(Color::picture(t)),
                    ),
                    (Some(t), Some(b), true) => ("\u{2584}", ink(b).bg(Color::picture(t))),
                };
                if style == run_style {
                    run.push_str(glyph);
                } else {
                    if !run.is_empty() {
                        spans.push(Span::styled(std::mem::take(&mut run), run_style));
                    }
                    run.push_str(glyph);
                    run_style = style;
                }
            }
            if !run.is_empty() {
                spans.push(Span::styled(run, run_style));
            }
            Line::from_spans(spans)
        })
        .collect()
}

/// `▀`'s foreground: one of the art's own 256-index colours.
///
/// [`Color::Picture`], not `Color::Ansi`: the index is *the picture's*, and the
/// encoder — which is the only part of this that knows what the terminal can show
/// — resolves it. Same promise [`Color::Role`] keeps for the scheme's colours.
fn ink(index: u8) -> Style {
    Style::new().fg(Color::picture(index))
}

/// Where a turn the person was away from stands, and what is next — the
/// `※ recap:` line under it ([`crate::host::Host::show_recap`]).
///
/// The screen's alone: written by no fact, so it is not in the log, a resumed
/// session does not show it, and the model never reads it.
#[derive(Debug)]
pub struct RecapBlock(pub String);

impl Content for RecapBlock {
    fn kind(&self) -> &'static str {
        "recap"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["recap", &self.0])
    }
    fn always_open(&self) -> bool {
        true
    }
    /// The mark and the word, then the recap, all in the receded ink a turn's
    /// figures take — something to read on the way back in, not news.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let label = format!("{} ", t(Msg::RecapLabel));
        wrapped(&self.0, ctx.width, muted(), &label)
    }
}

impl Content for UserSaid {
    fn reading_text(&self, _ctx: &RenderCtx) -> String {
        self.text.clone()
    }

    fn kind(&self) -> &'static str {
        "user"
    }
    fn said_at(&self) -> u64 {
        self.at_ms
    }
    fn prompt_header(&self, width: u16) -> Option<Line> {
        let (_, said) = crate::shell::split_context(&self.text);
        let mut chars = said.chars();
        let prefix: String = chars.by_ref().take(512).collect();
        let omitted = chars.next().is_some();
        let clean = crate::text::for_buffer(&prefix);
        let mut text = flatten(&clean);
        if text.is_empty() {
            return None;
        }
        if omitted {
            text.push('…');
        }
        let room = (width as usize).saturating_sub(2);
        let text = clip(&text, room);
        user_bar(&text, width).into_iter().next()
    }

    fn content_hash(&self) -> ContentHash {
        hash_of(&["user", &self.text])
    }
    /// The pictures this message carries, so a click on it can reopen one. A
    /// user line is the only block a `[Image #N]` marker ever lands in.
    fn image_markers(&self) -> Vec<usize> {
        crate::attach::markers_in(&self.text)
    }
    /// A full-width bar, the way `atomcode-tuix` echoes what you typed.
    ///
    /// The background is the point: in a screen of assistant prose and tool
    /// output, the bar is where you scan to find "what did I ask". A chevron
    /// alone gets lost among the `●` and `⎿` markers around it.
    ///
    /// Spacing around it is not decided here: a block draws its own content and
    /// nothing else, and the blank row under the bar belongs to the seam between
    /// two blocks — see `host::blank_between`, which is the one place that
    /// decides it for both the painter and the scroll.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let (ran, said) = crate::shell::split_context(&self.text);
        let mut rows = user_bar(said, ctx.width);
        if !ran.is_empty() && ctx.width > 0 {
            rows.push(Line::default());
            rows.extend(wrapped(
                &t(Msg::ShellContextHeading),
                ctx.width,
                muted(),
                "  ",
            ));
            for command in ran {
                rows.extend(wrapped(&command, ctx.width, muted(), "  ! "));
            }
        }
        rows
    }
}

/// A line the person typed, as a full-width bar: `mark` on the first row,
/// `text` after it in `style`, the rest of the width filled with the bar.
/// `mark_style` colours the mark; `None` leaves it as quiet as the indent.
fn input_bar(text: &str, w: u16, mark: &str, mark_style: Option<Style>, style: Style) -> Vec<Line> {
    // Roles, not colours. This used to name `Theme::Dark` outright, which
    // is how the whole transcript stayed dark on a light screen: a module
    // that can resolve is a module that can resolve wrongly.
    let bar = crate::theme::bg(crate::theme::Role::PanelBg)
        .under(crate::theme::fg(crate::theme::Role::PanelFg));
    wrapped(text, w, style, mark)
        .into_iter()
        .enumerate()
        .map(|(row, line)| {
            let pad = (w as usize).saturating_sub(line.width());
            let mut spans: Vec<Span> = line
                .spans
                .into_iter()
                .enumerate()
                .map(|(i, sp)| {
                    let own = match mark_style {
                        Some(mark) if row == 0 && i == 0 => mark,
                        _ => sp.style,
                    };
                    Span::styled(sp.text, own.under(bar))
                })
                .collect();
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), bar));
            }
            Line::from_spans(spans)
        })
        .collect()
}

fn user_bar(text: &str, width: u16) -> Vec<Line> {
    let mut rows = input_bar(
        text,
        width,
        &format!("{} ", Caps::default().g(Glyph::Prompt)),
        None,
        user(),
    );
    for row in &mut rows {
        // The wrapper keeps its prompt/continuation indent in its own span.
        // Only that span is decoration; literal chevrons and indentation in
        // the person's message remain copyable.
        if let Some(prefix) = row.spans.first_mut() {
            *prefix = prefix.clone().decoration();
        }
    }
    rows
}

/// A `!` command the person ran here, echoed as Claude Code echoes one: the
/// same bar as anything typed, but opened by `!` in the product's colour — the
/// colour the input box turned while it was being typed — instead of `❯`, and
/// the command after it in the terminal's own ink. It is not something said to
/// the agent, and the line says so before anyone reads the words.
#[derive(Debug)]
pub struct ShellSaid(pub String);

impl Content for ShellSaid {
    fn kind(&self) -> &'static str {
        "shell"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["shell", &self.0])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        input_bar(
            &self.0,
            ctx.width,
            "! ",
            Some(Style::new().fg(Color::role(Role::Brand)).bold()),
            Style::new(),
        )
    }
}

/// The VL (vision) caption of a picture a text-only model was asked about.
///
/// A text-only model "sees" a pasted picture only as the block of text a VL
/// helper recognised, which the runtime folds into the user message so the model
/// reads it (`[图片内容（由 X 识别）]\n…`). Shown in full that recognition buries the
/// conversation, so the transcript pulls it out into this block: folded by
/// default to one line (`● VL 识别图片成功，返回 N chars  model`) and opened on a
/// click, the way a finished tool call folds. The words are the VL helper's, not
/// the person's, so they are drawn muted.
#[derive(Debug)]
pub struct VlCaptionBlock {
    pub model: String,
    pub text: String,
}

impl VlCaptionBlock {
    /// The one-line stand-in: the fold dot, the localized "recognised, N chars"
    /// line, and the model named. The dot carries the outcome — green for a
    /// good recognition, the way a finished tool call's `●` does — while the
    /// detail stays muted. The message itself carries no mark of its own, which
    /// is why there is none to take off here.
    fn head_line(&self, ctx: &RenderCtx) -> Line {
        let n = self.text.chars().count();
        let body = pt(PMsg::VisionPreprocessSuccess { char_count: n });
        let mark = ctx.caps.g(Glyph::ToolMark);
        // The model in the terminal's own foreground, like the `点击展开` after
        // it: which model read the picture is the part worth reading; the
        // "recognised, N chars" before it stays muted.
        let body = format!(" {body}");
        let model = format!("  {}", self.model);
        Line::from_spans(vec![
            Span::styled(mark.to_string(), ok()),
            Span::styled(body, muted()),
            Span::styled(model, Style::new()),
        ])
        .truncate(ctx.width as usize)
    }
}

impl Content for VlCaptionBlock {
    fn kind(&self) -> &'static str {
        "vl_caption"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["vl_caption", &self.model, &self.text])
    }
    /// Open: the head line, then the recognised text, muted and indented.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut out = vec![self.head_line(ctx)];
        out.extend(wrapped(&self.text, ctx.width, muted(), "  "));
        out
    }
    /// Folded: the head line with a `点击展开` tail in the terminal's own
    /// foreground, so a reader who does not know the row opens finds out it does
    /// (see [`tail_ink`]).
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let mut line = self.head_line(ctx);
        let hint = format!("  {}", pt(PMsg::LidExpandHint));
        if line.width() + width::str_width(&hint) <= ctx.width as usize {
            line.spans.push(Span::styled(hint, tail_ink()));
        }
        line
    }
}

/// Split a user message into what the person typed and the VL caption the
/// runtime folded in, when there is one. `None` for an ordinary message.
///
/// Moved beside the sentence it parses ([`atomcode_i18n::product`]): a host
/// translating a stored prompt needs it, and a host should not have to depend
/// on a front end's content module for it. Re-exported here so screen call
/// sites keep the name they already use.
pub use atomcode_i18n::product::split_vl_caption;

/// What the model said. Grows while the block is live.
#[derive(Debug, Default)]
pub struct ModelSaid(pub String);

impl ModelSaid {
    pub(crate) fn display_text(&self) -> &str {
        answer_text(&self.0)
    }
}

/// Remove only outer blank lines, preserving indentation and Markdown spaces.
fn answer_text(raw: &str) -> &str {
    let mut offset = 0;
    let mut start = None;
    let mut end = 0;
    for line in raw.split_inclusive('\n') {
        if !line.trim().is_empty() {
            start.get_or_insert(offset);
            end = offset + line.trim_end_matches(['\r', '\n']).len();
        }
        offset += line.len();
    }
    start.and_then(|start| raw.get(start..end)).unwrap_or("")
}

impl Content for ModelSaid {
    fn reading_text(&self, _ctx: &RenderCtx) -> String {
        self.0.clone()
    }

    fn kind(&self) -> &'static str {
        "assistant"
    }
    fn content_hash(&self) -> ContentHash {
        // Over the source, not the rendering: the same answer at a different
        // width, or with code folded, is the same thing said.
        hash_of(&["assistant", &self.0])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        let text = self.display_text();
        if text.is_empty() {
            Vec::new()
        } else {
            crate::markdown::render(text, w, Style::new())
        }
    }
    fn growing_raw(&self) -> Option<&str> {
        (!self.0.is_empty()).then_some(&self.0)
    }
    fn growing_text(&self) -> Option<&str> {
        let text = self.display_text();
        (!text.is_empty()).then_some(text)
    }
    fn append(&mut self, delta: &str) -> bool {
        self.0.push_str(delta);
        true
    }
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width;
        let first = self
            .0
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default();
        Line::styled(width::take_width(first, w as usize), muted())
    }
}

/// An ambiguous continuation on the visible channel. Keep its original Markdown
/// accessible independently of the switch for actual reasoning.
#[derive(Debug)]
pub(crate) struct ProcessNote(pub ModelSaid);

impl ProcessNote {
    pub(crate) const KIND: &'static str = "process_note";

    fn lid(&self, ctx: &RenderCtx, hint: PMsg) -> Line {
        let label = format!("{} {}", ctx.caps.g(Glyph::Gutter), t(Msg::ProcessNote));
        let mut line = Line::styled(label, lid_ink()).truncate(ctx.width as usize);
        let hint = format!("  {}", pt(hint));
        if line.width() + width::str_width(&hint) <= ctx.width as usize {
            line.push(Span::styled(hint, lid_ink()));
        }
        line
    }
}

impl Content for ProcessNote {
    fn kind(&self) -> &'static str {
        Self::KIND
    }

    fn content_hash(&self) -> ContentHash {
        self.0.content_hash()
    }

    fn append(&mut self, delta: &str) -> bool {
        self.0.append(delta)
    }

    fn reading_text(&self, ctx: &RenderCtx) -> String {
        self.0.reading_text(ctx)
    }

    fn summary(&self, ctx: &RenderCtx) -> Line {
        self.lid(ctx, PMsg::LidExpandHint)
    }

    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut rows = vec![self.lid(ctx, PMsg::LidCollapseHint)];
        rows.extend(self.0.lines(ctx));
        rows
    }
}

/// The model's reasoning channel. Folded by default — a presentation choice,
/// not missing content: expanding is always available and does not change the
/// hash.
#[derive(Debug, Default)]
pub struct ModelThought(pub String);

impl Content for ModelThought {
    fn kind(&self) -> &'static str {
        "reasoning"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["reasoning", &self.0])
    }
    fn append(&mut self, delta: &str) -> bool {
        self.0.push_str(delta);
        true
    }
    /// Open, the lid stays on top: `⎿ thought, N lines  点击收起`, then the
    /// thought. The lid is how the thought was opened and it is still the thing
    /// to click to put the body away — so it says what a click does in *both*
    /// states, and the whole row is drawn in [`lid_ink`] (see
    /// [`ModelThought::lid`]). The body below is drawn in `faint()`: the handle
    /// is brighter, the content recedes.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        let mut lid = self.lid(ctx);
        let tail = format!("  {}", pt(PMsg::LidCollapseHint));
        if lid.width() + width::str_width(&tail) <= w as usize {
            lid.spans.push(Span::styled(tail, lid_ink()));
        }
        let mut out = vec![lid];
        out.extend(wrapped(&self.0, w, faint(), " "));
        out
    }
    /// Folded, this one row is all there is — so it says that it opens. The same
    /// tail the VL caption and the injected block end with, for the same reason:
    /// a lid with no identity of its own has to announce itself. A tool call's
    /// does not — `● ReadFile(a.rs)` is already a thing to point at (the call,
    /// 2026-09-30).
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let mut line = self.lid(ctx);
        let tail = format!("  {}", pt(PMsg::LidExpandHint));
        if line.width() + width::str_width(&tail) <= ctx.width as usize {
            line.spans.push(Span::styled(tail, lid_ink()));
        }
        line
    }
}

impl ModelThought {
    /// The lid itself: `⎿ thought, N lines`. Folded it is the whole block; open
    /// it is the row the body hangs under.
    ///
    /// Drawn in [`lid_ink`] — not the terminal's own foreground — because the
    /// whole row is the handle: on a scheme whose prose is dim, the terminal's
    /// ink *is* dim, and the handle would recede along with the body it is
    /// supposed to stand out from. That leaves the thought beneath it as the
    /// only `muted()` part of the block, which is the right way round.
    fn lid(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width;
        let n = self.0.lines().count().max(1);
        Line::styled(
            width::take_width(
                &t(Msg::ThoughtLines {
                    gutter: Caps::default().g(Glyph::Gutter),
                    n,
                }),
                w as usize,
            ),
            lid_ink(),
        )
    }
}

/// How a tool call ended. `Pending` is what a block carries while it is live.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pending,
    Ok(String),
    Failed(String),
    /// The turn ended before the result arrived. Distinct from a failure: the
    /// tool may well have succeeded, we simply never heard.
    Interrupted,
}

/// The column a tool call's result hangs in from the left edge of the stream.
///
/// The `●` opens a call at the margin and what came back hangs under it, two
/// cells in — `● ReadFile(a.rs)` over `  ⎿ 20 行`. An answer is set in by the
/// same amount, and it reads this number rather than naming one of its own, so
/// that "the reply lines up with the work that produced it" is one fact instead
/// of two that happen to agree today. See `host::inset`.
pub(crate) const GUTTER: usize = 2;

/// How much of the command it is running a step shows, in rows and in cells of
/// each: a hint of what is going on, not a wall across the screen.
const RUNNING_ROWS: usize = 5;
const RUNNING_CELLS: usize = 72;

/// How much of a new file its row shows before a click, in lines: enough to see
/// what kind of file it is. The whole of it is what the click is for.
const WRITE_EXCERPT: usize = 10;

/// How much of an edit's diff, or of the list of files a replace touched.
const EDIT_EXCERPT: usize = 30;

/// How a command is getting on where its result alone does not say: one that
/// went to the background, or one that ran to its end and failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Running,
    /// Still running when its turn ended, which is the last this row hears.
    Left,
    Exited(i32),
    Killed,
}

impl From<PolledStatus> for Job {
    fn from(status: PolledStatus) -> Self {
        match status {
            PolledStatus::Running => Self::Running,
            PolledStatus::Exited(code) => Self::Exited(code),
            PolledStatus::Killed => Self::Killed,
        }
    }
}

/// One returned picture. Its bytes never become terminal text or attachment IDs.
#[derive(Debug)]
pub struct ToolImage {
    pub image: atomcode_kernel::message::ImageContent,
    pub ordinal: usize,
}

impl Content for ToolImage {
    fn kind(&self) -> &'static str {
        "tool_image"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "tool_image",
            &self.ordinal.to_string(),
            &self.image.media_type,
            &self.image.data,
        ])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mut line = Line::styled(
            format!("{}{} ", " ".repeat(GUTTER), ctx.caps.g(Glyph::Gutter)),
            muted(),
        );
        line.push(Span::styled(
            t(Msg::ToolImage {
                ordinal: self.ordinal,
            })
            .into_owned(),
            tool(),
        ));
        vec![line.truncate(ctx.width as usize)]
    }
    fn always_open(&self) -> bool {
        true
    }
    fn result_image(&self) -> Option<&atomcode_kernel::message::ImageContent> {
        Some(&self.image)
    }
}

/// A tool call and, once it lands, its result. One block, two facts.
#[derive(Clone, Debug)]
pub struct ToolCallBlock {
    pub call_id: String,
    pub name: String,
    pub args: String,
    pub outcome: Outcome,
    /// Where the session worked when the call was made, as its host answered —
    /// `None` when it had not yet. A shell row leaves out a `cd` into it (see
    /// [`crate::text::without_cd_into`]); without it, nothing is left out.
    /// Fixed at the call: a later `/cd` does not move where this one ran.
    pub dir: Option<String>,
    /// Latest live activity, never reconstructed from or written to the session log.
    pub progress: Option<String>,
    /// For how many seconds it has been running, once that is long enough for
    /// its command to be worth showing.
    pub waited: Option<u64>,
    /// The background command this call started, or asked after.
    pub job: Option<Job>,
    /// What it found out is on the row that started the job; see
    /// [`is_told_elsewhere`](Self::is_told_elsewhere).
    pub told: bool,
}

/// The job a `bash_poll` call asks after.
pub(crate) fn polled_job(name: &str, args: &str) -> Option<String> {
    (name == "bash_poll").then(|| named_job(args))?
}

/// The job a `bash_poll` or `bash_kill` call names.
fn named_job(args: &str) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(args).ok()?;
    let job = args.get("job_id")?.as_str()?;
    (!job.is_empty()).then(|| job.to_owned())
}

/// A display category, never a trust or approval decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToolActivity {
    Ordinary,
    Browser,
}

impl ToolCallBlock {
    pub(crate) fn activity(&self) -> ToolActivity {
        if self
            .name
            .strip_prefix("mcp__browser-use__")
            .is_some_and(|tool| !tool.is_empty())
        {
            ToolActivity::Browser
        } else {
            ToolActivity::Ordinary
        }
    }

    pub(crate) fn is_interrupted(&self) -> bool {
        matches!(self.outcome, Outcome::Interrupted) || self.job == Some(Job::Killed)
    }

    /// Only the exact no-output/running result emitted by bash_poll is noise.
    /// New output, terminal states, errors and pending calls remain independent.
    pub(crate) fn idle_poll_job(&self) -> Option<String> {
        if self.name != "bash_poll" {
            return None;
        }
        let Outcome::Ok(text) = &self.outcome else {
            return None;
        };
        let prefix = text.strip_suffix("status: running")?;
        if !prefix.is_empty() {
            let args: serde_json::Value = serde_json::from_str(&self.args).ok()?;
            let wait = args.get("wait_ms")?.as_u64()?;
            let notice = atomcode_capabilities::tools::bash::BashPollTool::wait_clamp_notice(wait)?;
            if prefix != notice {
                return None;
            }
        }
        polled_job(&self.name, &self.args)
    }

    /// Whether this call changed files, and so is drawn as the change.
    pub(crate) fn is_change(&self) -> bool {
        matches!(
            self.name.as_str(),
            "write_file" | "edit_file" | "search_replace"
        )
    }

    /// Whether this call changed files, whether or not it shows how.
    pub(crate) fn changes_files(&self) -> bool {
        self.is_change()
            || matches!(
                self.name.as_str(),
                "apply_patch" | "import_patch" | "parallel_edit_files"
            )
    }

    /// Whether this call loaded a skill. Which one it was changes how the rest
    /// of the work is done, so it is named rather than counted.
    pub(crate) fn loads_skill(&self) -> bool {
        self.name == "use_skill"
    }

    /// Whether another part of the screen already says everything this row
    /// would: the task panel for an update to the list, the row that started a
    /// background command for a look at how it is doing. A failed one is drawn —
    /// nothing else would say so.
    pub(crate) fn is_told_elsewhere(&self) -> bool {
        self.told || (self.is_todo() && matches!(self.outcome, Outcome::Pending | Outcome::Ok(_)))
    }

    /// The job this call has heard from: one it polled, or asked to stop.
    pub(crate) fn job_heard(&self) -> Option<String> {
        matches!(self.name.as_str(), "bash_poll" | "bash_kill").then(|| named_job(&self.args))?
    }

    /// A later look at the job this call started: its output, and how it is
    /// doing now. `false` when the look itself failed and has news of its own.
    ///
    /// Asking it to stop counts as one, whose news is only that it did.
    pub(crate) fn hear_from_job(&mut self, looked: &Self) -> bool {
        let Outcome::Ok(text) = &looked.outcome else {
            return false;
        };
        if looked.name == "bash_kill" {
            let status = stopped_status(text);
            self.job = status.map(Job::from).or(self.job);
            return status.is_some();
        }
        let Some((status, body)) = polled_status(text) else {
            return false;
        };
        self.job = Some(status.into());
        if let Outcome::Ok(so_far) = &mut self.outcome {
            // The receipt only says how to ask for what has now arrived.
            if started_job(so_far).is_some() && !body.trim().is_empty() {
                so_far.clear();
            }
            if started_job(so_far).is_none() {
                so_far.push_str(body);
            }
        }
        true
    }

    /// Only the editor's explicit no-match result is recoverable here. Permission,
    /// encoding, IO and ambiguous-match failures retain their ordinary display.
    pub(crate) fn edit_text_mismatch(&self) -> bool {
        self.name == "edit_file"
            && matches!(&self.outcome, Outcome::Failed(text)
                if text.starts_with("edit_file: old_string not found in ")
                    && text.contains("The file was NOT modified."))
    }

    /// What to say of a page that was fetched but had no text in it; `None` for
    /// every other call.
    ///
    /// Still a failure to the model, and the mark stays red. But it is ordinary
    /// on the web, the agent goes on to another source, and there is nothing for
    /// the person to do, so the words are not in the alarm colour. Blocked
    /// addresses, HTTP errors and network failures keep the ordinary display.
    pub(crate) fn unread_page(&self) -> Option<Msg<'static>> {
        let Outcome::Failed(text) = &self.outcome else {
            return None;
        };
        if self.name != "web_fetch"
            || !text.starts_with("web_fetch: page fetched but no readable text at ")
        {
            return None;
        }
        // The explanation is the second line; a page's own title comes after it.
        let needs_browser = text
            .lines()
            .nth(1)
            .is_some_and(|line| line.contains("JavaScript"));
        Some(if needs_browser {
            Msg::WebPageNeedsBrowser
        } else {
            Msg::WebPageUnreadable
        })
    }

    /// The mark a step opens with: a dot, whose colour is how it went — grey
    /// while nobody knows, green when it worked, red when it failed. White is
    /// the mark of what the model says. A grey tick for the ones that worked
    /// was tried (2026-12-27) and left a reader checking the shape of a small
    /// glyph to learn whether anything had gone wrong. A failure also says so in
    /// words, for a terminal without colour.
    fn mark(&self, caps: &ShapeCaps) -> (&'static str, Style) {
        if self.is_running() {
            (caps.g(Glyph::ToolMark), muted())
        } else if self.is_failed() {
            (caps.g(Glyph::ToolMark), bad())
        } else if self.is_interrupted() {
            (caps.g(Glyph::Interrupted), muted())
        } else if self.job == Some(Job::Left) {
            (caps.g(Glyph::ToolMark), muted())
        } else {
            (caps.g(Glyph::ToolMark), ok())
        }
    }

    /// The colour the call's name is drawn in.
    ///
    /// The terminal's own foreground throughout — running or finished. It sits in
    /// a line that already has a marker, so the marker says the
    /// state and the name needs no second colour. Running work is NOT painted the
    /// warning yellow: a call in flight is not a warning, and yellow read as one.
    /// "In flight" is stated by the live line below and the `●` marker here.
    fn name_style(&self) -> Style {
        tool()
    }

    /// The colour a folded call's words are drawn in.
    ///
    /// Grey once it is done, so that what the model *says* is the bright thing
    /// on the screen and the steps under it recede (2026-12-27, the user's
    /// call; the reason used to stay in the terminal's own ink, which made
    /// every step as loud as the answer). A step in flight or one that failed is
    /// not something to scan past, and keeps the open form's colour.
    fn folded_style(&self) -> Style {
        if self.is_running() || self.is_failed() {
            self.name_style()
        } else {
            fold()
        }
    }

    /// Whether this call failed. For the run lid, which shows the last call's
    /// result and would otherwise be silent about a failure earlier in it.
    ///
    /// A background command that exited with an error counts: looking at it
    /// worked, and what it did is what the row is about.
    pub fn is_failed(&self) -> bool {
        matches!(self.outcome, Outcome::Failed(_))
            || matches!(self.job, Some(Job::Exited(code)) if code != 0)
    }

    /// Whether this call is still running. The host blinks a running call's `●`
    /// mark so a live call reads apart from a finished one at a
    /// glance — presentation applied where the tick lives, not here (the mark
    /// this block draws is a still colour; `RenderCtx` carries no phase).
    pub fn is_running(&self) -> bool {
        matches!(self.outcome, Outcome::Pending) || self.job == Some(Job::Running)
    }

    /// Whether the agent is waiting for this call. A command left running in the
    /// background is still going too, but nothing waits for it.
    pub(crate) fn is_pending(&self) -> bool {
        matches!(self.outcome, Outcome::Pending)
    }

    /// A todo update, batch or incremental. Its "command" is a state marker, not
    /// something to read, so when the model gave it an intent the row is just
    /// that phrase — see [`lines`](Self::lines).
    fn is_todo(&self) -> bool {
        matches!(self.name.as_str(), "todo" | "todowrite")
    }

    fn is_external_subagent(&self) -> bool {
        self.name.starts_with("subagent_")
    }

    /// Each question this call asked, with the answer that came back.
    ///
    /// Read from the result text, because that is the only record there is —
    /// see [`read_result`], which sits beside the code that writes it. `None`
    /// while it is still open, when it failed, or when the text is not one those
    /// writers produced; the call is then drawn like any other.
    fn exchange(&self) -> Option<Vec<(String, ReadAnswer)>> {
        if self.name == "ask_user" {
            if let Outcome::Ok(content) = &self.outcome {
                let answers = read_result(content, 1)?;
                if matches!(answers.first(), Some(ReadAnswer::Pending { .. })) {
                    return Some(vec![(
                        asked_question(&self.args_without_reason())?,
                        answers[0].clone(),
                    )]);
                }
            }
        }
        if self.name != REQUEST_USER_INPUT_KIND {
            return None;
        }
        let Outcome::Ok(content) = &self.outcome else {
            return None;
        };
        let (asked, _) = parse_batch(&self.args_without_reason()).ok()?;
        let answers = read_result(content, asked.len())?;
        Some(asked.into_iter().map(|q| q.question).zip(answers).collect())
    }

    /// `● 提问` over one `question → answer` row per question.
    ///
    /// The shape Claude Code gives the same exchange, and for its reason: once
    /// the panel closes, this is the record of what was decided, and a decision
    /// reads as the question beside its answer — not as a call's arguments above
    /// a sentence written for the model. The answer carries the row's weight; the
    /// question recedes, and no answer is said as such, in grey.
    fn exchange_lines(
        &self,
        w: u16,
        exchange: &[(String, ReadAnswer)],
        name_style: Style,
        caps: &ShapeCaps,
    ) -> Vec<Line> {
        let lead = format!("{} ", caps.g(Glyph::ToolMark));
        let mut out = crate::markdown::wrap_spans(
            &[Span::styled(self.display_name(), name_style)],
            w,
            &lead,
            self.mark(caps).1,
        );
        let gutter = format!("{}{} ", " ".repeat(GUTTER), caps.g(Glyph::Gutter));
        let under = " ".repeat(width::str_width(&gutter));
        for (i, (question, answer)) in exchange.iter().enumerate() {
            let (said, said_style) = match answer {
                ReadAnswer::Pending { id } => {
                    (t(Msg::AskPending { id: *id }).into_owned(), muted())
                }
                _ => match answer_words(answer) {
                    Some(words) => (words, Style::new()),
                    None => (t(Msg::AskUnanswered).into_owned(), muted()),
                },
            };
            let spans = [
                Span::styled(flatten(question), muted()),
                Span::styled(" → ".to_string(), muted()),
                Span::styled(said, said_style),
            ];
            let prefix = if i == 0 { &gutter } else { &under };
            out.extend(crate::markdown::wrap_spans(&spans, w, prefix, muted()));
        }
        out
    }

    pub fn pending(
        call_id: impl Into<String>,
        name: impl Into<String>,
        args: impl Into<String>,
    ) -> Self {
        Self {
            call_id: call_id.into(),
            name: name.into(),
            args: args.into(),
            outcome: Outcome::Pending,
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        }
    }
    /// The same call, made in `dir`.
    pub fn ran_in(mut self, dir: impl Into<String>) -> Self {
        self.dir = Some(dir.into());
        self
    }
    pub fn with(&self, outcome: Outcome) -> Self {
        let pending = matches!(outcome, Outcome::Pending);
        // Read here so a row built any way at all — live, replayed, in a test —
        // agrees about the job.
        let job = match &outcome {
            Outcome::Ok(text) | Outcome::Failed(text) if self.name != "bash_poll" => {
                started_job(text).map(|_| Job::Running).or_else(|| {
                    // The tool ran it, so the result is no error; the command failed.
                    let ran = matches!(outcome, Outcome::Ok(_))
                        && matches!(self.name.as_str(), "bash" | "pwsh");
                    ran.then(|| failed_exit(text))?.map(Job::Exited)
                })
            }
            // A look at a job that is still going has no news to mark.
            Outcome::Ok(text) => polled_status(text)
                .map(|(status, _)| Job::from(status))
                .filter(|job| *job != Job::Running),
            _ => None,
        };
        // A command moved to the background at its time limit is reported as an
        // error so the model does not take it for finished. It has not failed.
        let outcome = match outcome {
            Outcome::Failed(text) if job == Some(Job::Running) => Outcome::Ok(text),
            other => other,
        };
        Self {
            call_id: self.call_id.clone(),
            name: self.name.clone(),
            args: self.args.clone(),
            progress: self.progress.clone().filter(|_| pending),
            waited: self.waited.filter(|_| pending),
            job,
            told: self.told,
            outcome,
            dir: self.dir.clone(),
        }
    }

    /// The call's arguments as the subject guess should read them.
    ///
    /// The reason is not something the call ACTS ON, and `subject_of` falls back
    /// to the raw argument text for any tool its table has never heard of — so
    /// an unstripped reason would be flattened into that line as
    /// `"thing":"x.rs","intent":"…"`. Taken out here, and only when it is
    /// actually there, so a call without one keeps the exact bytes it had and
    /// the fallback reads as it always did.
    fn args_without_reason(&self) -> String {
        let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&self.args) else {
            return self.args.clone();
        };
        let Some(map) = parsed.as_object_mut() else {
            return self.args.clone();
        };
        if map.remove("intent").is_none() {
            return self.args.clone();
        }
        serde_json::to_string(&parsed).unwrap_or_else(|_| self.args.clone())
    }

    /// What this call acted on, for display.
    fn subject(&self) -> String {
        let subject = subject_of(&self.name, &self.args_without_reason());
        match (&self.dir, look(&self.name).verb) {
            (Some(dir), Some(Verb::Shell)) => {
                let folded = crate::text::collapse_home(dir);
                crate::text::without_cd_into(&subject, &[dir, &folded]).to_string()
            }
            _ => subject,
        }
    }

    /// The call as one phrase: `$ cargo test` for the shell — its own prompt,
    /// the way the command would be typed, not `$(…)`, which reads as a
    /// substitution — and `ReadFile(a.rs)` for every other tool.
    fn called(&self, subject: &str) -> String {
        let name = self.display_name();
        if subject.is_empty() {
            name
        } else if look(&self.name).verb == Some(Verb::Shell) {
            format!("{name} {subject}")
        } else {
            format!("{name}({subject})")
        }
    }

    /// Why this call is being made, if the model said.
    ///
    /// `intent` rides in the call's own arguments — that is what makes a reason
    /// per call need no protocol, no log format and no new field anywhere up the
    /// stack (see `atomcode-coding`'s `tool_intent`). It is stripped back off
    /// before the call runs, so this is the only reader.
    ///
    /// `None` for every call that did not carry one, which is most of the calls
    /// in an older session and every call from a model that ignores the guide.
    /// The caller then draws exactly what it drew before this existed.
    fn reason(&self) -> Option<String> {
        let parsed: serde_json::Value = serde_json::from_str(&self.args).ok()?;
        let text = parsed.get("intent")?.as_str()?.trim();
        (!text.is_empty()).then(|| flatten(text))
    }

    /// The word this call reads as: a verb where the tool's name is machinery
    /// (`$ cargo test` reads; `bash {"command":…}` does not), its own name
    /// otherwise.
    fn display_name(&self) -> String {
        match look(&self.name).verb {
            Some(verb) => verb.say(),
            None => display_tool_name(&self.name),
        }
    }

    /// `⎿ ReadFile(what it acted on)` — the call itself, on the gutter line.
    ///
    /// Drawn only when there is a reason above it, which is also why it carries
    /// the tool's name: with the reason on the head line, this row is the only
    /// place left that says WHICH call this is. The name is not decoration there
    /// — `⎿ /path/to/thing.rs` alone would not tell a reader whether the agent
    /// read it, wrote it or searched it.
    ///
    /// Wrapped rather than cut, for the reason the head is: a command ending in
    /// `…` is not an answer to "what actually ran", and expanding a call is
    /// exactly how a reader asks that question. The folded form leaves this row
    /// out (`summary_lines`), so nothing here has to guess how much to keep.
    fn subject_line(&self, w: u16, name_style: Style) -> Vec<Line> {
        let subject = flatten(&self.subject());
        // No subject (a call that left out its path) still names the tool: under
        // a reason, this row is the only place the call's name appears, and a
        // block that said what the model meant but not which tool it used would
        // leave the failure under it unexplained.
        let called = self.called(&subject);
        let caps = Caps::default();
        // Indented under the tool mark, with the gutter glyph on the first row
        // only — the shape a result takes, so the two read as the same kind of
        // thing hanging off the call. The glyph itself recedes; the call's own
        // name keeps the volume the caller asked for, so a folded row is not
        // half-loud.
        let prefix = format!("{}{} ", " ".repeat(GUTTER), caps.g(Glyph::Gutter));
        crate::markdown::wrap_spans(&[Span::styled(called, name_style)], w, &prefix, muted())
    }

    /// The rows that identify this call when it is open: why, then what.
    ///
    fn opening_rows(&self, w: u16, lead: &str, lead_style: Style, style: Style) -> Vec<Line> {
        let mut out = self.head(w, lead, lead_style, style);
        if self.reason().is_some() {
            out.extend(self.subject_line(w, style));
        }
        out
    }

    /// The opening line: whatever marks it, and what the call is about — whole.
    ///
    /// Whole rather than abbreviated, and wrapped rather than cut: expanding a
    /// call is how a reader asks what actually ran, and a command ending in `…`
    /// is not an answer to that question. `lead` is what marks the line, and its
    /// width is the indent its continuations hang under.
    ///
    /// With a reason, this line is the REASON and nothing else — the tool then
    /// names itself on the row below (`subject_line`). Without one the line is
    /// the call as it always was, `Name(subject)`: a call nobody explained must
    /// not need a second row to say what it is.
    ///
    /// `name_style` is the caller's because the same line is drawn twice at two
    /// different volumes: open, where the call is the subject of the screen, and
    /// folded behind a lid, where it recedes. Which one it is, is a fact about
    /// the screen and not about the call, so it is passed in rather than decided
    /// here — see [`fold`].
    fn head(&self, w: u16, lead: &str, lead_style: Style, name_style: Style) -> Vec<Line> {
        let spans = match self.reason() {
            Some(reason) => vec![Span::styled(reason, name_style)],
            None => vec![Span::styled(self.called(&self.subject()), name_style)],
        };
        crate::markdown::wrap_spans(&spans, w, lead, lead_style)
    }

    const DIFF_PREVIEW_LINES: usize = 400;

    /// Keep the source separate so /read can show real lines, including the tail.
    fn written_file(&self) -> Option<(serde_json::Value, String)> {
        if self.name != "write_file" || !matches!(self.outcome, Outcome::Ok(_)) {
            return None;
        }
        let mut args: serde_json::Value = serde_json::from_str(&self.args).ok()?;
        let serde_json::Value::String(content) = args.as_object_mut()?.remove("content")? else {
            return None;
        };
        Some((args, content))
    }

    /// A write/edit call's change as a coloured diff — `edit_file`'s own unified
    /// diff, or `write_file`'s content as all-additions — when it succeeded and
    /// there is a change worth colouring. `None` for every other call and state,
    /// which then renders its result as text.
    fn diff_view(&self, w: u16, wrap: bool, excerpt: bool) -> Option<crate::diff::Rendered> {
        let max = Self::DIFF_PREVIEW_LINES;
        // The indent the plain result body uses too, so folding one for the other
        // does not shift the column.
        let indent = "     ";
        let Outcome::Ok(output) = &self.outcome else {
            return None;
        };
        match self.name.as_str() {
            "edit_file" => {
                let keep = if excerpt { EDIT_EXCERPT } else { usize::MAX };
                crate::diff::render_edit_with_wrap(output, w, indent, max, keep, wrap)
            }
            "write_file" => {
                let (_, content) = self.written_file()?;
                // An excerpt is so many rows, not so many paragraphs.
                let (keep, wrap) = if excerpt {
                    (WRITE_EXCERPT, false)
                } else {
                    (usize::MAX, wrap)
                };
                Some(crate::diff::render_written_with_wrap(
                    &content, w, indent, max, keep, wrap,
                ))
            }
            _ => None,
        }
    }

    /// ` (+N -M)` — the change's shape, appended after the file on the naming
    /// line: `+N` green, `-M` red, the parens dim. ` (+N -M…)` when the diff was
    /// cut on its way here and the counts cover only what was kept.
    fn diff_count_spans(&self, added: usize, removed: usize, partial: bool) -> Vec<Span> {
        // A write has the new file, not a comparison with the old one.
        if self.name == "write_file" {
            return vec![Span::styled(
                format!(" ({})", t(Msg::OutcomeLines { lines: added })),
                muted(),
            )];
        }
        let close = if partial { "…)" } else { ")" };
        vec![
            Span::styled(" (".to_string(), muted()),
            Span::styled(
                format!("+{added}"),
                Style::new().fg(Color::role(Role::DiffAdd)),
            ),
            Span::styled(" ".to_string(), muted()),
            Span::styled(
                format!("-{removed}"),
                Style::new().fg(Color::role(Role::DiffRemove)),
            ),
            Span::styled(close.to_string(), muted()),
        ]
    }

    fn activity_note(&self) -> (String, Style) {
        if let Some(progress) = self.progress.as_ref().filter(|_| self.is_running()) {
            (progress.clone(), muted())
        } else if let Some(said) = self.unread_page() {
            (t(said).into_owned(), muted())
        } else {
            outcome_note(self)
        }
    }

    fn note_line(&self, w: u16) -> Line {
        let (note, note_style) = self.activity_note();
        Line::from_spans(vec![
            Span::styled(
                format!(
                    "{}{} ",
                    " ".repeat(GUTTER),
                    Caps::default().g(Glyph::Gutter)
                ),
                muted(),
            ),
            Span::styled(note, note_style),
        ])
        .truncate(w as usize)
    }

    /// What a command is doing, or how it failed, in a word. Nothing for one
    /// that ended well: its mark says that, like any other step's.
    fn job_note(&self) -> Option<(String, Style)> {
        let (said, style) = match self.job? {
            Job::Running => (t(Msg::StepInBackground), muted()),
            Job::Left => (t(Msg::StepLeftInBackground), muted()),
            Job::Exited(0) => return None,
            // No code to give: a signal ended it.
            Job::Exited(-1) => (pt(PMsg::SubagentStatusFailed), bad()),
            Job::Exited(code) => (t(Msg::StepExitCode { code }), bad()),
            Job::Killed => (pt(PMsg::SubagentStatusStopped), muted()),
        };
        Some((said.into_owned(), style))
    }

    /// `⎿ …` under a folded step, one row whatever it says.
    fn under(&self, said: &str, style: Style, ctx: &RenderCtx) -> Line {
        let gutter = format!("{}{} ", " ".repeat(GUTTER), ctx.caps.g(Glyph::Gutter));
        fitted(
            Line::from_spans(vec![
                Span::styled(gutter, muted()),
                Span::styled(flatten(said), style),
            ]),
            ctx.width as usize,
        )
    }

    /// What a step is running, under it: the first lines of a command, a row
    /// each and cut to [`RUNNING_CELLS`]. Where it runs is left out; opening the
    /// step shows the whole of it.
    fn running_rows(&self, ctx: &RenderCtx) -> Vec<Line> {
        let room = &RenderCtx {
            width: ctx.width.min(RUNNING_CELLS as u16),
            ..*ctx
        };
        let subject = self.subject();
        if look(&self.name).verb != Some(Verb::Shell) {
            return vec![self.under(&self.called(&subject), muted(), room)];
        }
        let called = self.called(crate::text::without_leading_cd(&subject));
        let gutter = format!("{}{} ", " ".repeat(GUTTER), ctx.caps.g(Glyph::Gutter));
        let margin = " ".repeat(width::str_width(&gutter));
        let mut said = called.lines().map(flatten).filter(|l| !l.is_empty());
        let mut rows: Vec<Line> = said
            .by_ref()
            .take(RUNNING_ROWS)
            .enumerate()
            .map(|(i, said)| {
                let lead = if i == 0 { &gutter } else { &margin };
                let row = vec![
                    Span::styled(lead.clone(), muted()),
                    Span::styled(said, muted()),
                ];
                fitted(Line::from_spans(row), usize::from(room.width))
            })
            .collect();
        if let Some(last) = rows.last_mut().filter(|_| said.next().is_some()) {
            if !last.plain().ends_with('…') {
                *last = ellipsized(last, usize::from(room.width));
            }
        }
        rows
    }

    /// Keep the outcome in words even when the call itself fills the row.
    fn folded_note(&self, line: &mut Line, note: &str, style: Style, w: usize) {
        if line.width() + 3 + width::str_width(note) <= w {
            line.push(Span::styled(format!(" · {note}"), style));
        } else if self.is_failed() && self.unread_page().is_none() {
            reserve_status(line, &pt(PMsg::SubagentStatusFailed), style, w);
        } else if self.is_interrupted() {
            reserve_status(line, note, style, w);
        }
    }

    /// Looks at one background command that found nothing new, on one row.
    pub(crate) fn polls_line(&self, count: usize, w: u16) -> Option<Line> {
        let job = self.idle_poll_job()?;
        Some(
            Line::from_spans(vec![
                Span::styled(format!("{} ", Caps::default().g(Glyph::ToolMark)), fold()),
                Span::styled(
                    t(Msg::BackgroundPolls { job: &job, count }).into_owned(),
                    muted(),
                ),
            ])
            .truncate(w as usize),
        )
    }

    /// Whether this step was given a reason, and so can head a run of them.
    pub(crate) fn says_why(&self) -> bool {
        self.reason().is_some()
    }

    /// `● 查看项目顶层结构` over a run that began with this step, one row. The
    /// dot is the run's and not the step's ([`Tally::dot`]).
    pub(crate) fn heading_line(&self, dot: Span, w: u16) -> Line {
        let said = Span::styled(self.reason().unwrap_or_default(), fold());
        fitted(Line::from_spans(vec![dot, said]), w as usize)
    }

    /// Which kind of step this is, for the row a run of them closes into.
    fn sort(&self) -> StepSort {
        if self.activity() == ToolActivity::Browser {
            return StepSort::Browser;
        }
        if self.is_external_subagent() {
            return StepSort::Agent;
        }
        match self.name.as_str() {
            "read_file" | "list_directory" | "read_symbol" | "list_symbols"
            | "file_dependencies" => StepSort::File,
            "grep" | "glob" | "ast_grep" | "find_references" | "trace_callers"
            | "trace_callees" | "trace_chain" | "blast_radius" => StepSort::Search,
            "bash" | "bash_start" | "powershell" | "pwsh" | "pwsh_start" | "git_status" => {
                StepSort::Command
            }
            "web_search" | "web_fetch" => StepSort::Web,
            "task" => StepSort::Agent,
            _ => StepSort::Other,
        }
    }
}

/// See [`Tally`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StepSort {
    File,
    Search,
    Command,
    Web,
    Browser,
    Agent,
    Other,
}

/// What a run of steps came to: how many of each kind, and how many failed.
///
/// The row it is read from stands for the whole run, so it says what sort of
/// work that was. A bare count says only that there was some.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    sorts: [u32; 7],
    failed: u32,
}

impl Tally {
    pub(crate) fn add(&mut self, call: &ToolCallBlock) {
        self.sorts[call.sort() as usize] += 1;
        // A page with nothing to read is not an alarm (see `unread_page`).
        if call.is_failed() && call.unread_page().is_none() {
            self.failed += 1;
        }
    }

    /// Whether the row could give no more than a number.
    pub(crate) fn is_only_a_count(&self) -> bool {
        self.sorts[..StepSort::Other as usize]
            .iter()
            .all(|n| *n == 0)
    }

    /// The mark of a run: the one a step has, red when any of them failed.
    pub(crate) fn dot(&self) -> Span {
        let style = if self.failed > 0 { bad() } else { ok() };
        Span::styled(format!("{} ", Caps::default().g(Glyph::ToolMark)), style)
    }

    /// `查看文件 6 次 · 搜索 2 次 · 运行命令 4 次 ▸` after `lead`, the arrow turned
    /// down while the steps are listed under it.
    ///
    /// When any of them failed the row says how many — a failure is the one
    /// thing closing them must not hide.
    pub(crate) fn line(&self, lead: Span, open: bool, w: u16) -> Line {
        let w = w as usize;
        let caps = Caps::default();
        let of = |sort: StepSort| self.sorts[sort as usize] as usize;
        let counted = |sort, said: fn(usize) -> Msg<'static>| {
            Some(of(sort)).filter(|n| *n > 0).map(|n| t(said(n)))
        };
        let mut said: Vec<_> = [
            counted(StepSort::File, |count| Msg::StepsOnFiles { count }),
            counted(StepSort::Search, |count| Msg::StepsSearching { count }),
            counted(StepSort::Command, |count| Msg::StepsRunning { count }),
            counted(StepSort::Web, |count| Msg::StepsOnWeb { count }),
            counted(StepSort::Browser, |count| Msg::StepsInBrowser { count }),
            counted(StepSort::Agent, |count| Msg::StepsDelegated { count }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let rest = counted(
            StepSort::Other,
            if said.is_empty() {
                |count| Msg::StepsDone { count }
            } else {
                |count| Msg::StepsOther { count }
            },
        );
        said.extend(rest);
        let mut line = Line::from_spans(vec![lead]);
        // The figures are what the eye goes to the row for.
        let said = said.join(" · ");
        let mut rest = said.as_str();
        while !rest.is_empty() {
            let figures = rest.starts_with(|c: char| c.is_ascii_digit());
            let end = rest.find(|c: char| c.is_ascii_digit() != figures);
            let (part, after) = rest.split_at(end.unwrap_or(rest.len()));
            let style = if figures { fold().bold() } else { fold() };
            line.push(Span::styled(part.to_string(), style));
            rest = after;
        }
        if self.failed > 0 {
            let failed = t(Msg::StepsFailed {
                count: self.failed as usize,
            });
            if width::str_width(&failed) > w {
                // Never show only the trailing digits of a count.
                return Line::styled(width::take_width(&pt(PMsg::SubagentStatusFailed), w), bad());
            }
            reserve_status(&mut line, &failed, bad(), w);
        }
        if line.width() + 2 <= w {
            let arrow = if open { Glyph::Opened } else { Glyph::Pointer };
            line.push(Span::styled(format!(" {}", caps.g(arrow)), fold()));
        }
        line.truncate(w)
    }
}

/// `line` as one row of `w` cells, saying so when it had to be cut.
fn fitted(line: Line, w: usize) -> Line {
    if line.width() > w {
        ellipsized(&line, w)
    } else {
        line
    }
}

/// Give the status the last cells, dropping the separator if necessary.
fn reserve_status(line: &mut Line, status: &str, style: Style, w: usize) {
    let room = w.saturating_sub(3 + width::str_width(status));
    if room < 4 {
        *line = Line::styled(width::take_width_from_end(status, w), style);
        return;
    }
    if line.width() > room {
        *line = ellipsized(line, room);
    }
    line.push(Span::styled(format!(" · {status}"), style));
}

/// How a tool call reads in the transcript.
///
/// The TUI knowing a handful of tool names by heart is presentation-only
/// knowledge: guessing wrong costs a duller line, never a wrong result. The
/// generic fallback below is what actually carries most of the weight — a tool
/// this table has never heard of still gets its subject picked out, which is
/// what stops this from becoming a list that has to be maintained in lockstep
/// with the catalog.
/// The one word a call reads as, for the handful of tools the screen knows.
///
/// A variant rather than the word itself: the table this file's `look` is
/// (`GENERIC` included) is a `const`, and a `const` cannot hold a sentence that
/// depends on the language in force. The word is asked for at render time by
/// [`Verb::say`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Skill,
    /// Not a word in any language: the shell's own prompt character.
    Shell,
    Memory,
    Plan,
    Ask,
}

impl Verb {
    fn say(self) -> String {
        match self {
            Verb::Skill => t(Msg::VerbSkill).into_owned(),
            Verb::Shell => "$".to_string(),
            Verb::Memory => t(Msg::VerbMemory).into_owned(),
            Verb::Plan => pt(PMsg::TodoPanelTitle).into_owned(),
            Verb::Ask => t(Msg::VerbAsk).into_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    /// What this call *is*, in one word, when the tool name alone is not it.
    pub verb: Option<Verb>,
    /// Argument names that hold the thing acted on, best first.
    pub subject: &'static [&'static str],
    /// Never fold this one.
    ///
    /// A write or an edit: a file changed, and the diff it draws when open is
    /// the whole of what a person wants from the row. Folded, it was the call
    /// and never its result.
    ///
    /// A question: what the person decided is not one more step of the agent's
    /// work to be counted, and a run's lid over it would hide the one row in
    /// the run that they wrote.
    ///
    /// **Not a loaded skill**, which is what this used to be written around.
    /// Loading one *is* a change in how the agent behaves for the rest of the
    /// turn — but what says so is the summary row (`技能(name)`, still drawn,
    /// still naming which one), and what folding takes away is the fetched
    /// body: a document that sits on disk and that `/skills` reads too, which
    /// is the same content `read_file` already folds under `GENERIC`. The old
    /// reading — "collapsing hides the most consequential thing that happened"
    /// — is true of an edit's diff and not of a document the agent fetched.
    pub always_open: bool,
}

const GENERIC: Look = Look {
    verb: None,
    // Ordered by how specific the key is: a tool with both `pattern` and `path`
    // is a search, and the pattern is what a person remembers it by.
    subject: &[
        "pattern",
        "command",
        "query",
        "name",
        "skill",
        "file_path",
        "path",
        "url",
        "id",
    ],
    always_open: false,
};

pub fn look(tool: &str) -> Look {
    match tool {
        // Foldable, and folded like every other call — from the moment it opens
        // (`Host::fold`, through `Presentation::fold_by_default`). What is left is
        // the row that says a skill was loaded and which one; what folds away is
        // the body — an SKILL.md the agent fetched, not a change it made. See
        // `Look::always_open`.
        "use_skill" => Look {
            verb: Some(Verb::Skill),
            subject: &["name", "skill"],
            always_open: false,
        },
        "list_skills" => Look {
            verb: Some(Verb::Skill),
            subject: &[],
            always_open: false,
        },
        "bash" => Look {
            verb: Some(Verb::Shell),
            subject: &["command"],
            always_open: false,
        },
        // The same command, left running (see `Job`).
        "bash_start" => Look {
            verb: Some(Verb::Shell),
            subject: &["command"],
            always_open: false,
        },
        "bash_poll" | "bash_kill" => Look {
            subject: &["job_id"],
            ..GENERIC
        },
        // A write or an edit changed the workspace, and the change is what the
        // row is for, so it is never reduced to the call: it draws its diff in
        // place, the first rows of it until a click (`excerpt_lines`).
        "write_file" | "edit_file" => Look {
            subject: &["file_path", "path"],
            always_open: true,
            ..GENERIC
        },
        // A replace across many files changed the workspace too. It draws no
        // diff — its result is which files and how many replacements — but that
        // list is the change, and folded into the row of a run it was
        // a set of edited files nobody could see.
        "search_replace" => Look {
            subject: &["search", "glob", "path"],
            always_open: true,
            ..GENERIC
        },
        "read_file" | "list_directory" => Look {
            subject: &["file_path", "path"],
            ..GENERIC
        },
        "grep" | "glob" | "ast_grep" => Look {
            subject: &["pattern", "path"],
            ..GENERIC
        },
        "recall" | "web_search" => Look {
            subject: &["query"],
            ..GENERIC
        },
        // No verb: it reads as its own name, `DescribeSelf`, in every language.
        // A localized verb ("自省") hid the one call people go looking for by
        // name, and its English rendering ("about itself") read as prose, not a
        // tool. The name is already English and already the thing to recognise.
        "describe_self" => Look {
            subject: &["aspect"],
            ..GENERIC
        },
        "memory" => Look {
            verb: Some(Verb::Memory),
            subject: &["action", "content"],
            ..GENERIC
        },
        "todowrite" => Look {
            verb: Some(Verb::Plan),
            subject: &[],
            ..GENERIC
        },
        // The subject is read by `subject_of_within` itself: one question sits at
        // the top level, several sit in an array, and no key names both.
        //
        // Never folded, and so never behind a run's lid: what the person decided
        // is not one more step of the agent's work to be counted. A lid over it
        // would hide the one row in the run the person wrote. (A turn taken back still takes it along — see the host's
        // `tells_of_the_turn`.)
        REQUEST_USER_INPUT_KIND => Look {
            verb: Some(Verb::Ask),
            subject: &[],
            always_open: true,
        },
        _ => GENERIC,
    }
}

/// The thing this call acted on, pulled out of its arguments.
///
/// Falls back to the raw argument text so an unknown tool still says something
/// — an empty subject reads as "nothing happened", which is worse than noisy.
/// The thing a call acted on, whole.
///
/// Whole, not abbreviated: this is what the *expanded* form shows, and
/// expanding a call is a request to see what actually ran. The folded summary
/// abbreviates separately, against the width it has — see [`ToolCallBlock`]'s
/// `summary`.
/// A tool's snake_case name as a display word: `read_file` → `ReadFile`, the way
/// the reference names a call. Used when the tool has no hand-written verb, so
/// `● ReadFile(a.rs)` reads as a name rather than a raw wire identifier.
pub fn display_tool_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for word in name.split('_').filter(|w| !w.is_empty()) {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    if out.is_empty() {
        name.to_string()
    } else {
        out
    }
}

pub fn subject_of(tool: &str, args: &str) -> String {
    subject_of_within(tool, args, crate::text::home_dir().as_deref())
}

/// The implementation, with the home directory passed in. See [`subject_of`].
///
/// Split so a criterion can judge *which tools get their paths folded* without
/// owning this machine's `HOME` — and, more to the point, so that branch is
/// judged at all: pinning the folder alone leaves "a shell row asks for it and
/// a file row does not" resting on nothing.
pub fn subject_of_within(tool: &str, args: &str, home: Option<&std::path::Path>) -> String {
    // A question is not something the call acts on: the arguments of
    // `request_user_input` ARE the words put to the person, and they are the one
    // payload on this screen written to be *read* rather than scanned. The
    // generic reader below only knows tools by the key their subject hides under,
    // and this one has none — so it fell back to the raw arguments, flattening
    // `{"header":…,"mode":"single","options":[…],"question":…}` across five rows
    // of the transcript with the question buried in the middle of them.
    if tool == REQUEST_USER_INPUT_KIND {
        if let Some(asked) = asked_question(args) {
            return asked;
        }
    }
    let look = look(tool);
    let parsed: Option<serde_json::Value> = serde_json::from_str(args).ok();
    if let Some(obj) = parsed.as_ref().and_then(|v| v.as_object()) {
        for key in look.subject {
            if let Some(value) = obj.get(*key) {
                let text = match value {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                let text = text.trim();
                if !text.is_empty() {
                    // A shell call is shown with its home paths folded to `~`.
                    // The row is one line wide and an absolute home path eats
                    // most of it — on this machine, `/Users/someone/` before
                    // the command has said anything. What ran is untouched.
                    if look.verb == Some(Verb::Shell) {
                        return crate::text::collapse_home_in_command_with(text, home);
                    }
                    return text.to_string();
                }
            }
        }
        if obj.is_empty() {
            return String::new();
        }
        // A tool this screen knows by its subject, called without it (a model
        // that left `file_path` out of a `write_file`): nothing to name. The
        // raw arguments are not a subject — for a write they are the whole
        // file, and they used to pour across the transcript as one escaped
        // block. The classic screen shows the bare tool name here; so does
        // this one, and the failed result underneath says what was missing.
        // A question with no words is the exception: its arguments are small
        // and are all it has to say (see `asked_question`).
        if look.subject != GENERIC.subject && tool != REQUEST_USER_INPUT_KIND {
            return String::new();
        }
    }
    // A tool this screen does not know (an MCP tool, a plugin's): the arguments
    // are the only clue to what it is about, so they stay — capped, as the
    // classic screen caps them, so a long payload is a hint and not a page.
    let flat = flatten(args);
    let flat = flat.trim_matches(|c| c == '{' || c == '}');
    if width::str_width(flat) > RAW_SUBJECT_MAX {
        format!("{}…", width::take_width(flat, RAW_SUBJECT_MAX - 1))
    } else {
        flat.to_string()
    }
}

/// How much of an unknown tool's raw arguments its row shows, in columns.
const RAW_SUBJECT_MAX: usize = 100;

/// The question a `request_user_input` call puts, when its arguments read as one.
///
/// One question rides at the top level, under `question`; several ride in a
/// `questions` array, and the row then says the first of them — a row that tried
/// to say four would be a paragraph, and the panel that asks them numbers every
/// one. This is the row while the question is still open; once it is answered
/// the call is drawn as its questions and answers (`ToolCallBlock::exchange`). `None` only for a payload with no words left in it, which then falls back
/// to the raw arguments and at least says what it is.
fn asked_question(args: &str) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_str(args).ok()?;
    let one = match parsed.get("questions") {
        Some(serde_json::Value::Array(many)) => many.first()?.get("question")?,
        _ => parsed.get("question")?,
    };
    let text = one.as_str()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// An answer in the person's own words: what they picked, what they typed, and
/// how many pictures came with it. `None` when there was no answer to say.
fn answer_words(answer: &ReadAnswer) -> Option<String> {
    let ReadAnswer::Given {
        selected,
        text,
        images,
    } = answer
    else {
        return None;
    };
    let mut parts: Vec<String> = Vec::new();
    if !selected.is_empty() {
        parts.push(selected.join(", "));
    }
    if let Some(typed) = text.as_deref().map(flatten).filter(|t| !t.is_empty()) {
        parts.push(typed);
    }
    if *images > 0 {
        parts.push(t(Msg::AskAttachedImages { count: *images }).into_owned());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
}

/// What came back, in a few words.
fn outcome_note(call: &ToolCallBlock) -> (String, Style) {
    if let Some(note) = call.job_note() {
        return note;
    }
    if call.idle_poll_job().is_some() {
        return (t(Msg::StepInBackground).into_owned(), muted());
    }
    match &call.outcome {
        Outcome::Pending => (pt(PMsg::BgStateRunning).into_owned(), muted()),
        Outcome::Interrupted => (t(Msg::OutcomeInterrupted).into_owned(), muted()),
        Outcome::Failed(s) => {
            let fallback = pt(PMsg::SubagentStatusFailed).into_owned();
            let first = s
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or(&fallback);
            (
                t(Msg::OutcomeFailedWith {
                    first: &clip(first, 60),
                })
                .into_owned(),
                bad(),
            )
        }
        Outcome::Ok(s) if s.trim().is_empty() => {
            (pt(PMsg::SubagentStatusDone).into_owned(), muted())
        }
        Outcome::Ok(s) => {
            let lines = s.lines().filter(|l| !l.trim().is_empty()).count();
            if lines > 1 {
                (t(Msg::OutcomeLines { lines }).into_owned(), muted())
            } else if call.is_external_subagent() {
                // Bound the work for a folded, possibly very long line. Let
                // Markdown distinguish list markers from signs such as `-42`.
                let preview = crate::markdown::render(&clip(s, 120), 120, muted());
                let text = preview.first().map(Line::plain).unwrap_or_default();
                (clip(&text, 60), muted())
            } else {
                (clip(s.trim(), 60), muted())
            }
        }
    }
}

/// `s` as one row.
///
/// A line is not a paragraph: whatever the source used newlines for, a row of
/// the transcript is one row, and text that keeps them is written where the
/// scroll is not counting.
fn flatten(s: &str) -> String {
    let mut words = s.split_whitespace();
    let Some(first) = words.next() else {
        return String::new();
    };
    let mut out = String::with_capacity(s.len());
    out.push_str(first);
    for word in words {
        out.push(' ');
        out.push_str(word);
    }
    out
}

/// `line` with a `…` at its end, cut to make room for it inside `w` cells. The
/// mark takes the style of the text it ends.
fn ellipsized(line: &Line, w: usize) -> Line {
    if w == 0 {
        return line.clone();
    }
    let style = line.spans.last().map(|span| span.style).unwrap_or_default();
    let mut out = if line.width() < w {
        line.clone()
    } else {
        line.truncate(w - 1)
    };
    out.push(Span::styled("…", style));
    out
}

fn clip(s: &str, cells: usize) -> String {
    let flat = flatten(s);
    if width::str_width(&flat) <= cells {
        return flat;
    }
    format!("{}…", width::take_width(&flat, cells.saturating_sub(1)))
}

impl Content for ToolCallBlock {
    fn reading_text(&self, ctx: &RenderCtx) -> String {
        // Text has no colour to say how it went, so here the shape does.
        let mark = if self.is_failed() {
            ctx.caps.g(Glyph::Fail)
        } else if matches!(self.outcome, Outcome::Ok(_))
            && matches!(self.job, None | Some(Job::Exited(_)))
        {
            ctx.caps.g(Glyph::Ok)
        } else {
            self.mark(&ctx.caps).0
        };
        let body = match &self.outcome {
            Outcome::Ok(text) | Outcome::Failed(text) => text.as_str(),
            _ => "",
        };
        if let Some((args, content)) = self.written_file() {
            return format!("{mark} {}({args})\n{body}\n{content}", self.name);
        }
        format!("{mark} {}({})\n{body}", self.name, self.args)
    }

    fn kind(&self) -> &'static str {
        "tool_call"
    }
    fn content_hash(&self) -> ContentHash {
        let tag = match &self.outcome {
            Outcome::Pending => "pending".to_string(),
            Outcome::Ok(s) => format!("ok:{s}"),
            Outcome::Failed(s) => format!("failed:{s}"),
            Outcome::Interrupted => "interrupted".into(),
        };
        let dir = self.dir.as_deref().unwrap_or_default();
        let mut fields = vec![
            "tool_call",
            &self.call_id,
            &self.name,
            &self.args,
            &tag,
            dir,
        ];
        if let Some(progress) = self.progress.as_deref().filter(|_| self.is_running()) {
            fields.push(progress);
        }
        let live = format!("{:?}:{:?}:{}", self.job, self.waited, self.told);
        if live != "None:None:false" {
            fields.push(&live);
        }
        hash_of(&fields)
    }
    /// The shape `atomcode-tuix` ships, because two front ends with two looks
    /// are two products:
    ///
    /// ```text
    /// ● ReadFile(README.md)
    ///   ⎿ 20 行
    ///      1  <div align="center">
    /// ```
    ///
    /// The marker opens the call, the gutter hangs the result off it, and the
    /// first result line is metadata in muted grey — subordinate to both the
    /// assistant text above and the call header, which is what makes a screenful
    /// of tool calls skimmable.
    ///
    /// The head wraps instead of being cut. Expanding is how a reader asks to
    /// see what actually ran, and a command that ends in `…` is not an answer
    /// to that question — so the whole subject goes on the screen, over as many
    /// rows as it takes, hanging under the marker.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        self.draw(ctx, false)
    }

    /// The folded call: a step, on one row.
    ///
    /// Why it was made when the model said, `Name(subject)` when it did not
    /// ([`summary`](Self::summary)) — not both: with the command under every
    /// reason a run of steps was two rows each, twice as long as what it had to
    /// say (2026-12-27, the user's call). The command and the result are what
    /// opening it is for.
    ///
    /// A second row only for what cannot wait for a click:
    ///
    /// * a step that has been running for a while (`waited`) says for how long,
    ///   and what is running or how far it has got. Not from the start — most
    ///   steps are over at once, and a row that comes and goes bounces
    ///   everything below it;
    /// * a failure whose cause does not fit beside the reason.
    fn summary_lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width as usize;
        if w == 0 {
            return Vec::new();
        }
        let running = self.is_pending();
        let progress = self.progress.as_deref().filter(|_| running);
        let Some(reason) = self.reason() else {
            if let Some(progress) = progress {
                // The progress has a row of its own, so the head leaves it out.
                let mut head = self.clone();
                head.progress = None;
                return vec![head.summary(ctx), self.under(progress, muted(), ctx)];
            }
            let mut rows = vec![self.summary(ctx)];
            if self.edit_text_mismatch() {
                rows.push(self.under(&t(Msg::EditTextMismatch), muted(), ctx));
            }
            return rows;
        };
        let (mark, mark_style) = self.mark(&ctx.caps);
        let mut head = Line::from_spans(vec![
            Span::styled(format!("{mark} "), mark_style),
            Span::styled(reason, self.folded_style()),
        ]);
        if running {
            if let Some(secs) = self.waited {
                let time = crate::text::compact_duration(secs * 1_000);
                reserve_status(&mut head, &time, muted(), w);
            }
            let mut rows = vec![fitted(head, w)];
            if let Some(progress) = progress {
                rows.push(self.under(progress, muted(), ctx));
            } else if self.waited.is_some() {
                rows.extend(self.running_rows(ctx));
            }
            return rows;
        }
        if self.edit_text_mismatch() {
            return vec![
                fitted(head, w),
                self.under(&t(Msg::EditTextMismatch), muted(), ctx),
            ];
        }
        // Which page, and that it could not be read: the address gives way first.
        if let Some(said) = self.unread_page() {
            let note = format!(" · {}", t(said));
            let fixed =
                GUTTER + 2 + width::str_width(&self.called("-")) + width::str_width(&note) - 1;
            let room = w.saturating_sub(fixed);
            let subject = if room < 8 {
                String::new()
            } else {
                width::elide_middle(&flatten(&self.subject()), room)
            };
            let said = format!("{}{note}", self.called(&subject));
            return vec![fitted(head, w), self.under(&said, muted(), ctx)];
        }
        if let Outcome::Failed(_) = self.outcome {
            let (note, style) = outcome_note(self);
            if head.width() + 3 + width::str_width(&note) <= w {
                head.push(Span::styled(format!(" · {note}"), style));
                return vec![head];
            }
            // Room enough under it to say more than that it failed.
            if w >= 24 {
                return vec![fitted(head, w), self.under(&note, style, ctx)];
            }
            reserve_status(&mut head, &pt(PMsg::SubagentStatusFailed), style, w);
            return vec![head];
        }
        let note = if matches!(self.outcome, Outcome::Interrupted) {
            Some(outcome_note(self))
        } else {
            self.job_note()
        };
        if let Some((note, style)) = note {
            reserve_status(&mut head, &note, style, w);
        }
        vec![fitted(head, w)]
    }

    /// One line worth reading on its own: the call, its subject, and its result.
    ///
    /// Used for a call the model never explained — the folded form of every call
    /// that existed before reasons did, and of every call from a model that
    /// ignores the guide. Kept intact for exactly that reason: it is the only
    /// line those calls have, so it carries everything they can carry.
    ///
    /// The subject is abbreviated to the room the rest of the line leaves, rather
    /// than to a fixed budget and then cut again by the line's own truncation:
    /// that cut landed on whatever happened to be last, which for a long command
    /// was the result note — the folded line lost its ending while keeping a
    /// command nobody could finish reading.
    ///
    /// The note keeps its own style, because it is not the summary — it is the
    /// answer, and a failed call's red is the one thing on a folded line that has
    /// to survive being folded.
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width;
        let style = self.folded_style();
        let name = self.display_name();
        // An answered question's note is what was answered, not the sentence the
        // model was told it in.
        let (note, note_style) = match self.exchange() {
            Some(exchange) => (
                exchange
                    .iter()
                    .map(|(_, a)| {
                        answer_words(a).unwrap_or_else(|| t(Msg::AskUnanswered).into_owned())
                    })
                    .collect::<Vec<_>>()
                    .join(" / "),
                muted(),
            ),
            None => self.activity_note(),
        };
        // The note is capped to a share of the line. It is the secondary half —
        // the reader is scanning for *what ran* — and an uncapped one-line
        // result (clipped at sixty cells) could otherwise leave no room for the
        // call it came from.
        let note = if note.is_empty() {
            note
        } else {
            clip(&note, (w as usize / 3).clamp(12, 48))
        };
        // One row by construction, so a command's own newlines have to go: a
        // heredoc's body would otherwise be written as extra *physical* rows
        // under a line the scroll counted as one — the terminal moves down, the
        // accounting does not, and what the next block draws lands on top of it.
        let full = flatten(&self.subject());
        let has_subject = !full.is_empty();
        // What is already spoken for: the two-cell indent (where the mark used to
        // be), the tool's name, the parentheses, and the ` · ` before the note.
        let fixed = 2
            + width::str_width(&name)
            + if !has_subject {
                0
            } else if look(&self.name).verb == Some(Verb::Shell) {
                1
            } else {
                2
            }
            + if note.is_empty() {
                0
            } else {
                3 + width::str_width(&note)
            };
        let subject = if has_subject {
            width::elide_middle(&full, (w as usize).saturating_sub(fixed))
        } else {
            String::new()
        };

        // The `●` carries the call's OUTCOME even folded: green when it landed,
        // red when it failed, muted while it runs — so a screenful of folded
        // calls says which ones are done and which broke without expanding any of
        // them. The mark keeps the outcome colour; the name and subject stay
        // muted (`fold()`), so the row reads as one folded line with a status
        // dot, not a lit label.
        //
        // `name(subject)` — the same shape and column as the expanded head:
        // folding changes how much you see, not what you are looking at. A verb
        // replaces the tool name when the name is machinery rather than meaning:
        // `$ cargo test` reads; `bash {"command":…}` does not.
        let mut line = Line::from_spans(vec![
            Span::styled(
                format!("{} ", Caps::default().g(Glyph::ToolMark)),
                self.mark(&ctx.caps).1,
            ),
            Span::styled(self.called(&subject), style),
        ]);
        if !note.is_empty() {
            if self.is_failed() || self.is_interrupted() {
                self.folded_note(&mut line, &note, note_style, w as usize);
            } else {
                line.push(Span::styled(format!(" · {note}"), note_style));
            }
        }
        // Belt and braces at the widths where nothing fits: content must never
        // draw wider than it was given.
        line.truncate(w as usize)
    }

    /// An answered question keeps its answers, and a change that failed its
    /// whole error: neither is a step to scan past. A change that went through
    /// folds to its first rows ([`excerpt_lines`](Self::excerpt_lines)).
    fn always_open(&self) -> bool {
        look(&self.name).always_open
            && !self.edit_text_mismatch()
            && !(self.is_change() && !matches!(self.outcome, Outcome::Failed(_)))
    }

    /// It is one, which is how the host gets at the call behind the lid.
    fn as_tool_call(&self) -> Option<&ToolCallBlock> {
        Some(self)
    }
}

impl ToolCallBlock {
    /// Whether `next` is this step again: the same call, or another one made for
    /// a reason given in the same words. Not when it went differently — a retry
    /// that worked, or that broke, is news — nor while it runs, and not a
    /// background command, whose row has a state of its own to show, unless both
    /// failed the same way.
    pub(crate) fn is_done_over_by(&self, next: &Self) -> bool {
        let went_alike = matches!(
            (&self.outcome, &next.outcome),
            (Outcome::Ok(_), Outcome::Ok(_)) | (Outcome::Failed(_), Outcome::Failed(_))
        );
        went_alike
            && self.job == next.job
            && (self.job.is_none() || self.is_failed())
            && (self.reason().is_some_and(|why| next.reason() == Some(why))
                || self.name == next.name
                    && self.args_without_reason() == next.args_without_reason())
    }

    /// This step, and how many times it was done.
    pub(crate) fn repeated_lines(&self, count: usize, ctx: &RenderCtx) -> Vec<Line> {
        let times = format!(" ×{count}");
        let mut room = *ctx;
        room.width = ctx.width.saturating_sub(width::str_width(&times) as u16);
        if room.width == 0 {
            return self.summary_lines(ctx);
        }
        let mut rows = self.summary_lines(&room);
        if let Some(first) = rows.first_mut() {
            first.push(Span::styled(times, muted()));
        }
        rows
    }

    /// Whether this folds to the first rows of a change it made. Not a call that
    /// is a step rather than a change, and not a change that has not happened.
    pub(crate) fn has_excerpt(&self) -> bool {
        self.is_change() && matches!(self.outcome, Outcome::Ok(_))
    }

    /// Those rows.
    pub(crate) fn excerpt_lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        self.draw(ctx, true)
    }

    fn draw(&self, ctx: &RenderCtx, excerpt: bool) -> Vec<Line> {
        let w = ctx.width;
        if w == 0 {
            return Vec::new();
        }
        if let Some(exchange) = self.exchange() {
            return self.exchange_lines(w, &exchange, self.name_style(), &ctx.caps);
        }
        let caps = Caps::default();
        let (mark, mark_style) = self.mark(&ctx.caps);
        let lead = format!("{mark} ");
        // A todo update is a state marker, not a command worth reading: when the
        // model gave it an intent, that phrase is the whole row — the
        // `● 待办("action":…)` line and its 运行中 note are dropped, so a run of
        // todos reads as its own summaries instead of a wall of JSON. An update
        // with no intent keeps the ordinary shape: the args are then all it has to
        // say, and the caller was fine either way.
        //
        // Only while running or done cleanly: a FAILED or INTERRUPTED update
        // keeps the full shape so its `失败 · <error>` / `已中断` note is not
        // swallowed — a todo that did not apply is exactly what the reader (and
        // the model, re-reading) must be told, and the red dot alone does not say
        // what broke.
        if self.is_todo()
            && self.reason().is_some()
            && matches!(self.outcome, Outcome::Pending | Outcome::Ok(_))
        {
            return self.head(w, &lead, mark_style, self.name_style());
        }
        let mut out = self.opening_rows(w, &lead, mark_style, self.name_style());
        let opening = out.len();
        let folded_note = |hidden, indent: &str| {
            Line::styled(
                format!("{indent}{}", t(Msg::FoldedLines { hidden })),
                tail_ink(),
            )
            .truncate(w as usize)
        };

        let body = match &self.outcome {
            Outcome::Ok(s) | Outcome::Failed(s) => s.as_str(),
            _ => "",
        };
        // Keep the count beside the file if it fits; never clip it off a long path.
        if let Some(diff) = self.diff_view(w, ctx.caps.wrap_diff, excerpt) {
            let count =
                Line::from_spans(self.diff_count_spans(diff.added, diff.removed, diff.partial));
            if let Some(last) = out
                .last_mut()
                .filter(|l| l.width() + count.width() <= w as usize)
            {
                last.spans.extend(count.spans);
            } else {
                out.extend(crate::markdown::wrap_spans(&count.spans, w, "", muted()));
            }
            // Keep the write receipt and warnings outside the preview. The
            // leading space/+/- of a diff row is significant here. A new file's
            // receipt is left out: the row above has the name and the count.
            let indent = if w >= 8 { "     " } else { "" };
            for line in body.lines() {
                let style = if line.starts_with("WARNING:") || line.starts_with('⚠') {
                    theme::fg(Role::Warning)
                } else if self.name == "write_file"
                    && (line.starts_with("Overwrote ") || line.starts_with("Wrote "))
                {
                    muted()
                } else {
                    continue;
                };
                out.extend(wrapped(line, w, style, indent));
            }
            out.extend(diff.lines);
            if diff.folded > 0 {
                out.push(folded_note(diff.folded, indent));
            } else if self.name == "write_file" && diff.partial {
                let shown = Self::DIFF_PREVIEW_LINES;
                let first = t(Msg::ViewOnlyFirstLines { lines: shown });
                let more = t(Msg::SettingsBelow {
                    below: diff.added - shown,
                    arrow: "→ /read",
                });
                let mark = caps.g(Glyph::Pending);
                out.extend(wrapped(
                    &format!("{mark} {first} · {more}"),
                    w,
                    muted(),
                    indent,
                ));
            }
            return out;
        }
        let non_empty = body.lines().filter(|l| !l.trim().is_empty()).count();
        let gutter = format!("{}{} ", " ".repeat(GUTTER), caps.g(Glyph::Gutter));
        match non_empty {
            // Pending / interrupted / a call that returned nothing: the short
            // status note (`运行中` / `已中断` / `完成`) is all there is to say.
            0 => out.push(self.note_line(w)),
            // External agents return an answer. Keep the tool gutter and line
            // count outside the document so indentation cannot turn it into code.
            _ if self.is_external_subagent() && matches!(self.outcome, Outcome::Ok(_)) => {
                let prefix = if non_empty == 1 {
                    gutter.as_str()
                } else {
                    out.push(self.note_line(w));
                    "     "
                };
                let indent = width::str_width(prefix) as u16;
                let (prefix, indent) = if w >= indent + 2 {
                    (prefix, indent)
                } else {
                    ("", 0)
                };
                let rows = crate::markdown::render(answer_text(body), w - indent, Style::new());
                let padding = " ".repeat(indent as usize);
                for (i, mut row) in rows.into_iter().enumerate() {
                    let lead = if i == 0 { prefix } else { &padding };
                    row.spans
                        .insert(0, Span::styled(lead, muted()).decoration());
                    out.push(row);
                }
            }
            // A single-line result rides one gutter line, shown WHOLE and wrapped
            // rather than clipped — an image-attachment note or a one-line message
            // is never cut off at the edge. A failure keeps its `失败 ·` word and
            // the alarm colour; a clean result shows its own text.
            1 if self.unread_page().is_none() => {
                let line = body
                    .lines()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("")
                    .trim();
                let (text, style) = if matches!(self.outcome, Outcome::Failed(_)) {
                    (
                        t(Msg::OutcomeFailedWith { first: line }).into_owned(),
                        bad(),
                    )
                } else {
                    (line.to_string(), muted())
                };
                out.extend(wrapped(&text, w, style, &gutter));
            }
            // A multi-line result: the `⎿ N 行` count, then the whole body under it.
            _ => {
                out.push(self.note_line(w));
                let detail = if self.unread_page().is_some() {
                    muted()
                } else if matches!(self.outcome, Outcome::Failed(_)) {
                    bad()
                } else {
                    Style::new()
                };
                out.extend(wrapped(body, w, detail, "     "));
            }
        }
        // A change with no diff to draw: which files a replace touched.
        let hidden = out.len().saturating_sub(opening + EDIT_EXCERPT);
        if excerpt && hidden > 2 {
            out.truncate(opening + EDIT_EXCERPT);
            out.push(folded_note(hidden, "     "));
        }
        out
    }
}

/// A goal ended: met, or stopped without the evaluator being able to say.
///
/// Met is good news and is drawn as one: a `✓` in the success green before the
/// sentence in the terminal's own text colour — the classic screen's `✓ Goal
/// met`. It used to arrive on the error road and came out red, read as a
/// failure. Undecided is a caution, not an error: `⚠` and the warning colour.
#[derive(Debug)]
pub struct GoalEndedBlock {
    pub usage: Option<atomcode_host_api::TokenTotals>,
    pub condition: String,
    pub met: bool,
    /// Frozen from the same cumulative clock as the live goal row.
    pub elapsed_ms: Option<u64>,
}

impl Content for GoalEndedBlock {
    fn kind(&self) -> &'static str {
        "goal_end"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "goal_end",
            &self.condition,
            if self.met { "met" } else { "undecided" },
            &format!("{:?}:{:?}", self.elapsed_ms, self.usage),
        ])
    }
    fn always_open(&self) -> bool {
        true
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let condition = self.condition.as_str();
        let (text, mark, mark_style, body) = if self.met {
            (
                t(Msg::GoalMet { condition }),
                format!("{} ", ctx.caps.g(Glyph::Ok)),
                ok(),
                Style::new(),
            )
        } else {
            let warn = Style::new().fg(Color::role(Role::Warning));
            (
                t(Msg::GoalGaveUp { condition }),
                "⚠ ".to_string(),
                warn,
                warn,
            )
        };
        let mut text = match self.elapsed_ms {
            Some(ms) => format!("{text} · {}", t(Msg::LiveElapsed { took: &fmt_dur(ms) })),
            None => text.into_owned(),
        };
        if let Some(usage) = &self.usage {
            for part in usage_parts(usage.input, usage.output, usage.cached) {
                text.push_str(" · ");
                text.push_str(&part);
            }
        }
        let mut out = wrapped(&text, ctx.width, body, &mark);
        if let Some(lead) = out.first_mut().and_then(|line| line.spans.first_mut()) {
            lead.style = mark_style;
        }
        out
    }
}

/// Something the harness did that a person should know and the model must not.
#[derive(Debug)]
pub struct NoticeBlock {
    pub detail: String,
}

impl Content for NoticeBlock {
    fn kind(&self) -> &'static str {
        "notice"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&["notice", &self.detail])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        // Launcher banners may carry SGR. Strip it before layout and selection
        // split the text into spans, which could otherwise leave escape tails.
        let detail = crate::text::for_buffer(&self.detail);
        wrapped(&detail, w, muted(), "⚑ ")
    }
}

/// Instructions loaded by a slash-invoked skill.
///
/// The invocation itself remains the user's visible message. The expanded
/// SKILL.md is still inspectable, but starts behind a one-line lid so running a
/// skill does not replace the conversation with its implementation document.
#[derive(Debug)]
pub struct SkillBlock {
    pub name: String,
    pub text: String,
}

impl SkillBlock {
    fn lid(&self, ctx: &RenderCtx, hint: PMsg) -> Line {
        let gutter = format!("{} ", ctx.caps.g(Glyph::Gutter));
        let mut line = Line::styled(format!("  {gutter}Skill"), muted());
        if !self.name.is_empty() {
            line.push(Span::styled(format!(": {}", self.name), muted()));
        }
        line.push(Span::styled(format!("  {}", pt(hint)), tail_ink()));
        line
    }
}

impl Content for SkillBlock {
    fn kind(&self) -> &'static str {
        "skill"
    }

    fn content_hash(&self) -> ContentHash {
        hash_of(&["skill", &self.name, &self.text])
    }

    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let lid = self.lid(ctx, PMsg::LidCollapseHint);
        let mut out = crate::markdown::wrap_spans(&lid.spans, ctx.width, "", muted());
        out.extend(wrapped(&self.text, ctx.width, Style::new(), "     "));
        out
    }

    fn summary(&self, ctx: &RenderCtx) -> Line {
        self.lid(ctx, PMsg::LidExpandHint)
            .truncate(ctx.width as usize)
    }
}

/// Model-visible context the harness added on its own initiative.
#[derive(Debug)]
pub struct InjectedBlock {
    /// Which injection this is, as `Presentation` keys it — `injected:reminder`
    /// and so on. Separate from [`origin`](Self::origin) on purpose: that one is
    /// the label a person reads (`[compaction summary]`), this one is the key the
    /// screen folds by. A stray space in a label is a typo; the same space in a
    /// key is a kind nobody can ever hide.
    pub kind: &'static str,
    pub origin: String,
    pub text: String,
    /// A result a background session sent home, not context the harness
    /// slipped in. It is what the person started that session *for*, so it is
    /// drawn the way an answer is — a marked head, then the text as markdown —
    /// rather than as a muted aside the reply that follows buries.
    pub result: bool,
}

/// Recognize the host's review assignment envelope, including stored reviews.
/// The model still receives the original text from the session log.
pub fn review_assignment_title(text: &str) -> Option<&str> {
    let marker = "=== ASSIGNED READ-ONLY REVIEW ===\n";
    let assignment = if text.starts_with("=== ORIGINATING REQUEST (CONTEXT ONLY) === ") {
        text.split_once("\n\n=== ASSIGNED READ-ONLY REVIEW ===\n")?
            .1
    } else {
        text.strip_prefix(marker)?
    };
    let (title, rest) = assignment.split_once('\n')?;
    if !title.starts_with("代码审查 · ")
        || !rest.starts_with("Review the requested changes: call the `code_review` tool with ")
        || !rest.ends_with(
            "The originating conversation owns all follow-up work, including work requested above.",
        )
    {
        return None;
    }
    Some(title)
}

impl Content for InjectedBlock {
    fn kind(&self) -> &'static str {
        self.kind
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[self.kind, &self.origin, &self.text])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        if self.result {
            let (_, body) = self.result_parts();
            let mut out = vec![self.result_head(ctx)];
            out.extend(crate::markdown::render(body, w, Style::new()));
            return out;
        }
        wrapped(&self.text, w, muted(), &format!("[{}] ", self.origin))
    }
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width;
        if self.result {
            // Folded, the way a finished job is announced: its one line, and a
            // tail that says the row opens (see [`tail_ink`]). The
            // conversation that started the job answers right under it in its
            // own words, so the report itself waits behind a click instead of
            // being said twice.
            let mut line = self.result_head(ctx);
            let hint = format!("  {}", pt(PMsg::LidExpandHint));
            let room = (w as usize).saturating_sub(line.width());
            line.push(Span::styled(width::take_width(&hint, room), tail_ink()));
            return line;
        }
        let mut line = Line::styled(
            width::take_width(&format!("[{}]", self.origin), w as usize),
            muted(),
        );
        if self.kind == "review_assignment" {
            let hint = format!("  {}", pt(PMsg::LidExpandHint));
            let room = (w as usize).saturating_sub(line.width());
            line.push(Span::styled(width::take_width(&hint, room), tail_ink()));
        }
        line
    }
}

impl InjectedBlock {
    /// A background result's first line — the host's 「后台「…」的结果回来了」 —
    /// and the report under it.
    fn result_parts(&self) -> (&str, &str) {
        let text = self.text.trim_start();
        let (head, body) = text.split_once('\n').unwrap_or((text, ""));
        let head = head.trim().trim_end_matches([':', '：']).trim_end();
        (head, body.trim_start_matches('\n'))
    }

    /// `● 后台「…」的结果回来了`: the words in the terminal's own foreground —
    /// white on a dark screen — the way an answer's text is (it says "this is a
    /// result", neither chrome to recede nor an accent to shout), and the `●`
    /// in the success green a finished call's mark has. It is work that came
    /// back done; a job that stopped short is said elsewhere (`BgFailedTip`),
    /// so this mark is never green over a failure.
    fn result_head(&self, ctx: &RenderCtx) -> Line {
        let (head, _) = self.result_parts();
        let w = ctx.width as usize;
        let mark = width::take_width(ctx.caps.g(Glyph::ToolMark), w);
        let room = w.saturating_sub(width::str_width(&mark));
        let mut line = Line::styled(mark, ok());
        line.push(Span::styled(
            width::take_width(&format!(" {head}"), room),
            Style::new(),
        ));
        line
    }
}

/// A member's report without what the team wraps it in: the `[name] ` a
/// `tell_parent` message starts with, or the `[name finished turn N: …]` line
/// the team writes when a member ends its turn without one. That line is a
/// record for the lead — `Stopped` is a debug name, not words for a person.
pub fn member_report_body<'a>(name: &str, text: &'a str) -> &'a str {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix(&format!("[{name}] ")) {
        return rest;
    }
    let ended = format!("[{name} finished turn ");
    if text.starts_with(&ended) {
        return text
            .split_once('\n')
            .map_or("", |(_, body)| body.trim_start());
    }
    text
}

/// How a member's turn ended, when the report is the one the team writes at
/// turn end (`[name finished turn N: Reason]`): `Some("Cancelled")`, and so on.
/// `None` for a report the member sent itself with `tell_parent`.
pub fn member_turn_end<'a>(name: &str, text: &'a str) -> Option<&'a str> {
    let rest = text
        .trim_start()
        .strip_prefix(&format!("[{name} finished turn "))?;
    let head = rest.split('\n').next()?;
    let (_, reason) = head.split_once(": ")?;
    Some(reason.trim_end_matches(']').trim())
}

/// A report's first sentence, as plain words on one line: what the team panel
/// says after a member's name. Markdown marks go — `**`, a heading's `#`, a
/// list's `-`, a quote's `>`, code ticks, a table's bars — because they are
/// for rendering, and on one muted line they were noise in front of the words.
#[allow(
    clippy::string_slice,
    reason = "cut at char_indices offsets plus that char's own length, which are char boundaries"
)]
pub fn report_gist(body: &str) -> String {
    let line = body
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.chars().all(|c| matches!(c, '-' | '|' | ':' | ' ' | '=')))
        .unwrap_or("");
    let line = line.trim_start_matches(['#', '>', '-', '*', '+', '|', ' ']);
    let plain: String = line
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .replace(" | ", " ")
        .trim_end_matches(['|', ' '])
        .to_string();
    // The first sentence, when the line runs on into a second.
    let cut = plain
        .char_indices()
        .find(|&(i, c)| {
            matches!(c, '。' | '！' | '？')
                || (matches!(c, '.' | '!' | '?') && plain[i + c.len_utf8()..].starts_with(' '))
        })
        .map(|(i, c)| i + c.len_utf8());
    match cut {
        Some(end) => plain[..end].to_string(),
        None => plain,
    }
}

/// Every injection there is, as *(the word a person types, the kind the screen
/// files it under)*.
///
/// One table, because three places have to agree about it and two of them are
/// bare string lists: `origin_kind` names a block, the presentation decides
/// which kinds open off-screen, and `/showinject` is how a person overrules it.
/// A hand-kept list in three files does not fail loudly when they drift — it
/// fails as a block nobody can hide, or a name nobody can type, and both look
/// exactly like the feature working.
pub const INJECTIONS: &[(&str, &str)] = &[
    ("reminder", "injected:reminder"),
    ("memory", "injected:memory"),
    ("continuation", "injected:continuation"),
    ("nudge", "injected:nudge"),
    ("compaction", "injected:compaction"),
    ("peer", "injected:peer"),
    ("background", "injected:background"),
    ("to-member", "injected:to-member"),
    ("team-note", "injected:team-note"),
];

/// An undo, a rewind or a restore, as a line in the stream (`docs/adr/0024`
/// §17): the stream is not reversible, so what was taken back stays where it is
/// — dimmed — and this says where the conversation went back to.
#[derive(Debug)]
pub struct RewoundBlock {
    /// The turn it went back to before. `None` for a log whose start this
    /// screen never saw.
    pub to_turn: Option<u64>,
    pub scope: atomcode_harness::session::RewindScope,
}

impl Content for RewoundBlock {
    fn kind(&self) -> &'static str {
        "rewound"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "rewound",
            &self.to_turn.unwrap_or(0).to_string(),
            match self.scope {
                atomcode_harness::session::RewindScope::Conversation => "conversation",
                atomcode_harness::session::RewindScope::Code => "code",
                atomcode_harness::session::RewindScope::Both => "both",
            },
        ])
    }
    fn always_open(&self) -> bool {
        true
    }
    fn lines(&self, ctx: &crate::block::RenderCtx) -> Vec<Line> {
        use atomcode_harness::session::RewindScope;
        let width = ctx.width;
        let what = match self.scope {
            RewindScope::Conversation => t(Msg::RewindScopeConversation),
            RewindScope::Code => t(Msg::RewindScopeCode),
            RewindScope::Both => t(Msg::RewindScopeBoth),
        };
        let text = match self.to_turn {
            Some(turn) => t(Msg::RewoundToTurn { what: &what, turn }),
            None => t(Msg::RewoundEarlier { what: &what }),
        }
        .into_owned();
        vec![Line::styled(
            crate::width::take_width(&text, width as usize),
            crate::theme::fg(Role::Warning),
        )]
    }
}

/// The injections the screen opens without.
///
/// Context the harness added on its own initiative, addressed to the model: a
/// compaction summary, a recalled memory, a `keep going` nudge. The agent needs
/// them in the log and the person reading the transcript is not the audience for
/// them, so they stay in the stream — in the content hashes, in `/transcript`,
/// in what the model was actually sent — and are simply not painted.
///
/// `injected:peer` is deliberately not here. A teammate's report is an answer
/// somebody asked for, and the team panel is showing it for that reason. Nor
/// are what the lead is told about its team — what the person said to a member,
/// a member's report on a turn the person started: the person is the audience.
///
/// A slice of strings rather than a filter over [`INJECTIONS`], because both
/// consumers need it as a `&'static [&'static str]` — the default fold state and
/// the group gesture `/showinject` runs.
/// `the_injection_tables_agree_with_each_other` is what keeps the duplication
/// honest.
pub const ENVIRONMENTAL_INJECTIONS: &[&str] = &[
    "injected:reminder",
    "injected:memory",
    "injected:continuation",
    "injected:nudge",
    "injected:compaction",
];

/// Resolve what a person typed after `/showinject` to the kind it names.
///
/// The short word and the full kind both work. The full one is what a fold state
/// and `/transcript` show, and people name what they can see; the short one is
/// what they get from typing `/showinject ` and reading the menu.
pub fn injected_kind(word: &str) -> Option<&'static str> {
    let word = word.trim().to_ascii_lowercase();
    let word = word.strip_prefix("injected:").unwrap_or(&word);
    INJECTIONS
        .iter()
        .find(|(name, _)| *name == word)
        .map(|(_, kind)| *kind)
}

/// A question put to the person, and — once they answer — what they said.
///
/// The only block that *consumes* input. It is produced by whoever fills the
/// `user-questions` seam rather than by the transcript, so the stream itself
/// stays a pure fold: swap that provider for a JSON-RPC client and this block
/// simply stops appearing, with nothing else changing.
#[derive(Debug)]
pub struct ChoiceBlock {
    pub question: String,
    pub options: Vec<String>,
    /// `None` while it is being asked; `Some` once answered, and then frozen.
    pub answer: Option<String>,
}

impl ChoiceBlock {
    /// 这张卡画出来的行:那句话按原文的换行逐行画(首行带 `? ` 前缀,每行超宽各自
    /// 折行),后面一行答案(还没答就是选项)。
    ///
    /// **逐行**画,不把整段重新流成一个段落:这是要照着跑的命令,`&&` 落在哪一行是
    /// 它的一部分(`wrapped` 会把整段当一个段落重折)。
    fn rows(&self, ctx: &RenderCtx, text: &str) -> Vec<Line> {
        let w = ctx.width;
        if w == 0 {
            return Vec::new();
        }
        let ask = Style::new().fg(Color::role(Role::Secondary));
        let style = match self.answer {
            Some(_) => muted(),
            None => ask,
        };
        let mut out: Vec<Line> = Vec::new();
        // `?` while it is being asked; once answered it is a record of what
        // was decided, and marked like one (`●`), the way its folded row is.
        let mark = match self.answer {
            Some(_) => "● ",
            None => "? ",
        };
        for (i, piece) in text.lines().enumerate() {
            let lead = if i == 0 { mark } else { "  " };
            out.extend(wrapped(piece, w, style, lead));
        }
        match &self.answer {
            Some(a) => out.push(
                Line::from_spans(vec![
                    Span::styled("  → ", muted()),
                    Span::styled(a.clone(), ok()),
                ])
                .truncate(w as usize),
            ),
            None => {
                let choices = self
                    .options
                    .iter()
                    .enumerate()
                    .map(|(i, o)| format!("{}) {o}", i + 1))
                    .collect::<Vec<_>>()
                    .join("   ");
                out.push(Line::styled(
                    width::take_width(
                        &format!("  {choices}   esc) {}", t(Msg::AskRefuseChoice)),
                        w as usize,
                    ),
                    ask,
                ));
            }
        }
        out
    }
}

impl Content for ChoiceBlock {
    fn kind(&self) -> &'static str {
        "choice"
    }
    fn content_hash(&self) -> ContentHash {
        let opts = self.options.join("\u{1}");
        hash_of(&[
            "choice",
            &self.question,
            &opts,
            self.answer.as_deref().unwrap_or(""),
        ])
    }
    /// 那句话逐行画(首行 `? ` 前缀,超宽折行),后面一行答案。
    ///
    /// 那句话里可能是**一条命令的全文**(`recorded` 留着它、不压成一行):这条命令原
    /// 本只在问它的那张面板里能看全,而面板是一次性的、答完就没了 —— 压成一行之后,
    /// 剩下的部分就再没有地方能读到。
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        self.rows(ctx, &self.question)
    }
    /// While it is being asked it is never folded: the person is reading it to
    /// decide. Once answered it folds like any record (`Presentation`), and a
    /// click opens the whole of it again.
    fn always_open(&self) -> bool {
        self.answer.is_none()
    }
    /// `● bash (…)  cd … → 允许一次`: what was asked, cut to the row, and what
    /// was answered. The answer is kept whatever the width, since it is the
    /// half a person scrolling back looks for. No `点击展开` tail (the user's
    /// call, 2026-09-30): a folded tool call opens on a click without saying so,
    /// and this row reads the same way.
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width as usize;
        let Some(answer) = &self.answer else {
            let head = format!("? {}", first_line(&self.question));
            return Line::styled(width::take_width(&head, w), muted());
        };
        let tail = format!(" → {answer}");
        let room = w.saturating_sub(width::str_width(&tail));
        let head = width::take_width(&format!("● {}", first_line(&self.question)), room);
        let mut line = Line::styled(head, muted());
        line.push(Span::styled(" → ", muted()));
        line.push(Span::styled(answer.clone(), ok()));
        // On a row too narrow even for the answer, the row still ends at the
        // edge: the answer is cut there rather than drawn past it.
        line.truncate(w)
    }
}

fn first_line(s: &str) -> &str {
    s.lines().next().unwrap_or("")
}

/// An approval the session's auto mode answered — nobody was asked
/// ([`atomcode_harness::seams::ANSWERED_BY_MODE`]). The card it would have been,
/// under a kind of its own that the screen hides by default
/// (`Presentation::default_folds`): the way opencode, codex and oh-my-pi treat a
/// call their auto mode let through — the tool's own row says what ran, and
/// `→ 允许一次` under every one of them read as a choice the person had made.
/// The record is the log's (`SessionEvent::Answered`); nothing on this screen
/// shows the kind today, and the block keeps the card only so a way to show it
/// would draw what was decided.
#[derive(Debug)]
pub struct AllowedByMode(pub ChoiceBlock);

impl Content for AllowedByMode {
    fn kind(&self) -> &'static str {
        "choice:auto"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "choice:auto",
            &self.0.question,
            self.0.answer.as_deref().unwrap_or(""),
        ])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        self.0.lines(ctx)
    }
    fn summary(&self, ctx: &RenderCtx) -> Line {
        self.0.summary(ctx)
    }
}

/// What a slash command said back.
///
/// A block like any other, so a command's answer scrolls with the conversation
/// instead of living in a transient bar that the next redraw eats.
#[derive(Debug)]
pub struct CommandSaid {
    pub text: String,
    /// It could not run. Shown differently, because "here is your answer" and
    /// "I could not do that" must never look the same.
    pub refused: bool,
}

/// Cut a line into runs, with every `http://` / `https://` address in it a
/// terminal hyperlink (OSC 8).
///
/// A command says an address when a person has to go there — an authorization
/// page a browser did not open, most of all. Such an address is long, and wrapped
/// to the width it becomes several rows that a selection copies with the breaks
/// in them; as a link it opens with a click whatever the wrapping, because every
/// piece of it carries the whole URL. An address runs to the next whitespace.
fn with_links(line: &str, style: Style) -> Vec<Span> {
    let mut runs = Vec::new();
    let mut rest = line;
    while let Some(start) = ["https://", "http://"]
        .iter()
        .filter_map(|scheme| rest.find(scheme))
        .min()
    {
        #[allow(
            clippy::string_slice,
            reason = "`start` is where an ASCII scheme begins, so it is a boundary"
        )]
        let (before, from) = (&rest[..start], &rest[start..]);
        let end = from.find(char::is_whitespace).unwrap_or(from.len());
        #[allow(
            clippy::string_slice,
            reason = "`end` is where a whitespace char begins, or the end"
        )]
        let (url, after) = (&from[..end], &from[end..]);
        if !before.is_empty() {
            runs.push(Span::styled(before.to_string(), style));
        }
        runs.push(Span::linked(
            url.to_string(),
            style.underline(),
            url.to_string(),
        ));
        rest = after;
    }
    if !rest.is_empty() {
        runs.push(Span::styled(rest.to_string(), style));
    }
    runs
}

/// Where the description of a two-column row starts (a byte offset), or `None`
/// for a line that is not one.
///
/// The shape `/help` and `/keys` print: an indented name, a gap of two or more
/// spaces, then the description — `    Ctrl+R      搜索…`. Only an indented
/// line counts, and the name itself holds no double space, so prose with a
/// stray double space is left to the ordinary wrap.
fn table_column(line: &str) -> Option<usize> {
    let name = line.len() - line.trim_start_matches(' ').len();
    if name == 0 || name == line.len() {
        return None;
    }
    #[allow(
        clippy::string_slice,
        reason = "`name` is the length of an ASCII-space prefix, so it is a boundary"
    )]
    let rest = &line[name..];
    let gap = rest.find("  ")?;
    #[allow(
        clippy::string_slice,
        reason = "`gap` is where an ASCII space begins, so it is a boundary"
    )]
    let after = &rest[gap..];
    let description = after.len() - after.trim_start_matches(' ').len();
    (description < after.len()).then_some(name + gap + description)
}

/// A two-column row ([`table_column`]) wrapped under its own description: the
/// rows after the first start where the description does, so a long one reads
/// as one entry instead of spilling back to the left edge. `None` when the line
/// is not such a row, or the name column leaves too little room to be worth it
/// — the ordinary wrap is then the better answer.
fn table_row_wrapped(line: &str, w: u16, style: Style, lead: &str) -> Option<Vec<Line>> {
    let column = table_column(line)?;
    #[allow(
        clippy::string_slice,
        reason = "`column` comes from `table_column`, which only returns boundaries"
    )]
    let (name, description) = (&line[..column], &line[column..]);
    let hang = width::str_width(lead) + width::str_width(name);
    let body = (w as usize).checked_sub(hang).filter(|body| *body >= 12)?;
    let mut out = Vec::new();
    for (i, piece) in width::wrap(description, body).into_iter().enumerate() {
        let spans = if i == 0 {
            vec![
                Span::styled(lead.to_string(), muted()),
                Span::styled(name.to_string(), style),
                Span::styled(piece, style),
            ]
        } else {
            vec![
                Span::styled(" ".repeat(hang), muted()),
                Span::styled(piece, style),
            ]
        };
        out.push(Line::from_spans(spans).truncate(w as usize));
    }
    Some(out)
}

impl CommandSaid {
    fn refusal_style(&self) -> Style {
        if atomcode_capabilities::instructions::is_empty_instruction_notice(&self.text) {
            crate::theme::fg(Role::Warning)
        } else {
            bad()
        }
    }
}

impl Content for CommandSaid {
    fn kind(&self) -> &'static str {
        "command"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "command",
            &self.text,
            if self.refused { "no" } else { "ok" },
        ])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        // 不 refused 的那种是"我说了一件事"(`/review 已经在后台启动…`),在对话里该读
        // 得像一句话而不是一条会淡掉的提示:正常前景色,前头带一个圆点。空指令文件只需提醒，读取失败仍用红字。
        let style = match self.refused {
            true => self.refusal_style(),
            false => Style::new(),
        };
        let lead = match self.refused {
            true => "  ",
            false => "● ",
        };
        let mut out = Vec::new();
        for (i, line) in self.text.split('\n').enumerate() {
            let lead = if i == 0 { lead } else { "  " };
            let runs = with_links(line, style);
            if runs.iter().any(|run| run.link.is_some()) && w > 0 {
                out.extend(crate::markdown::wrap_spans(&runs, w, lead, muted()));
            } else if let Some(rows) = table_row_wrapped(line, w, style, lead) {
                out.extend(rows);
            } else {
                out.extend(wrapped(line, w, style, lead));
            }
        }
        out
    }
    fn summary(&self, ctx: &RenderCtx) -> Line {
        let w = ctx.width;
        Line::styled(
            width::take_width(first_line(&self.text), w as usize),
            if self.refused {
                self.refusal_style()
            } else {
                muted()
            },
        )
    }
}

/// What a `!` command printed, under the line that ran it.
///
/// Grows while the command runs — a line at a time, because a person ran it to
/// watch it — and gets its tail when it ends: how it ended when that is worth
/// saying (a timeout, a non-zero exit, nothing printed). Output in the
/// terminal's own colour, indented under the command; the tail dim, or red when
/// the command failed. Not a notice: this is what was asked for, not news
/// about the screen.
#[derive(Debug, Default)]
pub struct ShellOutput {
    pub lines: Vec<String>,
    pub tail: Option<String>,
    pub failed: bool,
}

impl Content for ShellOutput {
    fn kind(&self) -> &'static str {
        "shell_output"
    }
    fn content_hash(&self) -> ContentHash {
        let body = self.lines.join("\n");
        hash_of(&[
            "shell_output",
            &body,
            self.tail.as_deref().unwrap_or(""),
            if self.failed { "failed" } else { "ok" },
        ])
    }
    /// Hung on the `⎿` a tool's result hangs on, directly under the command:
    /// the first row carries the gutter, every row after it the gutter's width
    /// of indent — Claude Code's `⎿ (Bash completed with no output)`.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let w = ctx.width;
        let gutter = format!(
            "{}{} ",
            " ".repeat(GUTTER),
            Caps::default().g(Glyph::Gutter)
        );
        let indent = " ".repeat(width::str_width(&gutter));
        let tail_style = if self.failed { bad() } else { muted() };
        let rows = self
            .lines
            .iter()
            .map(|line| (line.as_str(), Style::new()))
            .chain(self.tail.as_deref().map(|tail| (tail, tail_style)));
        let mut out = Vec::new();
        for (i, (text, style)) in rows.enumerate() {
            let lead = if i == 0 { &gutter } else { &indent };
            out.extend(wrapped(text, w, style, lead));
        }
        out
    }
}

/// The line that closes a `!` command: `✻ Done 10:38 · 12.4s`.
///
/// The turn-end line's shape — the same mark, the same dim, the clock beside
/// the word and how long after it — because to a person reading back it is the
/// same question: when did that finish, and how long did it take. Only those
/// two: no rounds, tools or tokens, because no model was asked anything, and a
/// row of zeros would claim one was. How it ended (an exit code, a timeout) is
/// already said in red on the output's own last row.
#[derive(Debug)]
pub struct ShellDone {
    /// The person's own clock when it finished (`10:38`), when there was one.
    pub ended_at: Option<String>,
    pub elapsed_ms: u64,
}

impl Content for ShellDone {
    fn kind(&self) -> &'static str {
        "shell_end"
    }
    fn content_hash(&self) -> ContentHash {
        hash_of(&[
            "shell_end",
            self.ended_at.as_deref().unwrap_or(""),
            &self.elapsed_ms.to_string(),
        ])
    }
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        let mark = Caps::default().g(Glyph::Sparkle);
        let took = fmt_dur(self.elapsed_ms);
        let caption = match &self.ended_at {
            Some(at) => format!("{mark} Done {at} · {took}"),
            None => format!("{mark} Done · {took}"),
        };
        vec![Line::styled(
            width::take_width(&caption, ctx.width as usize),
            muted(),
        )]
    }
}

/// How a turn ended.
///
/// The reason is the *typed* one, not a rendering of it. A block that took a
/// string could only hand it back, and the fold would have to decide the words
/// — which is how this line came to say `✓ RunawayFuse`: `format!("{stop:?}")`
/// is a Rust identifier, and `error.is_none()` is not the same question as "did
/// this turn finish". Only [`StopReason::Stopped`] is a clean end; every other
/// variant cut it short, and one of them (a round budget running out) is the
/// outcome a person most needs named, because it looks like a crash and is not.
#[derive(Debug)]
pub struct TurnEndBlock {
    pub stop: StopReason,
    pub error: Option<String>,
    /// What the turn cost. All-zero (the default) means the log recorded
    /// nothing — a turn cut before its first request — and then the rule says
    /// only how it ended, because a zero is noise pretending to be information.
    pub stats: TurnStats,
    /// Which `DONE_LABELS` verb a clean stop uses, advanced once per completed
    /// turn by the producer so consecutive turns vary. Ignored for every stop
    /// but [`StopReason::Stopped`].
    pub done_index: usize,
    /// Items the session's task list still had open when a turn ended on its
    /// own. Non-zero turns a [`StopReason::Stopped`] into a stop, not a finish:
    /// a model that ends a reply on the step it was about to take, with work
    /// left on the list, has not delivered, and a `✓ Served` there told a person
    /// the task was done when it was not (reported against 5.1.0). Ignored for
    /// every other stop, which already says it was cut short.
    pub open_items: usize,
    /// When the turn ended, as the person's own clock reads it (`21:42`) — see
    /// [`clock_of`]. `None` when the log recorded no time for it.
    pub ended_at: Option<String>,
}

/// A log timestamp (ms since the epoch) as the local wall clock's `HH:MM`, for
/// the line that closes a turn: "when did that finish" is the question a person
/// scrolling back asks, and the duration beside it does not answer it. `None`
/// for a zero stamp, which is a record that carried no time.
///
/// Read from the fact's own stamp, not a clock, so a replayed or resumed session
/// shows when its turns really ended.
pub fn clock_of(at_ms: u64) -> Option<String> {
    use chrono::TimeZone;
    if at_ms == 0 {
        return None;
    }
    chrono::Local
        .timestamp_millis_opt(i64::try_from(at_ms).ok()?)
        .single()
        .map(|t| t.format("%H:%M").to_string())
}

/// A stamp as the local wall clock reads it, with the date when the date is
/// what tells two moments apart.
///
/// `clock_of` answers "what time", and a `HH:MM` is enough for a turn that
/// ended minutes ago. It is not enough for a job that started yesterday: read
/// as a bare `HH:MM`, yesterday's afternoon reads as today's afternoon, and
/// the person cannot tell a job that has been running for a day from one that
/// started an hour ago.
///
/// So the date joins the time whenever the two are not the same day — the
/// same shape the session list already uses for its own timestamps.
pub fn clock_of_with_date(at_ms: u64) -> Option<String> {
    // **A clock that cannot be read is not the epoch.** Falling back to 0 would
    // compare the stamp against 1970 and call every job "another day" — the
    // date would then be wrong for everything, and wrong silently. Without a
    // "now" there is no day to compare against, so there is no date to add.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|since| since.as_millis() as u64)?;
    clock_of_with_date_against(at_ms, now)
}

/// [`clock_of_with_date`] against an explicit "now".
///
/// The day a stamp belongs to is decided by comparison, so the comparison
/// needs a moment to compare against. Taking it as an argument is what makes
/// both branches testable: a test can say "this stamp is on the same day as
/// this moment" without the answer changing when the test happens to run —
/// which is what a stamp taken at 23:59:59.999 and compared a millisecond
/// later would otherwise do.
pub fn clock_of_with_date_against(at_ms: u64, now_ms: u64) -> Option<String> {
    use chrono::TimeZone;
    // **Both moments have to be real.** A zero means "no time recorded" — for
    // the stamp that is the host never said; for the comparison it is a clock
    // that could not be read, and comparing against 1970 would call every
    // stamp "another day".
    if at_ms == 0 || now_ms == 0 {
        return None;
    }
    let stamp = chrono::Local
        .timestamp_millis_opt(i64::try_from(at_ms).ok()?)
        .single()?;
    let now = chrono::Local
        .timestamp_millis_opt(i64::try_from(now_ms).ok()?)
        .single()?;
    if stamp.date_naive() == now.date_naive() {
        Some(stamp.format("%H:%M").to_string())
    } else {
        Some(stamp.format("%m-%d %H:%M").to_string())
    }
}

/// What one turn cost, as its own facts recorded it.
///
/// Folded by whoever owns those facts and handed here as a value: the block
/// draws these numbers, it does not know where usage comes from.
///
/// `prompt` and `cached` are **sums over every request the turn sent**, the way
/// `atomcode-tuix` tallies them and the way a provider bills them: each request
/// is paid for in full, its cached part at the cached rate. They are not "how
/// big the context is" — that is the last request's reading, and the live line
/// keeps it.
///
/// This was the last reading once, on the argument that summing re-counts the
/// same prefix. That holds for a context *size* and is wrong for a *cost*: the
/// prefix really is re-sent and re-billed each round, and it is only cheap when
/// it hits. A turn of 14 requests whose 5th and 12th missed the cache entirely
/// (54K and 138K re-billed in full) closed on `13.11K tokens · 99% cached` —
/// its last request's figures — while the same session's footer, summing,
/// said 66%. Summed, the line says `405.77K tokens · 66% cached`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnStats {
    pub files: Option<FileTotals>,
    /// Model requests the turn ran. `step` and `round` are one counter in the
    /// turn loop, so this is both.
    pub steps: u32,
    /// Input sent, summed over every request of the turn.
    ///
    /// The three sums are `u64`, as the session's own in the status line are:
    /// a sum over requests is not bounded by one request's `u32`, and a
    /// saturating `u32` stops counting and skews the cache share instead.
    pub prompt: u64,
    /// Tokens the model generated, summed over the turn's rounds. Unlike
    /// `prompt`, each round's output is new, so this one does add up.
    pub completion: u64,
    /// The part of `prompt` served from cache, summed the same way.
    pub cached: u64,
    /// Tool calls the turn ran, summed over its steps.
    pub tools: u32,
    /// Wall-clock the turn took, in milliseconds. `0` when the log carried no
    /// timing — a turn cut before it opened, or a replay of a log old enough not
    /// to have stamped one.
    pub elapsed_ms: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileTotals {
    Unavailable,
    Measured {
        count: usize,
        added: u64,
        removed: u64,
        binary: usize,
    },
}

impl FileTotals {
    pub fn from_observation(
        observation: atomcode_capabilities::session::events::TurnFiles,
    ) -> Self {
        use atomcode_capabilities::session::events::TurnFiles;
        let files = match observation {
            TurnFiles::Measured { files } => files,
            TurnFiles::Summarized(totals) => {
                return Self::Measured {
                    count: totals.count,
                    added: totals.additions,
                    removed: totals.deletions,
                    binary: totals.binary,
                }
            }
            TurnFiles::Unavailable => return Self::Unavailable,
        };
        let (added, removed) = files
            .iter()
            .filter(|f| !f.binary)
            .fold((0u64, 0u64), |(a, d), f| {
                (a.saturating_add(f.additions), d.saturating_add(f.deletions))
            });
        Self::Measured {
            count: files.len(),
            added,
            removed,
            binary: files.iter().filter(|f| f.binary).count(),
        }
    }

    fn line(self, width: usize) -> Option<Line> {
        let mut line = match self {
            Self::Unavailable => Line::styled(t(Msg::TurnFilesUnavailable), muted()),
            Self::Measured { count: 0, .. } => return None,
            Self::Measured {
                count,
                added,
                removed,
                binary,
            } => {
                let mut line = Line::styled(t(Msg::TurnFiles { count }), muted());
                if count != binary {
                    line.push(Span::styled(format!(" +{added}"), ok()));
                    line.push(Span::styled(format!(" -{removed}"), bad()));
                }
                if binary > 0 {
                    line.push(Span::styled(
                        format!(" · {}", t(Msg::TurnBinaryFiles { count: binary })),
                        muted(),
                    ));
                }
                line
            }
        };
        if width > 2 {
            line.spans.insert(0, Span::raw("  "));
        }
        if line.width() > width {
            line = line.truncate(width);
        }
        Some(line)
    }
}

impl TurnStats {
    /// The figures worth printing, in `atomcode-tuix`'s turn-summary shape
    /// (`2 轮 · 2 工具 · 32.7s · 2.60K tokens · 97% cached`), or `None` when the
    /// turn was cut before it ran and the rule should say only how it ended.
    ///
    /// `with_cached` is off for an interrupted turn: tuix drops the cache ratio
    /// from anything but a clean stop, and a hit rate beside a failure reads as a
    /// figure about the failure.
    pub(crate) fn caption(&self, with_cached: bool) -> Option<String> {
        // A turn that never reached its first request has no rounds and no
        // tokens; the rule then carries only the outcome.
        if self.steps == 0 && self.prompt == 0 && self.completion == 0 {
            return None;
        }
        // What the turn actually cost: its output plus the part of the context
        // that was NOT served from cache. Re-reading the cached prefix each round
        // is near-free, so this is the figure tuix reports rather than the gross
        // prompt+completion.
        let billable =
            self.completion as usize + (self.prompt as usize).saturating_sub(self.cached as usize);
        // How long first, beside the time it ended: the two answer "when" and
        // "how long", and the counts after them answer "how much".
        let mut parts = vec![
            fmt_dur(self.elapsed_ms),
            t(Msg::TurnRounds { steps: self.steps }).into_owned(),
            t(Msg::TurnTools { tools: self.tools }).into_owned(),
            format!("{} tokens", fmt_tokens(billable)),
        ];
        if with_cached {
            if let Some(pct) = self.cache_pct() {
                parts.push(t(Msg::TurnCached { pct }).into_owned());
            }
        }
        Some(parts.join(" · "))
    }

    /// The cached share of the last request's context as a whole percent, or
    /// `None` when the provider reported no caching (so a misleading `0% cached`
    /// never appears — the same rule as [`cache_hit_rate`], to the integer tuix's
    /// summary shows).
    fn cache_pct(&self) -> Option<u8> {
        (self.cached > 0 && self.prompt > 0)
            .then(|| ((self.cached as u64 * 100 / self.prompt as u64).min(100)) as u8)
    }
}

/// A token count in `atomcode-tuix`'s two-decimal thousands — the shape a turn's
/// summary reports it in (`2.60K`, `152.00K`, `1.05M`). Distinct from
/// [`token_count`], which the live line uses at one decimal: the two lines
/// answer different questions, and tuix draws them differently on purpose.
fn fmt_tokens(n: usize) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.2}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// A turn's duration as `atomcode-tuix` writes it: `340ms` under a second,
/// `32.7s` under a minute, then `2m3s` / `1h2m3s`.
fn fmt_dur(ms: u64) -> String {
    if ms < 1000 {
        return format!("{ms}ms");
    }
    let total = ms / 1000;
    if total < 60 {
        return format!("{:.1}s", ms as f64 / 1000.0);
    }
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    if h == 0 {
        format!("{m}m{s}s")
    } else {
        format!("{h}h{m}m{s}s")
    }
}

/// The rotating turn-completion verbs, `atomcode-tuix`'s pool ported verbatim.
/// Kept English in every locale, exactly as tuix keeps them: a translated cute
/// verb reads awkward, while the structural words around it (`轮`/`工具`) localise.
pub const DONE_LABELS: &[&str] = &[
    "Done",
    "Nailed it",
    "Wrapped",
    "Shipped",
    "Baked",
    "Plated",
    "Served",
    "Bagged",
    "Handled",
    "Dialed in",
    "Locked in",
    "Sealed",
    "Stuck the landing",
    "Buttoned up",
    "Squared away",
    "Cooked",
    "Dusted",
    "Called it",
    "Delivered",
    "Tied off",
];

/// Cached tokens as a share of input tokens, to two decimals. Callers supply
/// either one request's reading or totals over the same set of requests.
///
/// `None` when the provider said nothing about caching: one that does not report
/// it reports zero, and printing `0.00%` would state a fact we do not have — the
/// same rule as the status line's dropped zero counter.
///
/// Keep two decimals wherever this share is rendered. With large contexts,
/// the decimals often carry the only visible change in cache reuse.
pub fn cache_hit_rate(cached: u64, prompt: u64) -> Option<String> {
    (cached > 0 && prompt > 0).then(|| format!("{:.2}%", cached as f64 * 100.0 / prompt as f64))
}

/// Shared wording for usage accumulated over the selected task scope.
pub fn usage_parts(input: u64, output: u64, cached: u64) -> Vec<String> {
    let mut parts = Vec::new();
    if input > 0 {
        parts.push(
            t(Msg::LiveIn {
                tokens: &token_count_total(input),
            })
            .into_owned(),
        );
    }
    if output > 0 {
        parts.push(
            t(Msg::LiveOut {
                tokens: &token_count_total(output),
            })
            .into_owned(),
        );
    }
    if let Some(hit) = cache_hit_rate(cached, input) {
        parts.push(t(Msg::LiveCached { hit: &hit }).into_owned());
    }
    parts
}

/// A token count as a person says it: exact while it is small enough to read,
/// rounded in thousands once it is not.
///
/// One function because the status line and the end of a turn report the same
/// quantity on the same screen, and two renderings of one number is a
/// disagreement a person has to stop and resolve.
pub fn token_count(n: u32) -> String {
    token_count_total(u64::from(n))
}

/// The same formatting for accumulated request usage beyond a u32 counter.
pub fn token_count_total(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    format!("{:.1}K", n as f64 / 1000.0)
}

/// The same, for a figure an account service reports.
///
/// A separate entry point rather than a widened [`token_count`]: a session's
/// tokens fit in a `u32` and an account's months do not, and the account's
/// figures run to millions, where thousands stop being readable. Same rule
/// though — exact while it can be read, rounded once it cannot.
pub fn token_count_u64(n: u64) -> String {
    const K: f64 = 1_000.0;
    const M: f64 = 1_000_000.0;
    const B: f64 = 1_000_000_000.0;
    let f = n as f64;
    let (scaled, suffix) = if f < 10_000.0 {
        return n.to_string();
    } else if f < M {
        (f / K, "K")
    } else if f < B {
        (f / M, "M")
    } else {
        (f / B, "B")
    };
    let text = format!("{scaled:.1}");
    let trimmed = text.strip_suffix(".0").unwrap_or(&text);
    format!("{trimmed}{suffix}")
}

/// 一个字节数,写给人看。
///
/// 和 [`token_count`] 同一条规矩:能读得懂就写准数,读不懂了才四舍五入。
/// 单位是 1024 那一套,因为这是文件大小,而文件系统就是这么算的。
pub fn byte_size(n: u64) -> String {
    const K: f64 = 1024.0;
    const M: f64 = K * 1024.0;
    const G: f64 = M * 1024.0;
    let f = n as f64;
    let (scaled, suffix) = if f < K {
        return format!("{n} B");
    } else if f < M {
        (f / K, "KB")
    } else if f < G {
        (f / M, "MB")
    } else {
        (f / G, "GB")
    };
    let text = format!("{scaled:.1}");
    let trimmed = text.strip_suffix(".0").unwrap_or(&text);
    format!("{trimmed} {suffix}")
}

/// The mark and the words for one stop reason.
///
/// `完成` / `已中断` are `atomcode-tuix`'s two words for these two outcomes, and
/// this crate's own tool-result note (`outcome_note`) already uses them, so the
/// vocabulary is the product's rather than new. What is added is the cause,
/// where a person can do something about it: a turn that ran out of rounds says
/// so, in words, instead of showing them a variant name or nothing at all.
fn turn_end_note(stop: StopReason, done_index: usize, open_items: usize) -> (Glyph, String, Style) {
    use StopReason::*;
    let warn = Style::new().fg(Color::role(Role::Warning));
    match stop {
        // The model stopped on its own with the list still open: the plain word
        // for a stop under the `—` mark, never a celebratory verb or the finish's
        // sparkle, and in the quiet ink — it is not a failure. No sentence of its own: the task panel under it already
        // counts and names what is open, and what to do about it depends on
        // what is still running — a turn that ended to wait on background work
        // is woken by its result, not by "继续" — which the composer's offer
        // judges live (`offer_current_todo`). This line stays in the transcript.
        Stopped if open_items > 0 => (
            Glyph::Interrupted,
            t(Msg::StopAt { at: "" }).trim_end().to_owned(),
            muted(),
        ),
        // The only clean end: the model answered and asked for nothing. The word
        // rotates through `DONE_LABELS` the way tuix's does, so consecutive turns
        // read a little differently instead of the same `完成` every time.
        Stopped => (
            Glyph::Sparkle,
            DONE_LABELS[done_index % DONE_LABELS.len()].to_string(),
            muted(),
        ),
        // The person's own doing, so it is stated without alarm.
        Cancelled => (
            Glyph::Interrupted,
            t(Msg::StopCancelled).into_owned(),
            muted(),
        ),
        // Three ways to be cut short, and they were one sentence here until a
        // person went looking for a round budget that was not the thing that
        // stopped them. `StopReason`'s own docs are the authority:
        //
        // * `MaxRounds` — the round budget ran out. That one really is rounds.
        // * `StoppedByPolicy` — *a* `turn-stopping` listener ended it: "a round
        //   budget, a deadline, a cost ceiling". The shipped `round-cap` row
        //   returns this for its `max_seconds`, so in the default tree it means
        //   the clock, and "轮数上限" was wrong for the only case that ships.
        // * `RunawayFuse` — "not a policy: the fuse exists so a tree with no
        //   stopping policy at all still terminates". Calling it a limit hides
        //   the one actionable fact, which is that nothing was watching.
        MaxRounds => (Glyph::Interrupted, t(Msg::StopMaxRounds).into_owned(), warn),
        StoppedByPolicy => (Glyph::Interrupted, t(Msg::StopByPolicy).into_owned(), warn),
        RunawayFuse => (
            Glyph::Interrupted,
            t(Msg::StopRunawayFuse).into_owned(),
            warn,
        ),
        ToolLoopDetected => (Glyph::Interrupted, t(Msg::StopToolLoop).into_owned(), warn),
        PromptRejected => (
            Glyph::Interrupted,
            t(Msg::StopPromptRejected).into_owned(),
            warn,
        ),
        // A hard boundary refused a call; the refusal itself is the tool's result.
        PolicyDenied => (
            Glyph::Interrupted,
            t(Msg::StopPolicyDenied).into_owned(),
            warn,
        ),
        // A pause, not a failure: the reset time is on the notice above it.
        RateLimited => (
            Glyph::Interrupted,
            t(Msg::StopRateLimited).into_owned(),
            warn,
        ),
        // A failure: the stream went silent and retrying did not bring it back.
        Timeout => (Glyph::Fail, t(Msg::StopTimeout).into_owned(), bad()),
        // A failure, with the provider's own sentence folded in below.
        ProviderError => (Glyph::Fail, t(Msg::StopProviderError).into_owned(), bad()),
        InternalError => (Glyph::Fail, t(Msg::StopInternalError).into_owned(), bad()),
        // Not a failed request: the log cannot explain what reached the model,
        // and from here resume, fork and compaction are unsound. A person is
        // owed that in words rather than sharing a sentence with a dead
        // network — what they do next is start a new session, not retry.
        InvariantViolated => (
            Glyph::Fail,
            t(Msg::StopInvariantViolated).into_owned(),
            bad(),
        ),
        // The kernel's two fuses. One `StopReason` now serves the log and the
        // handle (`docs/adr/0021` §6), so these can reach a screen too.
        MaxContinuations => (
            Glyph::Interrupted,
            t(Msg::StopMaxContinuations).into_owned(),
            warn,
        ),
        RepeatLoop => (Glyph::Interrupted, t(Msg::StopToolLoop).into_owned(), warn),
        // `StopReason` is `non_exhaustive`: a cause added later still ends the
        // turn visibly rather than failing to compile a screen.
        _ => (Glyph::Interrupted, t(Msg::StopCancelled).into_owned(), warn),
    }
}

impl Content for TurnEndBlock {
    fn kind(&self) -> &'static str {
        "turn_end"
    }
    fn content_hash(&self) -> ContentHash {
        // The variant name is identity here, not presentation: it is never
        // drawn, and two turns that stopped for different reasons must not hash
        // alike even when neither has a cause attached.
        //
        // The cost is in here because the block now says it: two turns that
        // stopped the same way cost different amounts, and the freeze
        // instrument is about what a block says.
        hash_of(&[
            "turn_end",
            &format!("{:?}", self.stop),
            self.error.as_deref().unwrap_or(""),
            &format!(
                "{}:{}:{}:{}:{}:{}:{}",
                self.stats.steps,
                self.stats.prompt,
                self.stats.completion,
                self.stats.cached,
                self.stats.tools,
                self.stats.elapsed_ms,
                self.done_index,
            ),
            &format!("{:?}", self.stats.files),
            &self.open_items.to_string(),
            self.ended_at.as_deref().unwrap_or(""),
        ])
    }
    /// The turn's outcome and its cost on one light line at the left margin:
    /// `✻ Nailed it · 2 轮 · 2 工具 · 32.7s · 2.60K tokens · 97% cached`. It used to
    /// be a full-width captioned rule (`───── … ─────`), but a transcript of turns
    /// drew a screen full of ─ boundaries; the glyph and the dim carry the boundary
    /// now, closer to `✻ Crunched for …`.
    ///
    /// The cost rides that same line because its end is exactly where a person asks
    /// "what did that take". It is the *last* thing added and the first dropped: the
    /// line is built widest-first and falls back to the outcome alone, with whatever
    /// did not fit going under it, wrapped. The cause of a failed turn is never on
    /// that line: it hangs directly under the outcome (`⎿`), before the figures.
    fn lines(&self, ctx: &RenderCtx) -> Vec<Line> {
        // A turn you stopped yourself closes at the foot of the conversation,
        // not here: the dim `✻ 已中断 · …` line the tail draws carries it
        // (`live::stopped_note`, driven by `moment.interrupted`), so the
        // transcript drops the centered separator for a cancel rather than draw
        // a boundary that line already draws.
        let changes = self
            .stats
            .files
            .and_then(|files| files.line(ctx.width as usize));
        if matches!(self.stop, StopReason::Cancelled) {
            return changes.into_iter().collect();
        }
        let w = ctx.width;
        let caps = Caps::default();
        let (mark, mut said, style) = turn_end_note(self.stop, self.done_index, self.open_items);
        // The service did nothing wrong: the conversation outgrew the window.
        if self.stop == StopReason::ProviderError
            && self
                .error
                .as_deref()
                .is_some_and(crate::provider_notice::advises_context_full)
        {
            said = t(Msg::StopContextFull).into_owned();
        }
        let clean = matches!(self.stop, StopReason::Stopped) && self.open_items == 0;
        let open_items_stop = matches!(self.stop, StopReason::Stopped) && self.open_items > 0;
        // When it ended rides beside the word for a clean finish
        // (`✻ Nailed it 21:42 · 12.5s · …`). Every other outcome's words are a
        // sentence — a cause, what to do next — and a time glued to its end reads
        // as part of it, so there the time leads the figures instead.
        // A stop that left the list open reads the same way, its word `停下`.
        let short = match &self.ended_at {
            Some(at) if clean => format!("{} {said} {at}", caps.g(mark)),
            Some(at) if open_items_stop => format!("{} {}", caps.g(mark), t(Msg::StopAt { at })),
            _ => format!("{} {said}", caps.g(mark)),
        };
        let lead = self
            .ended_at
            .as_ref()
            .filter(|_| !clean && !open_items_stop);

        // Under the rule, in the order they are worth reading: the cost first
        // (it is about this turn), then the cause of a failure. The cache ratio
        // rides only a clean stop, the way tuix drops it from a failed turn.
        let mut under: Vec<String> = Vec::new();
        let mut caption = short;
        // 停下但清单还没做完:它**不是失败**,所以没有理由把缓存命中藏起来 —— 藏它是
        // 给失败那几种留的规矩(命中率挨着一个错误读,像是那个错误的一部分)。
        let with_cached = clean || open_items_stop;
        let stats = match (lead, self.stats.caption(with_cached)) {
            (Some(at), Some(stats)) => Some(format!("{at} · {stats}")),
            (Some(at), None) => Some(at.clone()),
            (None, stats) => stats,
        };
        if let Some(stats) = stats {
            let wider = format!("{caption} · {stats}");
            if crate::el::caption_fits(&wider, w as usize) {
                caption = wider;
            } else {
                under.push(stats);
            }
        }

        // A light, left-aligned line rather than a full-width captioned rule: a
        // screen of ─ boundaries reads as noise, and a turn's end is already set
        // apart by its outcome glyph and the dim of its cost. The mark and the
        // figures ride at the margin the way the rule's caption did, minus the
        // rule — nearer `✻ Crunched for …` than `───── ✓ Done ─────`.
        // The transcript already separates this block from the reply above.
        let mut out = Vec::new();
        if let Some(changes) = changes {
            out.extend([changes, Line::empty()]);
        }
        out.push(Line::styled(width::take_width(&caption, w as usize), style));
        // The cause hangs directly under the line that names the outcome, the
        // way a tool's result hangs under its call (`⎿`), in the ordinary ink:
        // the outcome above is the one thing in alarm colour. A paragraph of red
        // read as a different screen from everything around it, and a long
        // provider sentence wrapped there was a block of it. Wrapped to the
        // width however long it is, so a cause is never cut to nothing. Before
        // the figures, which are what it cost and not why it stopped.
        if let Some(error) = &self.error {
            let gutter = format!("  {} ", caps.g(Glyph::Gutter));
            out.extend(wrapped(error, w, Style::new(), &gutter));
        }
        // 账用中性色画:那行数字是历史,不是"哪里不对"—— 报警色只管上面那句话。
        for line in under {
            out.extend(wrapped(&line, w, muted(), "  "));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn idle_poll_only_folds_the_exact_clamp_notice_for_this_wait() {
        use super::{Outcome, ToolCallBlock};
        use atomcode_capabilities::tools::bash::BashPollTool;
        let idle = |wait: u64, text: String| {
            ToolCallBlock::pending(
                "poll",
                "bash_poll",
                serde_json::json!({"job_id":"bg-1", "wait_ms": wait}).to_string(),
            )
            .with(Outcome::Ok(text))
            .idle_poll_job()
        };
        let note = BashPollTool::wait_clamp_notice(u64::MAX).unwrap();
        let running = format!("{note}status: running");
        assert_eq!(idle(u64::MAX, running.clone()).as_deref(), Some("bg-1"));
        assert_eq!(idle(0, running.clone()), None);
        assert_eq!(idle(u64::MAX - 1, running), None);
        assert_eq!(
            idle(u64::MAX, format!("{note}new output\nstatus: running")),
            None
        );
        assert_eq!(
            idle(u64::MAX, format!("{note}status: exited (code 0)")),
            None
        );
    }

    /// A stamp from another day says which day: a bare `HH:MM` would read
    /// yesterday's afternoon as today's.
    ///
    /// **The comparison moment is given, not taken.** A stamp read from the
    /// clock and compared against a second reading of the clock would fall
    /// across local midnight now and then, and the test would go red for a
    /// reason that has nothing to do with what it checks.
    #[test]
    fn a_stamp_from_another_day_carries_the_date() {
        let noon = chrono::Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .expect("noon is a time")
            .and_local_timezone(chrono::Local)
            .single()
            .expect("noon is one moment");
        let yesterday = noon - chrono::Duration::days(1);
        let at = yesterday.timestamp_millis() as u64;
        let now = noon.timestamp_millis() as u64;
        let said = super::clock_of_with_date_against(at, now).expect("a real stamp reads");
        assert!(
            said.contains(&yesterday.format("%m-%d").to_string()),
            "the date is what tells two moments apart: {said}"
        );
        assert!(
            said.ends_with(&yesterday.format("%H:%M").to_string()),
            "{said}"
        );
    }

    /// Today's stamp keeps the bare time — the date would be noise.
    #[test]
    fn a_stamp_from_today_is_just_the_time() {
        let noon = chrono::Local::now()
            .date_naive()
            .and_hms_opt(12, 0, 0)
            .expect("noon is a time")
            .and_local_timezone(chrono::Local)
            .single()
            .expect("noon is one moment");
        let at = noon.timestamp_millis() as u64;
        assert_eq!(
            super::clock_of_with_date_against(at, at),
            super::clock_of(at),
            "same day, same reading"
        );
    }

    /// A stamp that carried no time reads as no time, in both helpers.
    #[test]
    fn a_stamp_with_no_time_reads_as_no_time() {
        assert_eq!(super::clock_of_with_date(0), None);
        assert_eq!(super::clock_of(0), None);
    }

    /// A clock that could not be read is not the epoch.
    ///
    /// `now == 0` means "no now" — comparing a stamp against 1970 would call
    /// every job "another day", and the date would be wrong for all of them,
    /// silently.
    #[test]
    fn a_comparison_against_no_clock_reads_as_no_date() {
        let stamp = 1_758_000_000_000;
        assert_eq!(
            super::clock_of_with_date_against(stamp, 0),
            None,
            "no clock to compare against means no date to add"
        );
    }

    #[test]
    fn flatten_matches_whitespace_join_for_empty_and_unicode_input() {
        let pieces = [
            "", "word", "中文", " ", "\t\r\n", "\u{a0}", "\u{2003}", "\u{200b}",
        ];
        for a in pieces {
            for b in pieces {
                for c in pieces {
                    let input = format!("{a}{b}{c}");
                    assert_eq!(
                        flatten(&input),
                        input.split_whitespace().collect::<Vec<_>>().join(" "),
                        "{input:?}"
                    );
                }
            }
        }
    }

    /// A `!` command is echoed `! cmd`, not `❯ !cmd`; what it printed hangs on
    /// the `⎿` gutter, the rows after the first set in under it; and a command
    /// that printed nothing says so in Claude Code's words, on the gutter.
    #[test]
    fn a_bang_command_reads_like_claude_code_s() {
        let ctx = RenderCtx::bare(60);
        let plain = |lines: Vec<Line>| lines.iter().map(|l| l.plain()).collect::<Vec<_>>();
        let echo = plain(ShellSaid("rm -rf x.html".into()).lines(&ctx));
        assert!(echo[0].starts_with("! rm -rf x.html"), "{echo:?}");

        let out = plain(
            ShellOutput {
                lines: vec!["a".into(), "b".into()],
                ..ShellOutput::default()
            }
            .lines(&ctx),
        );
        assert_eq!(out[0].trim_end(), "  ⎿ a");
        assert_eq!(out[1].trim_end(), "    b");

        let nothing = plain(
            ShellOutput {
                tail: Some(t(Msg::ShellSaidNothing).into_owned()),
                ..ShellOutput::default()
            }
            .lines(&ctx),
        );
        assert_eq!(
            nothing[0].trim_end(),
            format!("  ⎿ {}", t(Msg::ShellSaidNothing))
        );

        // And it closes the way a turn does: `✻ Done 10:38 · 12.4s`, nothing
        // about rounds or tokens — no model was asked anything.
        let done = plain(
            ShellDone {
                ended_at: Some("10:38".into()),
                elapsed_ms: 12_400,
            }
            .lines(&ctx),
        );
        assert_eq!(done, vec!["✻ Done 10:38 · 12.4s".to_string()]);
    }
    use super::*;

    /// A member's report as the team sends it, both ways: a `tell_parent`
    /// message, and the line the team writes when a turn ends without one —
    /// the shape that reached a screen as `[small-crates-api finished turn 1:
    /// Stopped] I could not reach …`.
    #[test]
    fn a_member_report_is_read_without_what_the_team_wraps_it_in() {
        assert_eq!(member_report_body("scout", "[scout] found it"), "found it");
        let ended = "[scout finished turn 1: Stopped]\n结论:**两处**都是死代码。\n## 细节";
        assert_eq!(
            member_report_body("scout", ended),
            "结论:**两处**都是死代码。\n## 细节"
        );
        assert_eq!(member_turn_end("scout", ended), Some("Stopped"));
        assert_eq!(
            member_turn_end("scout", "[scout finished turn 3: Cancelled]\n"),
            Some("Cancelled")
        );
        assert_eq!(member_turn_end("scout", "[scout] found it"), None);
        // Someone else's name is not this member's wrapper.
        assert_eq!(member_report_body("scout", "[other] x"), "[other] x");
    }

    /// One plain sentence for the panel: markdown marks gone, the first
    /// sentence kept, a heading or a table rule never taken for the words.
    #[test]
    fn a_report_s_gist_is_its_first_sentence_in_plain_words() {
        assert_eq!(
            report_gist("结论:**这套是死代码**。其余都有消费者。\n## 1. importer"),
            "结论:这套是死代码。"
        );
        assert_eq!(report_gist("## Method\n- found `x` here"), "Method");
        assert_eq!(
            report_gist("\n|---|---|\n| a | b |"),
            "a b",
            "a table's rule is not a sentence"
        );
        assert_eq!(report_gist("Done. Two items left."), "Done.");
        assert_eq!(report_gist(""), "");
    }

    /// A goal met is good news — a success-green `✓`, the words in the plain
    /// colour — and one that stopped undecided is a caution in the warning
    /// colour. Neither is the error red it used to come out in.
    #[test]
    fn goal_end_reports_the_frozen_total_without_inventing_missing_time() {
        let mut block = GoalEndedBlock {
            usage: None,
            condition: "finish".into(),
            met: true,
            elapsed_ms: None,
        };
        let ctx = RenderCtx::bare(160);
        assert!(!block.lines(&ctx)[0].plain().contains("耗时"));
        let before = block.content_hash();
        block.elapsed_ms = Some(1_172_000);
        assert!(block.lines(&ctx)[0].plain().contains("耗时 19m32s"));
        assert_ne!(before, block.content_hash());
    }

    #[test]
    fn a_goal_end_is_drawn_as_news_not_as_an_error() {
        let ctx = RenderCtx::bare(80);
        let met = GoalEndedBlock {
            usage: None,
            condition: "测试全绿".into(),
            met: true,
            elapsed_ms: None,
        }
        .lines(&ctx);
        assert!(met[0].plain().starts_with("✓ "), "{:?}", met[0].plain());
        assert!(met[0].plain().contains("测试全绿"));
        assert_eq!(met[0].spans[0].style, ok());
        assert_eq!(met[0].spans[1].style, Style::new());

        let undecided = GoalEndedBlock {
            usage: None,
            condition: "测试全绿".into(),
            met: false,
            elapsed_ms: None,
        }
        .lines(&ctx);
        let warn = Style::new().fg(Color::role(Role::Warning));
        assert!(undecided[0].plain().starts_with("⚠ "));
        assert_eq!(undecided[0].spans[0].style, warn);
        assert_eq!(undecided[0].spans[1].style, warn);
        for line in met.iter().chain(&undecided) {
            for span in &line.spans {
                assert_ne!(span.style, bad(), "never the error colour");
            }
        }
    }

    /// A finished step is one grey row — its reason — so that what the model says
    /// is the bright thing on the screen. In flight it is in the terminal's own
    /// ink, and once it has run a while the row under it says what is running.
    #[test]
    fn a_finished_step_is_one_grey_row_and_a_slow_one_says_what_it_runs() {
        let ctx = crate::block::RenderCtx::bare(100);
        let call = || {
            ToolCallBlock::pending(
                "c",
                "bash",
                r#"{"intent":"看 e2e 测试的用例结构","command":"grep -n test crates/x/tests/e2e.rs"}"#,
            )
        };
        // Wrapping lays a row out word by word; every word after the lead is judged.
        let words = |row: &Line, lead: &str| -> Vec<Style> {
            row.spans
                .iter()
                .filter(|s| !s.text.trim().is_empty() && !lead.contains(s.text.trim()))
                .map(|s| s.style)
                .collect()
        };
        let done = call()
            .with(Outcome::Ok("3 lines".into()))
            .summary_lines(&ctx);
        assert_eq!(done.len(), 1, "{done:?}");
        assert!(
            done[0].plain().ends_with("看 e2e 测试的用例结构"),
            "{done:?}"
        );
        assert!(
            words(&done[0], "●").iter().all(|s| *s == muted()),
            "{done:?}"
        );

        let quick = call().summary_lines(&ctx);
        assert_eq!(quick.len(), 1, "a step just begun adds no row: {quick:?}");
        assert!(
            words(&quick[0], "●").iter().all(|s| *s == tool()),
            "{quick:?}"
        );

        let mut slow = call();
        slow.waited = Some(6);
        let slow = slow.summary_lines(&ctx);
        assert_eq!(slow.len(), 2, "{slow:?}");
        assert!(slow[1].plain().contains("$ grep -n test"), "{slow:?}");
        assert!(
            words(&slow[1], "⎿").iter().all(|s| *s == fold()),
            "{slow:?}"
        );
    }

    /// The tool that ran it has nothing to report, so the row does.
    #[test]
    fn a_command_that_failed_is_red_and_says_how_wherever_it_ran() {
        let _locale = crate::i18n::test_lock();
        let ctx = crate::block::RenderCtx::bare(100);
        let ran = |name: &str, output: &str| {
            ToolCallBlock::pending("c", name, r#"{"command":"make","intent":"构建"}"#)
                .with(Outcome::Ok(output.into()))
        };
        for (output, said) in [
            ("FAILED_OUTPUT\n[exit code 7]", "退出码 7"),
            ("[process terminated by signal]", "失败"),
        ] {
            let step = ran("bash", output);
            assert!(step.is_failed());
            let row = &step.summary_lines(&ctx)[0];
            assert_eq!(row.spans[0].style, bad());
            assert!(row.plain().contains(said), "{}", row.plain());
            assert!(step.reading_text(&ctx).starts_with('✗'));
            let mut tally = Tally::default();
            tally.add(&step);
            assert!(tally
                .line(tally.dot(), false, 100)
                .plain()
                .contains("1 步失败"));
        }
        let failed = ran("bash", "[exit code 7]");
        assert!(failed.is_done_over_by(&failed), "the same again");
        assert!(!failed.is_done_over_by(&ran("bash", "ok")), "it worked");
        assert!(!failed.is_done_over_by(&ran("bash", "[exit code 8]")));
        // Not a failure, and not a command.
        for fine in [
            ran("bash", "[exit code 1: no match or false, not a failure]"),
            ran("read_file", "[exit code 7]"),
        ] {
            assert!(!fine.is_failed());
            assert_eq!(fine.summary_lines(&ctx)[0].spans[0].style, ok());
        }
    }

    /// How a step went is a colour, the same on its own row and on the row of the
    /// run it is in.
    #[test]
    fn the_dot_is_green_when_it_worked_and_red_when_it_failed() {
        let _locale = crate::i18n::test_lock();
        let ctx = crate::block::RenderCtx::bare(100);
        let call = |name: &str, outcome| {
            ToolCallBlock::pending("c", name, r#"{"intent":"看一下"}"#).with(outcome)
        };
        let worked = call("read_file", Outcome::Ok("fine".into()));
        let failed = call("bash", Outcome::Failed("boom".into()));
        for (step, style) in [(&worked, ok()), (&failed, bad())] {
            let dot = &step.summary_lines(&ctx)[0].spans[0];
            assert_eq!((dot.text.trim(), dot.style), ("●", style));
        }
        // Read as text there is no colour, so the shape says it.
        assert!(worked.reading_text(&ctx).starts_with('✓'));
        assert!(failed.reading_text(&ctx).starts_with('✗'));
        // A command left in the background worked once it has ended, not before.
        let mut job = call("bash_start", Outcome::Ok("bg-1".into()));
        for (state, mark) in [
            (Job::Running, '●'),
            (Job::Left, '●'),
            (Job::Exited(0), '✓'),
            (Job::Exited(2), '✗'),
        ] {
            job.job = Some(state);
            assert!(job.reading_text(&ctx).starts_with(mark), "{state:?}");
        }

        let mut tally = Tally::default();
        for _ in 0..3 {
            tally.add(&worked);
        }
        let row = tally.line(tally.dot(), false, 100);
        assert_eq!(row.plain(), "● 查看文件 3 次 ▸");
        assert_eq!(row.spans[0].style, ok());
        tally.add(&failed);
        tally.add(&call("grep", Outcome::Ok("fine".into())));
        tally.add(&call("something_else", Outcome::Ok("fine".into())));
        let row = tally.line(tally.dot(), true, 100);
        assert_eq!(
            row.plain(),
            "● 查看文件 3 次 · 搜索 1 次 · 运行命令 1 次 · 其他 1 步 · 1 步失败 ▾"
        );
        assert_eq!(row.spans[0].style, bad());
        for w in 0..60 {
            assert!(
                tally.line(tally.dot(), false, w).width() <= w as usize,
                "{w}"
            );
        }
    }

    /// A known tool called without its subject names nothing, rather than
    /// pouring its payload (a whole file, for a write) into the row; an unknown
    /// tool keeps its arguments as the only clue, capped.
    #[test]
    fn a_missing_subject_is_not_replaced_by_the_payload() {
        let content = "x\n".repeat(400);
        let args = serde_json::json!({ "content": content }).to_string();
        assert_eq!(subject_of_within("write_file", &args, None), "");
        assert_eq!(subject_of_within("bash", r#"{"timeout":5}"#, None), "");

        let unknown = serde_json::json!({ "code": "y".repeat(300) }).to_string();
        let shown = subject_of_within("mcp__playwright__browser_run_code", &unknown, None);
        assert!(shown.ends_with('…'), "{shown}");
        assert!(width::str_width(&shown) <= RAW_SUBJECT_MAX, "{shown}");
        let short = subject_of_within("mcp__x__y", r#"{"regex":"a|b"}"#, None);
        assert!(short.contains("a|b") && !short.ends_with('…'), "{short}");

        // Under a reason the call still says which tool it was.
        let with_reason = serde_json::json!({ "intent": "写一个脚本", "content": "x" }).to_string();
        let drawn: Vec<String> = ToolCallBlock::pending("c", "write_file", &with_reason)
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(drawn.iter().any(|l| l.contains("写一个脚本")), "{drawn:?}");
        assert!(
            drawn
                .iter()
                .any(|l| l.contains(&display_tool_name("write_file"))),
            "the tool is named: {drawn:?}"
        );

        // And a subject that is there is still shown whole.
        assert_eq!(
            subject_of_within("write_file", r#"{"file_path":"a.rs","content":"x"}"#, None),
            "a.rs"
        );
    }

    fn ended(stop: StopReason, open_items: usize) -> String {
        TurnEndBlock {
            stop,
            error: None,
            stats: TurnStats {
                files: None,
                steps: 1,
                prompt: 2_700,
                completion: 50,
                cached: 2_646,
                tools: 0,
                elapsed_ms: 12_500,
            },
            done_index: 1,
            open_items,
            ended_at: Some("21:42".into()),
        }
        .lines(&RenderCtx::bare(200))
        .iter()
        .map(Line::plain)
        .collect::<Vec<_>>()
        .join("\n")
    }

    /// 一张问道的卡:画出来的是**全文**,不是被压成一行的那句。
    ///
    /// 审批就是这张卡。答完之后,唯一另一处存着完整命令的面板(问它的那张)已经没了,
    /// 所以一条 heredoc 命令的正文必须留在这里 —— 这一条判的就是它没被切掉。
    #[test]
    fn an_ask_card_shows_the_whole_command_not_just_its_first_line() {
        let card = ChoiceBlock {
            question: "bash  cd /w && git commit -F - <<'EOF'\n说明正文第一行\n说明正文第二行\nEOF"
                .into(),
            options: vec!["本会话允许".into()],
            answer: Some("本会话允许".into()),
        };
        let ctx = RenderCtx::bare(200);
        let shown = card
            .lines(&ctx)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");

        assert!(shown.contains("git commit -F - <<'EOF'"), "{shown}");
        assert!(
            shown.contains("说明正文第二行"),
            "命令的正文在里面(它只在问它的那张面板里有过,而那张面板已经没了):\n{shown}"
        );
        assert!(shown.contains("本会话允许"), "答案那一行也还在:\n{shown}");
    }

    /// A clean finish says when it ended, beside its word, and then how long it
    /// took — `✻ Nailed it 21:42 · 12.5s · 1 轮 · 0 工具 · … tokens · …% cached`.
    #[test]
    fn a_clean_finish_says_when_it_ended_then_how_long() {
        let line = ended(StopReason::Stopped, 0);
        let rounds = t(Msg::TurnRounds { steps: 1 }).into_owned();
        let tools = t(Msg::TurnTools { tools: 0 }).into_owned();
        assert!(
            line.contains(&format!("Nailed it 21:42 · 12.5s · {rounds} · {tools} · ")),
            "{line}"
        );
        assert!(
            line.contains(" · 本轮缓存 ") && line.ends_with('%'),
            "{line}"
        );
    }

    /// 其他收尾的"话"是一句句子 —— 一个原因、接下来该做什么 —— 所以时间不跟在它后
    /// 面拖:时间领着那串数字。
    #[test]
    fn a_stop_that_is_not_a_finish_leads_its_figures_with_the_time() {
        let line = ended(StopReason::MaxRounds, 0);
        assert!(line.contains(" · 21:42 · 12.5s · "), "{line}");
    }

    /// 清单还有没做完的那种停下:和干净收尾同一种读法的**一行**,词是「停下」不是庆祝词,
    /// 连缓存命中一起 —— 它不是失败,没有理由把命中率藏掉(藏它是给失败那几种留的规矩)。
    /// 没有单独一句"还有 N 项没完成":下面的任务面板已经写着,该不该"继续"交给输入框的提议。
    #[test]
    fn a_stop_with_open_items_is_one_quiet_line_that_says_stopped() {
        let line = ended(StopReason::Stopped, 2);
        let word = t(Msg::StopAt { at: "21:42" }).into_owned();
        assert!(
            line.lines().count() == 1
                && line.contains(&format!(" {word} · "))
                && line.contains("本轮缓存")
                && !line.contains('✻'),
            "一行「— {word} · …」,钟点有词接着、缓存命中也在,不戴收尾的 ✻:\n{line}"
        );
        assert!(!line.contains("没完成"), "{line}");
        let block = TurnEndBlock {
            stop: StopReason::Stopped,
            error: None,
            stats: TurnStats::default(),
            done_index: 1,
            open_items: 2,
            ended_at: Some("21:42".into()),
        };
        let quiet = block.lines(&RenderCtx::bare(200));
        let done = TurnEndBlock {
            open_items: 0,
            ..block
        }
        .lines(&RenderCtx::bare(200));
        assert_eq!(
            quiet[0].spans[0].style, done[0].spans[0].style,
            "the same quiet ink as a clean finish, not the warning colour"
        );
    }

    #[test]
    fn file_totals_precede_the_outcome_with_one_blank_line() {
        let mut block = TurnEndBlock {
            stop: StopReason::Stopped,
            error: None,
            stats: TurnStats::default(),
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let ctx = RenderCtx::bare(100);
        let outcome = block.lines(&ctx);
        assert_eq!(outcome.len(), 1);
        block.stats.files = Some(FileTotals::Measured {
            count: 202,
            added: 7193,
            removed: 924,
            binary: 0,
        });
        let lines = block.lines(&ctx);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].plain().starts_with("  "));
        assert!(lines[0].plain().ends_with("+7193 -924"));
        assert!(lines[1].plain().is_empty());
        assert_eq!(lines[2].plain(), outcome[0].plain());
        assert!(block.lines(&RenderCtx::bare(10))[0].width() <= 10);
        block.stop = StopReason::Cancelled;
        assert_eq!(block.lines(&ctx).len(), 1);
    }

    #[test]
    fn split_vl_caption_pulls_the_recognition_out_of_a_user_message() {
        // Built exactly as the runtime does: the person's words, a blank line,
        // then the VL marker (locale-round-tripped so the test is not a hardcode).
        let said = pt(PMsg::VisionRecognised {
            model: "qwen-vl",
            text: "a long recognised description",
        })
        .into_owned();
        let msg = format!("[Image #1] 这个是啥？\n\n{said}");
        let (before, model, caption) = split_vl_caption(&msg).expect("the caption is split out");
        assert_eq!(before, "[Image #1] 这个是啥？");
        assert_eq!(model, "qwen-vl");
        assert_eq!(caption, "a long recognised description");
        // An ordinary message has none.
        assert!(split_vl_caption("just a question").is_none());
        // A caption with no user words folds to an empty `before`.
        let (before, ..) = split_vl_caption(&said).expect("marker-only splits too");
        assert!(before.is_empty(), "no words before the marker: {before:?}");
        // A person who typed the marker prefix themselves does not steal the
        // split: the runtime's marker is the one appended at the end.
        let decoy = pt(PMsg::VisionRecognised {
            model: "decoy",
            text: "typed by the user",
        })
        .into_owned();
        let real = pt(PMsg::VisionRecognised {
            model: "real-vl",
            text: "the actual recognition",
        })
        .into_owned();
        let msg = format!("quoting {decoy}\n\n{real}");
        let (_, model, caption) = split_vl_caption(&msg).expect("splits at the last marker");
        assert_eq!(
            model, "real-vl",
            "the appended marker wins, not the typed one"
        );
        assert_eq!(caption, "the actual recognition");
    }

    #[test]
    fn a_vl_caption_block_folds_to_one_row_and_opens_to_the_recognition() {
        let block = VlCaptionBlock {
            model: "qwen-vl".into(),
            text: "line one\nline two\nline three".into(),
        };
        let ctx = crate::block::RenderCtx::bare(80);
        // Folded: one row, the `●` head naming the model and the char count.
        let folded = block.summary_lines(&ctx);
        assert_eq!(folded.len(), 1, "folds to a single row: {folded:?}");
        let head = folded[0].plain();
        assert!(head.contains("qwen-vl"), "names the model: {head}");
        assert!(
            !head.contains("line two"),
            "the body is hidden when folded: {head}"
        );
        // The dot carries the outcome: green for a good recognition.
        assert_eq!(
            folded[0].spans[0].style.fg,
            Some(Color::role(crate::theme::Role::Success)),
            "the ● is green: {:?}",
            folded[0].spans[0]
        );
        // Open: the head plus the recognised text.
        let open = block.lines(&ctx);
        assert!(open.len() > 1, "opens to more than the head: {open:?}");
        assert!(
            open.iter().any(|l| l.plain().contains("line two")),
            "the recognition is there when opened"
        );
    }

    #[test]
    fn empty_instructions_are_yellow_but_unreadable_instructions_stay_red() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = wctx(160, false);
        for (bytes, role) in [
            (b" ".as_slice(), Role::Warning),
            (b"\xff".as_slice(), Role::Error),
        ] {
            std::fs::write(dir.path().join("AGENTS.md"), bytes).unwrap();
            let loaded = atomcode_capabilities::instructions::load_instructions(
                &dir.path().join("home"),
                dir.path(),
            );
            let block = CommandSaid {
                text: loaded.warnings().pop().unwrap(),
                refused: true,
            };
            let color = Some(Color::role(role));
            assert_eq!(block.summary(&ctx).spans[0].style.fg, color);
            assert!(block
                .lines(&ctx)
                .iter()
                .flat_map(|row| &row.spans)
                .any(|span| span.text.contains("selected instruction") && span.style.fg == color));
        }
    }

    /// An address a command says is a link on every row it wraps onto.
    ///
    /// Found at a real terminal: an MCP sign-in's authorization URL, wider than
    /// the screen, was cut into rows a selection copies with the breaks in them
    /// — a link that no longer opens. As a hyperlink each piece carries the
    /// whole address, so a click opens it however it wrapped.
    #[test]
    fn an_address_a_command_says_is_a_link_on_every_row_it_wraps_onto() {
        let url = "https://mcp.linear.app/authorize?response_type=code&client_id=2aRtnaX2z9oqKLsZ&state=fdd43d4a-a686-4a8e-a010-2daa9a3cce54";
        let said = CommandSaid {
            text: format!("浏览器没有打开的话,复制这个链接去打开:{url}"),
            refused: false,
        };
        let lines = said.lines(&wctx(40, false));
        let linked: Vec<&Span> = lines
            .iter()
            .flat_map(|line| line.spans.iter())
            .filter(|span| span.link.is_some())
            .collect();
        assert!(lines.len() > 2, "the address wrapped: {lines:?}");
        assert!(
            linked.iter().all(|span| span.link.as_deref() == Some(url)),
            "every piece links to the whole address"
        );
        let pieces: String = linked.iter().map(|span| span.text.as_str()).collect();
        assert_eq!(
            pieces, url,
            "the linked pieces are the address, and all of it"
        );
        assert!(
            lines
                .iter()
                .all(|line| width::str_width(&line.plain()) <= 40),
            "no row runs past the width"
        );
        // And a line with no address is left as it was.
        let plain = CommandSaid {
            text: "没有地址的一句话".into(),
            refused: false,
        };
        assert!(plain
            .lines(&wctx(40, false))
            .iter()
            .all(|line| line.spans.iter().all(|span| span.link.is_none())));
    }

    /// A two-column row (`/help`, `/keys`) too wide for the screen wraps under
    /// its own description column, not back at the left edge; the name stays on
    /// the first row with its description beside it.
    #[test]
    fn a_wide_table_row_wraps_under_its_description() {
        let said = CommandSaid {
            text: "  ── 输入 ──\n    Ctrl+R          搜索这个项目里以前打过的东西；继续打字缩小范围，再按往更老翻，Enter 接受，Esc 还回草稿\n    Up / Down       浏览历史".into(),
            refused: false,
        };
        let rows: Vec<String> = said
            .lines(&wctx(60, false))
            .iter()
            .map(|line| line.plain())
            .collect();
        let first = rows
            .iter()
            .position(|row| row.contains("Ctrl+R"))
            .unwrap_or_else(|| panic!("{rows:#?}"));
        let column = width::str_width(rows[first].split_once("搜索").unwrap().0);
        let continued: Vec<&String> = rows[first + 1..]
            .iter()
            .take_while(|row| !row.contains("Up / Down"))
            .collect();
        assert!(!continued.is_empty(), "the row wrapped: {rows:#?}");
        for row in &continued {
            assert_eq!(
                row.len() - row.trim_start().len(),
                column,
                "a continuation starts under the description: {rows:#?}"
            );
        }
        assert!(
            rows.iter().all(|row| width::str_width(row) <= 60),
            "{rows:#?}"
        );
        let short = rows.iter().find(|row| row.contains("Up / Down")).unwrap();
        assert!(
            short.contains("浏览历史"),
            "a short row stays on one line: {short:?}"
        );
        // A sentence is not a table, even with a double space in it.
        assert_eq!(table_column("没有缩进的  一句话"), None);
        assert_eq!(table_column("    只有名字"), None);
    }

    /// The first-launch keys line sits at the foot of the welcome, under the
    /// working directory and the model, dim and without a bullet — an aside,
    /// not news standing over the block.
    #[test]
    fn a_welcome_note_sits_under_the_working_directory_and_the_model() {
        let mut block = welcome();
        block.note = Some("按键提示:全部按键见 /keys".into());
        let lines = block.lines(&crate::block::RenderCtx::bare(100));
        let rows: Vec<String> = lines.iter().map(|l| l.plain()).collect();
        let at = |needle: &str| {
            rows.iter()
                .position(|r| r.contains(needle))
                .unwrap_or_else(|| panic!("`{needle}` is drawn: {rows:#?}"))
        };
        let note = at("/keys");
        assert!(
            note > at(&block.cwd),
            "under the working directory: {rows:#?}"
        );
        if let Some(model) = block.model.clone() {
            assert!(note > at(&model), "and under the model: {rows:#?}");
        }
        let span = lines[note]
            .spans
            .iter()
            .find(|s| s.text.contains("/keys"))
            .expect("the note's text");
        assert_eq!(span.style.fg, Some(Color::role(Role::Muted)), "dim");
        assert!(!rows[note].contains(crate::caps::Caps::default().g(Glyph::Bullet)));

        // And it is part of what the block says.
        let bare = welcome();
        assert_ne!(block.content_hash(), bare.content_hash());
    }

    fn welcome() -> WelcomeBlock {
        WelcomeBlock {
            cwd: "~/proj".into(),
            model: Some("a-model".into()),
            version: "9.9.9",
            heading: "上手提示".into(),
            tips: vec![
                ("/resume".into(), "接着上次".into()),
                ("/help".into(), "列出所有命令".into()),
            ],
            brand: std::sync::Arc::new(Brand::default()),
            note: None,
            model_setup: None,
            season: None,
        }
    }

    #[test]
    fn a_holiday_adds_a_small_decoration_and_takes_nothing_away() {
        let _locale = crate::i18n::test_lock();
        let plain = welcome();
        let festive = WelcomeBlock {
            season: Some(crate::festive::Season::NewYear),
            ..welcome()
        };
        assert_ne!(plain.content_hash(), festive.content_hash());
        for width in [12, 32, 60, 100, 200] {
            let before = plain.lines(&wctx(width, true));
            let after = festive.lines(&wctx(width, true));
            assert!(after.len() <= before.len() + 5);
            assert!(after.iter().all(|row| row.width() <= usize::from(width)));
            let kept: Vec<_> = after.iter().map(Line::plain).collect();
            for row in &before {
                // The version moves in from the terminal edge, and session
                // facts are inset to line up with the brand.
                let text = row.plain();
                assert!(
                    kept.iter()
                        .any(|line| line.split_whitespace().eq(text.split_whitespace())),
                    "lost at {width}: {}",
                    row.plain()
                );
            }
        }
    }

    #[test]
    fn festive_welcome_stays_together_on_a_wide_terminal() {
        let _locale = crate::i18n::test_lock();
        for season in [
            crate::festive::Season::NewYear,
            crate::festive::Season::Spring,
        ] {
            let mut block = welcome();
            block.season = Some(season);
            block.tips = vec![
                ("/webui".into(), "在浏览器打开同步会话".into()),
                ("/provider".into(), "添加自定义模型".into()),
                ("/remember".into(), "让它记住一件事".into()),
                ("/loop".into(), "循环执行提示词".into()),
                ("/goal".into(), "为本次会话设定目标".into()),
            ];
            let wide = block.lines(&wctx(230, true));
            let mut with_note = welcome();
            with_note.season = Some(season);
            with_note.tips.clone_from(&block.tips);
            with_note.note = Some("A long release notice ".repeat(7));
            let noted = with_note.lines(&wctx(230, true));
            assert_eq!(wide[..wide.len() - 1], noted[..wide.len() - 1]);

            let greeting = crate::festive::greeting(season);
            let banner = wide.iter().find(|l| l.plain().contains(&greeting)).unwrap();
            let inset = banner.spans[0].width();
            assert!((banner.width() + inset).abs_diff(230) <= 1);
            assert_eq!(
                wide[0].width(),
                wide.iter()
                    .find(|l| l.plain().contains("/webui"))
                    .unwrap()
                    .width()
            );
            let narrow = block.lines(&wctx(90, true));
            assert_eq!(wide.len(), narrow.len());
            for (a, b) in wide.iter().zip(narrow) {
                assert_eq!(a.plain().trim_start(), b.plain().trim_start());
                if !a.spans.is_empty() {
                    assert_eq!(a.width(), b.width() + 70);
                }
            }
            // With full graphics each additional pair takes 18 columns:
            // an 8-cell burst + 1 gap, or a 6-cell lantern + 3 gap, per side.
            let one_pair = match season {
                crate::festive::Season::NewYear => 22,
                crate::festive::Season::Spring => 18,
            };
            for (width, pairs) in [(52, 1), (70, 2), (100, 3), (230, 3)] {
                let ctx = wctx(width, true);
                let mut lines = block.lines(&ctx);
                let expected = width::str_width(&greeting) + one_pair + 18 * (pairs - 1);
                for elapsed in [0, 600, 1500, 2400] {
                    block.animate_opening(&ctx, elapsed, &mut lines);
                    let row = lines
                        .iter()
                        .find(|l| l.plain().contains(&greeting))
                        .unwrap();
                    let inset = row.spans[0].width();
                    assert_eq!(row.width() - inset, expected);
                    assert!((row.width() + inset).abs_diff(width as usize) <= 1);
                }
            }
            for width in [24, 40, 58, 90, 230] {
                let lines = block.lines(&wctx(width, true));
                assert!(lines.iter().all(|line| line.width() <= width as usize));
            }
        }
    }

    #[test]
    fn first_run_holiday_animation_keeps_choices_and_image_stationary() {
        let _locale = crate::i18n::test_lock();
        for season in [
            crate::festive::Season::NewYear,
            crate::festive::Season::Spring,
        ] {
            let block = WelcomeBlock {
                season: Some(season),
                model_setup: Some(crate::model_setup::SetupView::Choose {
                    second: true,
                    expired: false,
                }),
                ..welcome()
            };
            let mut ctx = wctx(180, true);
            ctx.caps.graphics = crate::caps::Graphics::ITerm2;
            let settled = block.lines(&ctx);
            let frame_at = |elapsed| {
                let mut lines = settled.clone();
                block.animate_opening(&ctx, elapsed, &mut lines);
                lines
            };
            let first = frame_at(0);
            let mid = frame_at(600);
            assert_ne!(first, mid);
            assert_ne!(mid, settled);
            assert_eq!(frame_at(2400), settled);
            assert_eq!(frame_at(4400), first);
            assert_eq!(frame_at(8800), first);
            assert_eq!(frame_at(13200), settled);
            let image = settled.iter().find_map(|line| line.image.as_ref()).unwrap();
            assert!(image.rect.x > 50);
            let title = settled
                .iter()
                .position(|line| line.plain().contains(t(Msg::ModelSetupTitle).as_ref()))
                .unwrap();
            assert!(settled[title].plain().starts_with(&" ".repeat(45)));
            for frame in [first, mid] {
                assert_eq!(&frame[title..], &settled[title..]);
                assert_eq!(
                    frame.iter().map(Line::width).collect::<Vec<_>>(),
                    settled.iter().map(Line::width).collect::<Vec<_>>()
                );
                assert_eq!(
                    frame.iter().find_map(|l| l.image.as_ref()).unwrap().rect,
                    image.rect
                );
            }
        }
    }

    #[test]
    fn model_setup_choices_follow_the_welcome_tips_and_directory() {
        let block = WelcomeBlock {
            model_setup: Some(crate::model_setup::SetupView::Choose {
                second: false,
                expired: true,
            }),
            ..welcome()
        };
        for width in [32, 100] {
            let rows = block.lines(&wctx(width, true));
            assert!(rows.iter().all(|row| row.width() <= usize::from(width)));
            let find = |text: &str| {
                rows.iter()
                    .position(|row| row.plain().contains(text))
                    .unwrap()
            };
            let directory = find("~/proj");
            let setup = find(t(Msg::RecoveryTitle).as_ref());
            assert!(find("上手提示") < find("/resume"));
            assert!(find("/resume") < directory && directory < setup);
            assert!(setup < find("1.") && find("1.") < find("2."));
        }
    }

    #[test]
    fn the_setup_authorization_falls_back_to_a_link_in_a_short_terminal() {
        let url = "https://example.test/authorize";
        let shows_qr = |screen_rows| {
            let block = WelcomeBlock {
                model_setup: Some(crate::model_setup::SetupView::Authorize {
                    url: Some(url.into()),
                    screen_rows,
                }),
                ..welcome()
            };
            let lines = lines_of(&block, 80, true);
            assert!(lines.iter().any(|line| line.contains(url)));
            assert!(lines.iter().any(|line| line.contains("Esc")));
            lines
                .iter()
                .any(|line| line.chars().filter(|ch| *ch == '▀').count() > 9)
        };
        assert!(shows_qr(40));
        assert!(!shows_qr(12));
    }

    #[test]
    fn image_welcome_spaces_the_heading_and_shows_a_fifth_tip() {
        let mut block = welcome();
        block.tips = (1..=5)
            .map(|n| (format!("/tip{n}"), "description".into()))
            .collect();
        let pixel_ctx = wctx(100, true);
        let pixel = block.lines(&pixel_ctx);
        let mut image_ctx = pixel_ctx;
        image_ctx.caps.graphics = crate::caps::Graphics::ITerm2;
        let image = block.lines(&image_ctx);
        for (rows, gap, fifth) in [(&pixel, 1, false), (&image, 2, true)] {
            let heading = rows
                .iter()
                .position(|row| row.plain().contains("上手提示"))
                .unwrap();
            let first = rows
                .iter()
                .position(|row| row.plain().contains("/tip1"))
                .unwrap();
            assert_eq!(first - heading, gap);
            assert_eq!(rows.iter().any(|row| row.plain().contains("/tip5")), fifth);
        }
    }

    /// A render context with the two shape bits a caller cares about.
    fn wctx(width: u16, cell_background: bool) -> RenderCtx {
        RenderCtx {
            width,
            caps: crate::block::ShapeCaps {
                unicode: true,
                basic_glyphs: false,
                colors: crate::caps::Colors::Ansi256,
                cell_background,
                graphics: crate::caps::Graphics::None,
                wrap_diff: true,
            },
        }
    }

    #[test]
    fn coloured_notices_are_plain_before_wrapping_and_drag_selection() {
        let plain = "Warning: Running with Administrator privileges.\nThe model may have access to system files.\nConsider running without elevation, inside a scoped working directory.";
        let notice = NoticeBlock {
            detail: format!("\x1b[33m{plain}\x1b[39m\n"),
        };
        let expected = NoticeBlock {
            detail: format!("{plain}\n"),
        };
        for width in 4..=100 {
            let ctx = wctx(width, true);
            let actual_lines = notice.lines(&ctx);
            let expected_lines = expected.lines(&ctx);
            assert_eq!(
                actual_lines.iter().map(Line::plain).collect::<Vec<_>>(),
                expected_lines.iter().map(Line::plain).collect::<Vec<_>>(),
                "width={width}"
            );
            let height = actual_lines.len() as u16;
            for head in [0, width / 2, width - 1] {
                let selection = crate::moment::Selection {
                    anchor: (0, 0),
                    head: (head, height - 1),
                };
                let rect = crate::frame::Rect::new(0, 0, width, height);
                let mut actual = crate::frame::Frame::new(width, height);
                actual.place("notice", rect, actual_lines.clone());
                actual.highlight(&selection);
                let mut expected = crate::frame::Frame::new(width, height);
                expected.place("notice", rect, expected_lines.clone());
                expected.highlight(&selection);
                assert_eq!(crate::ansi::encode(&actual), crate::ansi::encode(&expected));
                assert_eq!(
                    actual.selected_text(&selection),
                    expected.selected_text(&selection)
                );
            }
        }
    }

    #[test]
    fn ssh_xterm_capabilities_show_the_welcome_mascot() {
        let env = |key: &str| (key == "TERM").then(|| "xterm-256color".to_string());
        let caps = crate::caps::Caps::plain();
        let ctx = RenderCtx {
            width: 100,
            caps: crate::block::ShapeCaps {
                colors: crate::caps::colors_for(&env, false),
                wrap_diff: true,
                unicode: crate::caps::unicode_for(&env),
                basic_glyphs: caps.basic_glyphs,
                cell_background: crate::caps::cell_background_for(&env, false, false),
                graphics: crate::caps::Graphics::None,
            },
        };
        let text = welcome()
            .lines(&ctx)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains('▀') || text.contains('▄'), "{text}");
    }

    fn lines_of(block: &WelcomeBlock, width: u16, cell_background: bool) -> Vec<String> {
        block
            .lines(&wctx(width, cell_background))
            .iter()
            .map(Line::plain)
            .collect()
    }

    #[test]
    fn welcome_shows_a_brand_coloured_branch_and_fits_narrow_rows() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join(".git")).unwrap();
        std::fs::write(
            root.path().join(".git/HEAD"),
            "ref: refs/heads/feature/demo\n",
        )
        .unwrap();
        let mut block = welcome();
        block.cwd = root.path().display().to_string();
        let rows = block.lines(&wctx(120, false));
        assert!(rows
            .iter()
            .any(|line| line.plain().contains("[feature/demo]")));
        assert!(rows
            .iter()
            .flat_map(|line| &line.spans)
            .any(
                |span| span.text.contains("[feature/demo]") && span.style == theme::fg(Role::Brand)
            ));
        for width in [20, 40, 80] {
            assert!(lines_of(&block, width, false)
                .iter()
                .all(|line| width::str_width(line) <= width as usize));
        }
    }

    #[test]
    fn welcome_uses_the_picture_only_when_the_terminal_and_brand_allow_it() {
        for protocol in [crate::caps::Graphics::ITerm2, crate::caps::Graphics::Kitty] {
            let mut ctx = wctx(80, true);
            ctx.caps.graphics = protocol;
            let rows = welcome().lines(&ctx);
            let image = rows
                .iter()
                .find_map(|row| row.image.clone())
                .expect("image placement");
            assert_eq!((image.rect.w, image.rect.h), (18, 8));
            assert!(!rows.iter().any(|row| row.plain().contains('▀')));
            ctx.width = 20;
            let narrow = welcome().lines(&ctx);
            assert!(narrow.iter().all(|row| row.image.is_none()));
            assert!(narrow.iter().any(|row| row.plain().contains('▀')));
            ctx.width = 80;
            let mut custom = welcome();
            std::sync::Arc::make_mut(&mut custom.brand)
                .mascot
                .as_mut()
                .unwrap()
                .palette
                .insert('o', 123);
            assert!(custom.lines(&ctx).iter().all(|row| row.image.is_none()));
        }
    }

    #[test]
    fn the_welcome_says_the_four_things_it_has() {
        let all = lines_of(&welcome(), 80, true).join("\n");
        for want in ["AtomCode", "9.9.9", "~/proj", "a-model", "/resume", "/help"] {
            assert!(all.contains(want), "{want} missing from:\n{all}");
        }
    }

    #[test]
    fn the_mascot_is_the_small_orange_cat() {
        // Checked against the shipped value rather than a transcription of it.
        let art = Mascot::default();
        let cells = art.cells();
        for (i, row) in art.rows.iter().enumerate() {
            assert_eq!(
                row.chars().count(),
                cells * 2,
                "row {i} is not {cells} cells of two pixels"
            );
            assert!(
                row.chars()
                    .all(|c| c == '.' || art.palette.contains_key(&c)),
                "row {i} has a legend character the palette does not colour"
            );
        }
        assert_eq!(
            art.palette.get(&'o'),
            Some(&202),
            "orange fur, stated, not a role"
        );
        assert_eq!(art.palette.get(&'e'), Some(&166), "dark-orange eyebrow");
        assert_eq!(art.palette.get(&'w'), Some(&231), "white highlight");
        assert_eq!(art.palette.get(&'k'), Some(&232), "black pupil");
        assert_eq!(art.palette.get(&'.'), None, "transparent, not a colour");

        // What makes the art a cat: one white highlight per eye, eyebrows
        // above them. If the bytes are ever edited, this says what they must keep.
        let eyes = &art.rows[1];
        assert_eq!(eyes.matches('w').count(), 2, "one highlight per eye");
        assert_eq!(
            eyes.matches('e').count(),
            4,
            "an eyebrow per eye, 2 cells wide"
        );
    }

    /// The identity is data: a build that calls itself something else says so,
    /// draws its own art, and the tips still line up beside art of another size.
    ///
    /// This is the one a fork needs. Before it, changing the name meant editing
    /// the layout code and the cell count in three places.
    #[test]
    #[allow(
        clippy::string_slice,
        reason = "test: offset is a `find` on the same line, a char boundary"
    )]
    fn another_build_can_call_itself_something_else() {
        let mine = Brand {
            name: "◆ 龙仔".into(),
            licence: "内部使用".into(),
            mascot: Some(Mascot {
                // Three cells wide rather than nine, to catch a width that was
                // taken from a constant instead of from the art.
                rows: vec!["oo..oo".into(), "..oo..".into()],
                palette: [('o', 40u8)].into_iter().collect(),
            }),
        };
        let block = WelcomeBlock {
            brand: std::sync::Arc::new(mine.clone()),
            note: None,
            model_setup: None,
            ..welcome()
        };
        let all = lines_of(&block, 80, true).join("\n");
        assert!(all.contains("龙仔"), "its own name:\n{all}");
        assert!(all.contains("内部使用"), "its own licence:\n{all}");
        assert!(!all.contains("AtomCode"), "and not ours:\n{all}");
        assert!(!all.contains("MIT"), "nor our licence:\n{all}");

        // Its own colour, and none of the shipped cat's.
        let lines = block.lines(&wctx(80, true));
        let mut colours: Vec<u8> = Vec::new();
        let index = |c: Option<Color>| match c {
            Some(Color::Picture(n)) => Some(n),
            _ => None,
        };
        for span in lines.iter().flat_map(|line| &line.spans) {
            colours.extend(index(span.style.fg));
            colours.extend(index(span.style.bg));
        }
        assert!(colours.contains(&40), "the new art's colour: {colours:?}");
        assert!(!colours.contains(&202), "not the cat's orange: {colours:?}");

        // The tips sit beside art of the new width, not of the old one.
        let tip = lines_of(&block, 80, true)
            .into_iter()
            .find(|line| line.contains("/resume"))
            .expect("a tip");
        let indent = tip[..tip.find("/resume").expect("found")].chars().count();
        assert_eq!(indent, PAD + 3 + 4, "PAD + three cells + the gap: {tip:?}");

        // And a build with no mascot at all draws none.
        let bare = WelcomeBlock {
            brand: std::sync::Arc::new(Brand {
                mascot: None,
                ..mine
            }),
            ..welcome()
        };
        let drawn = lines_of(&bare, 80, true).join("\n");
        assert!(
            !drawn.contains('\u{2580}') && !drawn.contains('\u{2584}'),
            "{drawn}"
        );
    }

    #[test]
    fn the_mascot_states_its_own_colours_rather_than_asking_for_a_role() {
        // It is a picture of an orange cat, not a request for "the brand colour".
        // Written with roles it came out magenta (Brand → xterm 13) and read as a
        // bug: there is no role in the vocabulary that means "orange". So the art
        // carries literal indices, and the gate below is what protects a terminal
        // that cannot show them.
        let lines = welcome().lines(&wctx(80, true));
        // Both pixels, because which one a colour lands on is the art's business:
        // the highlight sits *below* the eyebrow in the same cell (`ew`), so it
        // arrives as a background. Collecting foregrounds only would report the
        // white as missing when it is right there.
        let mut colours: Vec<u8> = Vec::new();
        let mut backgrounds = 0usize;
        for span in lines.iter().flat_map(|line| &line.spans) {
            let index = |c: Option<Color>| match c {
                Some(Color::Picture(n)) => Some(n),
                _ => None,
            };
            if let Some(n) = index(span.style.fg) {
                colours.push(n);
            }
            if let Some(n) = index(span.style.bg) {
                colours.push(n);
                backgrounds += 1;
            }
        }
        for want in [202u8, 166, 231, 232] {
            assert!(
                colours.contains(&want),
                "the palette index {want} never reached a cell: {colours:?}"
            );
        }
        assert!(
            backgrounds > 0,
            "no cell carried a background pixel — two colours per cell is what makes \
             this art possible"
        );
        // Per **span**, not per line: the mascot shares its rows with the tips
        // (two columns), and the tips are roles on purpose. So the claim is about
        // the spans that actually carry block glyphs.
        let glyph_spans: Vec<&Span> = lines
            .iter()
            .flat_map(|line| &line.spans)
            .filter(|span| span.text.contains('\u{2580}') || span.text.contains('\u{2584}'))
            .collect();
        assert!(!glyph_spans.is_empty(), "no mascot spans found");
        assert!(
            !glyph_spans
                .iter()
                .any(|s| matches!(s.style.fg, Some(Color::Role(_)))),
            "the cat must not be drawn from roles"
        );
        // And they do carry the art's own indices.
        assert!(
            glyph_spans
                .iter()
                .all(|s| matches!(s.style.fg, Some(Color::Picture(_)))),
            "every block glyph should carry the picture's index: {glyph_spans:?}"
        );
    }

    #[test]
    fn the_mascot_needs_a_background_and_says_so_by_not_drawing() {
        // tuix's gate, kept exactly: `colors && unicode_symbols && (modern ||
        // jediterm)`. Everything else **draws nothing**, because on a terminal that
        // drops backgrounds the half-block art fragments — and a version that
        // "coped" by filling both pixels with the upper colour drew a solid orange
        // rectangle that looked like a loading placeholder.
        let with = lines_of(&welcome(), 80, true).join("\n");
        assert!(with.contains('▀'), "no mascot at all:\n{with}");

        for (why, ctx) in [
            (
                "no cell background",
                RenderCtx {
                    width: 80,
                    caps: crate::block::ShapeCaps {
                        cell_background: false,
                        ..wctx(80, true).caps
                    },
                },
            ),
            (
                "no colour at all",
                RenderCtx {
                    width: 80,
                    caps: crate::block::ShapeCaps {
                        colors: crate::caps::Colors::None,
                        ..wctx(80, true).caps
                    },
                },
            ),
        ] {
            let all = welcome()
                .lines(&ctx)
                .iter()
                .map(Line::plain)
                .collect::<Vec<_>>()
                .join("\n");
            assert!(
                !all.contains('▀') && !all.contains('▄'),
                "half blocks were drawn with {why} — the art would fragment:\n{all}"
            );
            // And no solid-block stand-in either: that was the bug.
            assert!(!all.contains('█'), "a rectangle is not a cat:\n{all}");
            // The words are still there: only the art is withheld.
            assert!(all.contains("AtomCode") && all.contains("~/proj"), "{all}");
        }
    }

    #[test]
    fn a_console_with_basic_glyphs_still_gets_the_mascot() {
        // A PowerShell window gets the cat Git Bash's mintty got — drawn with
        // `▄` alone, since a GBK console font has no `▀` (it came out as tofu
        // over the cat), and the ground as the ink where the lower pixel is
        // transparent.
        let basic = RenderCtx {
            width: 80,
            caps: crate::block::ShapeCaps {
                unicode: false,
                basic_glyphs: true,
                ..wctx(80, true).caps
            },
        };
        let all = welcome()
            .lines(&basic)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(all.contains('▄'), "{all}");
        assert!(!all.contains('▀'), "no upper half block: {all}");
        let grounded = welcome().lines(&basic).iter().any(|line| {
            line.spans
                .iter()
                .any(|span| span.style.fg == Some(Color::Ground) && span.text.contains('▄'))
        });
        assert!(
            grounded,
            "a top pixel over nothing is drawn over the ground"
        );
    }

    #[test]
    fn native_mouse_startup_notice_is_below_the_directory_and_model() {
        let mut block = welcome();
        block.note = Some("鼠标已交还终端 · 拖选复制、右键粘贴 · Ctrl+T 展开/收起工具输出".into());
        let rows: Vec<_> = block
            .lines(&crate::block::RenderCtx::bare(120))
            .iter()
            .map(Line::plain)
            .collect();
        let cwd = rows.iter().position(|r| r.contains("~/proj")).unwrap();
        let model = rows.iter().position(|r| r.contains("a-model")).unwrap();
        let hint = rows
            .iter()
            .position(|r| r.contains("鼠标已交还终端"))
            .unwrap();
        assert!(hint > cwd && hint > model, "{rows:#?}");
        assert!(rows[hint - 1].trim().is_empty(), "{rows:#?}");
        assert!(rows[hint].contains("Ctrl+T"));
        assert!(!rows[hint].contains("Ctrl+G"));
    }

    /// The welcome's foot can carry two asides — the keys line and the
    /// release's news — one per line.
    #[test]
    fn a_welcome_note_of_two_lines_is_two_lines_under_the_block() {
        let mut block = welcome();
        block.note = Some("按键提示:全部按键见 /keys\n已更新到 v5.2.2:全新架构".into());
        let rows: Vec<String> = block
            .lines(&crate::block::RenderCtx::bare(100))
            .iter()
            .map(|l| l.plain())
            .collect();
        let keys = rows.iter().position(|r| r.contains("/keys")).expect("keys");
        let news = rows
            .iter()
            .position(|r| r.contains("已更新到"))
            .expect("news");
        assert_eq!(news, keys + 1, "{rows:#?}");
        assert!(rows[keys - 1].trim().is_empty(), "{rows:#?}");
        assert!(!rows[keys - 2].trim().is_empty(), "{rows:#?}");
        assert!(rows.iter().all(|r| !r.contains('\n')));
    }

    #[test]
    fn a_terminal_with_no_unicode_gets_no_mascot() {
        let none = RenderCtx {
            width: 80,
            caps: crate::block::ShapeCaps {
                unicode: false,
                ..wctx(80, true).caps
            },
        };
        let all = welcome()
            .lines(&none)
            .iter()
            .map(Line::plain)
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !all.contains('█') && !all.contains('▀'),
            "a grid of tofu is not a picture:\n{all}"
        );
        // The words are still there: only the art needs Unicode.
        assert!(all.contains("AtomCode") && all.contains("~/proj"));
    }

    #[test]
    fn cwd_and_model_land_below_the_tips_and_never_on_top_of_them() {
        // Tuix's bug, kept as a judgement: when the tips are taller than the cat,
        // the spare rows used to land on these two, and one line read `∙ proj`
        // and `set a goal…` at once.
        let lines = lines_of(&welcome(), 80, true);
        let cwd_row = lines
            .iter()
            .position(|l| l.contains("~/proj"))
            .expect("cwd");
        let tip_row = lines
            .iter()
            .position(|l| l.contains("/resume"))
            .expect("tips");
        assert!(
            cwd_row > tip_row,
            "the bullets belong under the block, not beside the tips:\n{lines:#?}"
        );
    }

    #[test]
    fn nothing_that_fits_means_no_block_rather_than_a_blank_one() {
        // A zero-row block still occupies a slot, and `blank_between` would leave a
        // blank row for it — the screen would gain a stray empty line.
        for width in [0u16, 1, 2, 3] {
            assert!(
                welcome().lines(&wctx(width, true)).is_empty(),
                "width {width} fits nothing, so there is no block"
            );
        }
    }

    #[test]
    fn the_welcome_cannot_be_folded_away() {
        assert!(
            welcome().always_open(),
            "its whole point is that it happened"
        );
    }

    #[test]
    fn the_hash_covers_what_it_says_and_not_how_it_draws() {
        assert_eq!(welcome().content_hash(), welcome().content_hash());
        assert_ne!(
            welcome().content_hash(),
            WelcomeBlock {
                model: None,
                ..welcome()
            }
            .content_hash(),
            "a different model is a different block"
        );
    }

    #[test]
    fn no_row_is_wider_than_the_width_it_was_given() {
        // The invariant every block owes the frame, across widths and both shapes
        // of terminal.
        for width in [4u16, 9, 20, 40, 61, 80, 120] {
            for cell_background in [true, false] {
                for line in welcome().lines(&wctx(width, cell_background)) {
                    assert!(
                        line.width() <= width as usize,
                        "at {width} (background={cell_background}): {line:?} is {} cells",
                        line.width()
                    );
                }
            }
        }
    }

    #[test]
    fn an_empty_tip_list_drops_the_whole_column_and_not_just_the_heading() {
        // A heading with nothing under it announces nothing.
        let bare = WelcomeBlock {
            tips: Vec::new(),
            ..welcome()
        };
        let all = lines_of(&bare, 80, true).join("\n");
        assert!(!all.contains("上手提示"), "{all}");
        assert!(all.contains("~/proj"), "the rest is still there: {all}");
    }

    #[test]
    fn the_art_source_is_well_formed() {
        // If the art is ever edited, this says
        // what the reader below assumes.
        let art = Mascot::default();
        let cells = art.cells();
        for (i, row) in art.rows.iter().enumerate() {
            assert_eq!(
                row.chars().count(),
                cells * 2,
                "row {i} is not {cells} cells of two pixels"
            );
            assert!(
                row.chars()
                    .all(|c| matches!(c, '.' | 'o' | 'e' | 'w' | 'k')),
                "row {i} has a legend character nobody draws"
            );
        }
    }

    /// A block as it reaches the screen, as one string.
    fn drawn(block: &dyn Content, w: u16) -> String {
        block
            .lines(&crate::block::RenderCtx::bare(w))
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_failed_turn_keeps_its_cause_on_screen_however_long_it_is() {
        // What a dead network produces: a provider sentence far wider than the
        // screen. Set into the rule it would be dropped whole, and the turn
        // would look like it ended in silence.
        let error = "open failed: error sending request for url \
                     (https://openrouter.ai/api/v1/chat/completions): client error (Connect): \
                     dns error: failed to lookup address information: nodename nor servname provided";
        let block = TurnEndBlock {
            stop: StopReason::ProviderError,
            error: Some(error.into()),
            stats: TurnStats::default(),
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let lines = block.lines(&crate::block::RenderCtx::bare(100));
        let text: String = lines
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("模型服务错误"), "{text}");
        assert!(
            text.contains("nodename nor servname"),
            "the cause must reach the screen:\n{text}"
        );
        assert!(
            lines.len() > 1,
            "wider than the rule means wrapped under it"
        );
        for line in &lines {
            assert!(line.width() <= 100, "{:?}", line.plain());
        }

        // A short cause hangs under the outcome too, the way a result hangs
        // under its call — in the ordinary ink, the outcome above being the one
        // thing in alarm colour.
        let short = TurnEndBlock {
            stop: StopReason::ProviderError,
            error: Some("quota reached".into()),
            stats: TurnStats::default(),
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let lines = short.lines(&crate::block::RenderCtx::bare(100));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].plain().contains("模型服务错误"));
        assert!(!lines[0].plain().contains("quota reached"));
        assert_eq!(lines[1].plain().trim_end(), "  ⎿ quota reached");
        let cause = lines[1]
            .spans
            .iter()
            .find(|s| s.text.contains("quota"))
            .expect("the cause");
        assert_ne!(
            cause.style.fg, lines[0].spans[0].style.fg,
            "the cause is not in the outcome's alarm colour"
        );
    }

    /// The reason a turn stopped is a value, and a person reads words. This is
    /// the regression: a turn the loop's own fuse ended was drawn as
    /// `✓ RunawayFuse` — a success mark on a turn that was cut short, and a Rust
    /// identifier where the words belong.
    #[test]
    fn a_stop_reason_is_spoken_not_printed() {
        let drawn = |stop: StopReason| {
            TurnEndBlock {
                stop,
                error: None,
                stats: TurnStats::default(),
                done_index: 0,
                open_items: 0,
                ended_at: None,
            }
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n")
        };

        // Three different ways to be cut short, and three different things a
        // person would do about them — so three different sentences. They were
        // one sentence about a round budget until someone went looking for a
        // round budget that was not what stopped them.
        let cut_short = [
            StopReason::MaxRounds,
            StopReason::StoppedByPolicy,
            StopReason::RunawayFuse,
        ];
        for stop in cut_short {
            let text = drawn(stop);
            assert!(text.contains("已中断"), "{text}");
            assert!(
                !text.contains(&format!("{stop:?}")),
                "no variant name on the screen: {text}"
            );
        }
        let said: Vec<String> = cut_short.into_iter().map(drawn).collect();
        assert!(
            said[0].contains("轮数"),
            "the round budget is the one that is about rounds: {}",
            said[0]
        );
        assert!(
            !said[1].contains("轮数") && !said[2].contains("轮数"),
            "and the other two are not, whatever the loop calls them: {said:?}"
        );
        assert!(
            said[2].contains("执行循环安全上限"),
            "the fuse identifies the safety limit: {}",
            said[2]
        );
        assert_eq!(
            said.iter().collect::<std::collections::BTreeSet<_>>().len(),
            3,
            "three reasons, three sentences: {said:?}"
        );

        let internal = drawn(StopReason::InternalError);
        assert!(internal.contains("内部错误"), "{internal}");
        let unsound = drawn(StopReason::InvariantViolated);
        assert!(
            unsound.contains("不宜再续"),
            "a broken invariant is not a failed request: {unsound}"
        );

        let clean = drawn(StopReason::Stopped);
        assert!(
            // The clean end rotates through `DONE_LABELS`; index 0 is `Done`.
            clean.contains("Done") && !clean.contains("Stopped"),
            "{clean}"
        );

        // A turn you stopped yourself draws no separator at all: it closes on the
        // dim `已中断` line at the conversation's foot instead (see
        // `live::stopped_note`), so
        // the transcript block is empty. Its label still exists for that line —
        // `turn_end_note` below proves the mark — it just is not drawn here.
        let cancelled = drawn(StopReason::Cancelled);
        assert!(
            cancelled.trim().is_empty(),
            "a cancel closes on the composer, not a transcript separator: {cancelled:?}"
        );

        let failed = drawn(StopReason::ProviderError);
        assert!(failed.contains("模型服务错误"), "{failed}");

        // Every reason is one of two outcomes, and the mark says which. The clean
        // end wears the `✻` sparkle; nothing cut short does.
        let mark = |stop| turn_end_note(stop, 0, 0).0;
        assert_eq!(mark(StopReason::Stopped), Glyph::Sparkle);
        // A stop the model chose, with the task list still open, is not a finish.
        assert_ne!(
            turn_end_note(StopReason::Stopped, 0, 2).0,
            Glyph::Sparkle,
            "an open list does not wear the finish mark"
        );
        for cut in [
            StopReason::Cancelled,
            StopReason::MaxRounds,
            StopReason::StoppedByPolicy,
            StopReason::RunawayFuse,
            StopReason::ToolLoopDetected,
            StopReason::PromptRejected,
            StopReason::ProviderError,
            StopReason::InvariantViolated,
        ] {
            assert_ne!(mark(cut), Glyph::Sparkle, "{cut:?} was not a clean end");
        }
    }

    /// What a turn cost, on the line that closes it, in tuix's shape:
    /// `✻ Done · 4 轮 · 2 工具 · 32.7s · 4.36K tokens · 99% cached`.
    ///
    /// The figures are a real reading, not invented: a four-round turn whose
    /// last request carried 90659 tokens of context, 90496 of them served from
    /// cache, and which produced 4200 tokens of output — so the turn's billable
    /// cost is `4200 + (90659 - 90496) = 4363` tokens.
    #[test]
    fn the_end_of_a_turn_says_what_it_cost() {
        let block = TurnEndBlock {
            stop: StopReason::Stopped,
            error: None,
            stats: TurnStats {
                files: None,
                steps: 4,
                prompt: 90_659,
                completion: 4_200,
                cached: 90_496,
                tools: 2,
                elapsed_ms: 32_700,
            },
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let text = drawn(&block, 100);
        for want in [
            "Done",
            "4 轮",
            "2 工具",
            "32.7s",
            "4.36K tokens",
            "本轮缓存 99%",
        ] {
            assert!(text.contains(want), "{want} missing from {text:?}");
        }
        assert_eq!(
            block.lines(&crate::block::RenderCtx::bare(100)).len(),
            1,
            "one rule, not a paragraph"
        );
    }

    #[test]
    fn an_unsuccessful_turn_says_its_cause_and_its_figures() {
        for stop in [
            StopReason::InternalError,
            StopReason::MaxRounds,
            StopReason::Cancelled,
        ] {
            let block = TurnEndBlock {
                stop,
                error: Some("diagnostic".into()),
                stats: TurnStats {
                    steps: 2,
                    tools: 3,
                    prompt: 42,
                    elapsed_ms: 1234,
                    ..Default::default()
                },
                done_index: 0,
                open_items: 0,
                ended_at: None,
            };
            if stop != StopReason::Cancelled {
                let text = drawn(&block, 100);
                assert!(
                    text.contains("diagnostic")
                        && text.contains("42 tokens")
                        && text.contains("3 工具"),
                    "{text}"
                );
            }
        }
    }

    /// A provider that says nothing about caching reports zero, and zero is not
    /// a hit rate of nothing — it is a fact we do not have. Same rule as the
    /// status line's dropped zero counter.
    #[test]
    fn no_reported_caching_is_not_reported_as_zero_percent() {
        let block = TurnEndBlock {
            stop: StopReason::Stopped,
            error: None,
            stats: TurnStats {
                files: None,
                steps: 1,
                prompt: 6_223,
                completion: 28,
                cached: 0,
                tools: 0,
                elapsed_ms: 1_200,
            },
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let text = drawn(&block, 80);
        assert!(!text.contains("缓存"), "{text:?}");
        // Billable with nothing cached is the whole request plus its output:
        // `28 + 6223 = 6251` → `6.25K`.
        assert!(
            text.contains("6.25K tokens"),
            "the rest is still said: {text:?}"
        );
    }

    /// A turn the log recorded nothing about — cut before its first request —
    /// is drawn exactly as it was before there were figures to draw. (Not a
    /// self-cancel, which draws no separator at all now — a provider that died
    /// before the first reply is the same "nothing recorded" shape and still
    /// closes the turn on a rule.)
    #[test]
    fn a_turn_with_nothing_recorded_says_only_how_it_ended() {
        let block = TurnEndBlock {
            stop: StopReason::ProviderError,
            error: None,
            stats: TurnStats::default(),
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let lines = block.lines(&crate::block::RenderCtx::bare(80));
        assert_eq!(lines.len(), 1, "nothing to say means no extra row");
        let text = drawn(&block, 80);
        assert!(text.contains("模型服务错误"), "{text:?}");
        for absent in ["轮", "工具", "tokens", "缓存"] {
            assert!(!text.contains(absent), "{absent} in {text:?}");
        }
    }

    /// The outcome is what this line is for, so it is the one thing a narrow
    /// screen may not take away. The figures are the first thing dropped, and
    /// they go under the rule rather than nowhere.
    #[test]
    fn a_narrow_screen_drops_the_figures_before_it_drops_the_outcome() {
        let block = TurnEndBlock {
            stop: StopReason::Stopped,
            error: None,
            stats: TurnStats {
                files: None,
                steps: 4,
                prompt: 90_659,
                completion: 4_200,
                cached: 90_496,
                tools: 2,
                elapsed_ms: 32_700,
            },
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        let outcome = format!("{} Done", Caps::default().g(Glyph::Ok));
        let first = (0..200u16)
            .find(|w| crate::el::caption_fits(&outcome, *w as usize))
            .expect("the outcome fits on some screen");
        for w in first..=120 {
            let text = drawn(&block, w);
            assert!(text.contains("Done"), "w={w}: {text:?}");
            // Read with the whitespace taken out: a narrow rule moves the
            // figures under itself, where they are wrapped mid-phrase — they
            // are all still said, which is the property.
            let flat: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            for want in ["4轮", "2工具", "32.7s", "4.36Ktokens", "本轮缓存99%"] {
                assert!(flat.contains(want), "w={w}: {want} lost from {text:?}");
            }
            for line in block.lines(&crate::block::RenderCtx::bare(w)) {
                assert!(line.width() <= w as usize, "w={w}: {:?}", line.plain());
            }
        }
    }

    /// The counted cells and the drawn cells are the same number, at every
    /// width, for the widest caption this block can produce.
    #[test]
    fn a_turn_that_knows_a_lot_still_fits_the_line_it_is_given() {
        let block = TurnEndBlock {
            stop: StopReason::MaxRounds,
            error: Some("context window exhausted mid-round".into()),
            stats: TurnStats {
                files: None,
                steps: 40,
                prompt: 1_048_576,
                completion: 123_456,
                cached: 1_000_000,
                tools: 87,
                elapsed_ms: 3_725_000,
            },
            done_index: 0,
            open_items: 0,
            ended_at: None,
        };
        for w in 0..160u16 {
            for line in block.lines(&crate::block::RenderCtx::bare(w)) {
                assert!(line.width() <= w as usize, "w={w}: {:?}", line.plain());
            }
        }
    }

    #[test]
    fn token_counts_are_exact_while_that_is_readable_and_rounded_after() {
        assert_eq!(token_count(0), "0");
        assert_eq!(token_count(28), "28");
        assert_eq!(token_count(999), "999");
        // From a thousand it is `k` with one decimal kept, so `入`/`出` share a unit.
        assert_eq!(token_count(1_000), "1.0K");
        assert_eq!(token_count(8_003), "8.0K");
        assert_eq!(token_count(90_659), "90.7K");
        assert_eq!(token_count(1_048_576), "1048.6K");
    }

    /// Two decimals, because the integer part stops moving: at a context of tens
    /// of thousands of tokens served almost entirely from cache, `99` is the
    /// whole integer part for as long as the number is worth reading — the
    /// decimals are the part that changes between one request and the next.
    #[test]
    fn a_cache_share_keeps_two_decimals_and_nothing_is_claimed_from_a_zero() {
        assert_eq!(cache_hit_rate(400, 1_200).as_deref(), Some("33.33%"));
        assert_eq!(cache_hit_rate(90_496, 90_659).as_deref(), Some("99.82%"));
        assert_eq!(cache_hit_rate(1, 3).as_deref(), Some("33.33%"));
        assert_eq!(
            cache_hit_rate(2, 3).as_deref(),
            Some("66.67%"),
            "rounded, not truncated"
        );
        // A provider that reports no caching reports zero, and a provider that
        // answered nothing reports nothing: neither is a hit rate of zero.
        assert_eq!(cache_hit_rate(0, 1_200), None);
        assert_eq!(cache_hit_rate(400, 0), None);
        // Not clamped: a reading of more cached tokens than the request carried
        // is a provider saying something it cannot mean, and hiding that behind
        // a tidy `100.00%` is the one thing this function must not do.
        assert_eq!(cache_hit_rate(1_300, 1_200).as_deref(), Some("108.33%"));
    }

    #[test]
    fn content_never_draws_wider_than_it_was_given() {
        let items: Vec<Box<dyn Content>> = vec![
            Box::new(UserSaid::new(
                "a fairly long user message with 中文 and 🙂".into(),
            )),
            Box::new(ModelSaid("answer ".repeat(20))),
            Box::new(ModelThought("thinking hard".into())),
            Box::new(ToolCallBlock {
                call_id: "c".into(),
                name: "read_file".into(),
                args: r#"{"file_path":"very/long/path/to/a/file.rs"}"#.into(),
                outcome: Outcome::Failed("no such file or directory".into()),
                dir: None,
                progress: None,
                waited: None,
                job: None,
                told: false,
            }),
            Box::new(NoticeBlock {
                detail: "rate limited; waiting 30s".into(),
            }),
            Box::new(TurnEndBlock {
                stop: StopReason::RunawayFuse,
                error: None,
                stats: TurnStats::default(),
                done_index: 0,
                open_items: 0,
                ended_at: None,
            }),
            Box::new(TurnEndBlock {
                stop: StopReason::Cancelled,
                error: Some("by the user".into()),
                stats: TurnStats::default(),
                done_index: 0,
                open_items: 0,
                ended_at: None,
            }),
            // With figures, and with figures plus a cause: the caption is
            // longest here, so this is the case that would run off the edge.
            Box::new(TurnEndBlock {
                stop: StopReason::Stopped,
                error: None,
                stats: TurnStats {
                    files: None,
                    steps: 12,
                    prompt: 128_456,
                    completion: 9_876,
                    cached: 120_000,
                    tools: 15,
                    elapsed_ms: 92_400,
                },
                done_index: 1,
                open_items: 0,
                ended_at: None,
            }),
            Box::new(TurnEndBlock {
                stop: StopReason::ProviderError,
                error: Some("connection reset by peer while reading the response body".into()),
                stats: TurnStats {
                    files: None,
                    steps: 3,
                    prompt: 62_120,
                    completion: 812,
                    cached: 0,
                    tools: 4,
                    elapsed_ms: 15_000,
                },
                done_index: 0,
                open_items: 0,
                ended_at: None,
            }),
        ];
        for item in &items {
            for w in 0..60u16 {
                for line in item.lines(&crate::block::RenderCtx::bare(w)) {
                    assert!(
                        line.width() <= w as usize,
                        "{} at width {w}: {:?} is {} cells",
                        item.kind(),
                        line.plain(),
                        line.width()
                    );
                }
            }
        }
    }

    /// A diff cut on its way here says so in its count, the way the webui's
    /// row does: `(+N -M…)`.
    #[test]
    fn a_cut_edit_diff_says_its_count_is_partial() {
        let block = ToolCallBlock {
            call_id: "c".into(),
            name: "edit_file".into(),
            args: r#"{"file_path":"a.rs"}"#.into(),
            outcome: Outcome::Ok(
                "Edited a.rs (1 replacement)\n@@ -1,2 +1,2 @@\n-old\n+new\n… (40 more diff lines)"
                    .into(),
            ),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        };
        let lines = block.lines(&crate::block::RenderCtx::bare(80));
        let naming = lines
            .iter()
            .find(|l| l.plain().contains("EditFile"))
            .expect("the naming line");
        assert!(naming.plain().contains("(+1 -1…)"), "{}", naming.plain());
    }

    #[test]
    fn an_edit_file_call_renders_a_coloured_diff() {
        let block = ToolCallBlock {
            call_id: "c".into(),
            name: "edit_file".into(),
            args: r#"{"file_path":"a.rs"}"#.into(),
            outcome: Outcome::Ok(
                "Edited a.rs (1 replacement)\n@@ -1,2 +1,2 @@\n keep\n-old\n+new".into(),
            ),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        };
        let lines = block.lines(&crate::block::RenderCtx::bare(80));
        // The `(+N -M)` count rides the naming line, right after the file — not a
        // separate summary row.
        let naming = lines
            .iter()
            .find(|l| l.plain().contains("EditFile"))
            .expect("the naming line");
        assert!(
            naming.plain().contains("(+1 -1)"),
            "count on the name line: {}",
            naming.plain()
        );
        let text: String = lines
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            text.contains("- old") && text.contains("+ new"),
            "diff rows: {text}"
        );
        let red = Some(crate::frame::Color::role(Role::DiffRemove));
        assert!(
            lines
                .iter()
                .flat_map(|l| &l.spans)
                .any(|s| s.style.fg == red),
            "a removed row is red"
        );
    }

    #[test]
    fn diff_wrap_remeasures_settled_tools_without_changing_source_or_copy() {
        let text = "https://example.com/".repeat(10);
        let block = ToolCallBlock {
            call_id: "wrap".into(),
            name: "edit_file".into(),
            args: r#"{"file_path":"a.rs"}"#.into(),
            outcome: Outcome::Ok(format!("@@ -0,0 +1 @@\n+{text}")),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        };
        let wrap = crate::block::RenderCtx::bare(30);
        let clip = crate::block::RenderCtx {
            caps: wrap.caps.with_diff_wrap(false),
            ..wrap
        };
        assert_eq!(block.reading_text(&wrap), block.reading_text(&clip));
        let mut stream = crate::block::Stream::new();
        let mut writer = stream.writer("test");
        let id = writer.emit(Default::default(), std::sync::Arc::new(block));
        writer.settle_all();
        let slot = stream.get(id).unwrap();
        let hash = slot.block().content.content_hash();
        let clipped = slot.rows_at(&clip).0;
        let wrapped = slot.rows_at(&wrap).0;
        assert!(wrapped > clipped);
        assert!(
            slot.rows_at(&clip).1.is_some(),
            "changing wrapping invalidates row measurements"
        );
        assert_eq!(slot.block().content.content_hash(), hash);
    }

    #[test]
    fn a_write_file_call_renders_its_content_as_green_additions() {
        let _locale = atomcode_i18n::test_lock();
        let block = ToolCallBlock {
            call_id: "c".into(),
            name: "write_file".into(),
            args: r#"{"file_path":"a.html","content":"<h1>hi</h1>\nbye"}"#.into(),
            outcome: Outcome::Ok("Created a.html (15 bytes, 2 lines)".into()),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        };
        let lines = block.lines(&crate::block::RenderCtx::bare(80));
        let naming = lines
            .iter()
            .find(|l| l.plain().contains("WriteFile"))
            .expect("the naming line");
        assert!(
            naming
                .plain()
                .contains(&format!("({})", t(Msg::OutcomeLines { lines: 2 }))),
            "count on the name line: {}",
            naming.plain()
        );
        let text: String = lines
            .iter()
            .map(|l| l.plain())
            .collect::<Vec<_>>()
            .join("\n");
        // The name line already says which file and how long it is.
        assert!(!text.contains("Created a.html"), "{text}");
        assert!(!text.contains("+2 -0"), "{text}");
        assert!(
            text.contains("+ <h1>hi</h1>") && text.contains("+ bye"),
            "the written content as additions: {text}"
        );
        let green = Some(crate::frame::Color::role(Role::DiffAdd));
        assert!(
            lines
                .iter()
                .flat_map(|l| &l.spans)
                .any(|s| s.style.fg == green),
            "an added row is green"
        );
    }

    #[test]
    fn an_overwrite_keeps_old_and_new_counts_and_both_warnings() {
        let receipt = "Overwrote task.ps1 (was 80 lines, now 1 lines, -79)";
        let shrink = "⚠ WARNING: file shrank by 99%. Verify no important content was lost.";
        let encoding = "WARNING: This PowerShell script contains non-ASCII text without a BOM.";
        let block = ToolCallBlock::pending(
            "c",
            "write_file",
            r#"{"file_path":"task.ps1","content":"echo 你好"}"#,
        )
        .with(Outcome::Ok(format!("{receipt}\n{shrink}\n{encoding}")));
        let rows = block.lines(&RenderCtx::bare(100));
        let text = rows.iter().map(Line::plain).collect::<Vec<_>>().join("\n");
        assert!(
            text.contains(receipt) && text.contains("+ echo 你好"),
            "{text}"
        );
        assert!(!text.contains("+1 -0"), "{text}");
        for warning in [shrink, encoding] {
            assert!(
                rows.iter().flat_map(|row| &row.spans).any(|span| {
                    span.text == warning && span.style.fg == Some(Color::role(Role::Warning))
                }),
                "{text}"
            );
        }
    }

    #[test]
    fn a_cut_write_preview_counts_the_whole_file_and_read_keeps_every_line() {
        let _locale = atomcode_i18n::test_lock();
        let content = format!(
            "{}last line\n",
            "long enough to wrap on a narrow screen\n".repeat(406)
        );
        let args = serde_json::json!({"file_path": "out", "content": content}).to_string();
        let block =
            ToolCallBlock::pending("c", "write_file", args).with(Outcome::Ok("Wrote out".into()));
        let ctx = RenderCtx::bare(80);
        let rows = block.lines(&ctx);
        let text = rows.iter().map(Line::plain).collect::<Vec<_>>().join("\n");
        assert!(rows[0]
            .plain()
            .contains(t(Msg::OutcomeLines { lines: 407 }).as_ref()));
        assert!(!text.contains("+400 -0") && !text.contains("last line"));
        let tail = rows.last().unwrap().plain();
        assert!(
            tail.contains(t(Msg::ViewOnlyFirstLines { lines: 400 }).as_ref()),
            "{tail}"
        );
        let more = t(Msg::SettingsBelow {
            below: 7,
            arrow: "→ /read",
        });
        assert!(tail.contains(more.as_ref()), "{tail}");
        let read = block.reading_text(&ctx);
        assert!(read.contains("Wrote out") && read.ends_with(&content));
        assert_eq!(read.matches("last line").count(), 1);
    }

    #[test]
    fn an_empty_overwrite_still_reports_zero_and_the_shrink_warning() {
        let _locale = atomcode_i18n::test_lock();
        let block =
            ToolCallBlock::pending("c", "write_file", r#"{"file_path":"a.rs","content":""}"#).with(
                Outcome::Ok("Overwrote a.rs\n⚠ WARNING: file shrank by 100%.".into()),
            );
        let rows = block.lines(&RenderCtx::bare(20));
        assert!(rows.iter().all(|row| row.width() <= 20));
        let text = rows.iter().map(Line::plain).collect::<Vec<_>>().join("\n");
        assert!(
            text.contains(t(Msg::OutcomeLines { lines: 0 }).as_ref()),
            "{text}"
        );
        assert!(text.contains("WARNING:") && text.contains("100%"), "{text}");
    }

    #[test]
    fn an_edit_warning_survives_the_diff_without_promoting_source_lines() {
        let block = ToolCallBlock::pending("c", "edit_file", r#"{"file_path":"a.rs"}"#)
            .with(Outcome::Ok("Edited a.rs\n@@ -1,2 +1,2 @@\n WARNING: in the file\n-old\n+new\nWARNING: from the tool".into()));
        let rows = block.lines(&RenderCtx::bare(80));
        let warnings: Vec<_> = rows
            .iter()
            .flat_map(|row| &row.spans)
            .filter(|span| span.style.fg == Some(Color::role(Role::Warning)))
            .map(|span| span.text.as_str())
            .collect();
        assert_eq!(warnings, ["WARNING: from the tool"]);
        assert_eq!(
            rows.iter()
                .filter(|row| row.plain().contains("in the file"))
                .count(),
            1
        );
    }

    #[test]
    fn assistant_display_drops_only_outer_blank_lines() {
        let body =
            "    indented code  \n\nparagraph  \nnext line\n\n```rust\n    let x = 1;\n\n```";
        let padded = ModelSaid(format!("\n \r\n{body}\n\n \t\n"));
        assert_eq!(padded.growing_text(), Some(body));
        let ctx = crate::block::RenderCtx::bare(80);
        assert_eq!(padded.lines(&ctx), ModelSaid(body.into()).lines(&ctx));
        assert_ne!(padded.content_hash(), ModelSaid(body.into()).content_hash());
        for blank in ["", "\n\n", " \t\r\n "] {
            let said = ModelSaid(blank.into());
            assert!(said.lines(&ctx).is_empty(), "{blank:?}");
            assert_eq!(said.growing_text(), None);
        }
    }

    #[test]
    fn the_hash_ignores_width_and_folding_but_not_the_words() {
        let a = ModelSaid("hello".into());
        assert_eq!(a.content_hash(), a.content_hash());
        // Rendering at different widths, and asking for the folded form, must
        // not change what the block *says*.
        let _ = a.lines(&crate::block::RenderCtx::bare(10));
        let _ = a.lines(&crate::block::RenderCtx::bare(200));
        let _ = a.summary(&crate::block::RenderCtx::bare(10));
        assert_eq!(a.content_hash(), ModelSaid("hello".into()).content_hash());
        assert_ne!(a.content_hash(), ModelSaid("hellp".into()).content_hash());
    }

    #[test]
    fn external_subagent_answers_render_markdown_but_keep_the_source() {
        let ctx = crate::block::RenderCtx::bare(80);
        for (name, body) in [
            ("subagent_codex", "**通过**"),
            (
                "subagent_claude_review",
                "## 结果\n\n- **通过** `check`\n\n```\n**literal**\n```",
            ),
        ] {
            let call = ToolCallBlock::pending("c", name, "{}").with(Outcome::Ok(body.into()));
            let lines = call.lines(&ctx);
            assert!(
                lines
                    .iter()
                    .flat_map(|line| &line.spans)
                    .any(|span| span.text == "通过" && span.style.bold),
                "{lines:?}"
            );
            let open = lines.iter().map(Line::plain).collect::<Vec<_>>().join("\n");
            assert!(
                !open.contains("**通过**") && !open.contains("## ") && !open.contains("`check`")
            );
            if body.contains('\n') {
                assert!(
                    open.contains("结果") && open.contains("check") && open.contains("**literal**")
                );
            } else {
                assert!(open.contains("⎿ 通过"));
                let folded = call.summary(&ctx).plain();
                assert!(folded.contains("通过") && !folded.contains("**"));
            }
            assert!(call.reading_text(&ctx).ends_with(body));
            for width in [1, 4, 12, 24] {
                let narrow = crate::block::RenderCtx::bare(width);
                assert!(call
                    .lines(&narrow)
                    .iter()
                    .all(|line| line.width() <= width as usize));
            }
        }
    }

    #[test]
    fn folded_external_subagent_result_keeps_a_negative_sign() {
        let ctx = crate::block::RenderCtx::bare(80);
        let call = ToolCallBlock::pending("c", "subagent_codex", "{}")
            .with(Outcome::Ok("-42 `items`".into()));
        assert!(call.summary(&ctx).plain().contains("-42 items"));
    }

    #[test]
    fn external_subagent_errors_and_ordinary_tool_output_stay_literal() {
        let ctx = crate::block::RenderCtx::bare(80);
        for (name, outcome) in [
            ("subagent_codex", Outcome::Failed("**diagnostic**".into())),
            ("bash", Outcome::Ok("## header\n**diagnostic**".into())),
        ] {
            let call = ToolCallBlock::pending("c", name, "{}").with(outcome);
            assert!(call
                .lines(&ctx)
                .iter()
                .any(|line| line.plain().contains("**diagnostic**")));
        }
    }

    #[test]
    fn a_result_arriving_changes_the_hash_because_it_changes_what_is_said() {
        let pending = ToolCallBlock::pending("c1", "bash", "{}");
        let done = pending.with(Outcome::Ok("done".into()));
        assert_ne!(pending.content_hash(), done.content_hash());
    }

    /// A running call is NOT painted the warning yellow: a call in flight is not
    /// a warning, and the yellow read as one. Its `●` is the accent and its name
    /// the terminal's own foreground. A finished call's is green or red, and none
    /// of the states borrow the warning role.
    ///
    /// The assertion is on the role, never on a colour: a test that named
    /// `#ffcc00` would pass on a palette where yellow reads as red.
    #[test]
    fn a_running_call_is_not_painted_the_warning_colour() {
        let warn = Some(crate::frame::Color::role(Role::Warning));
        let caps = crate::block::ShapeCaps::of(&Caps::default());

        let running = ToolCallBlock::pending("c", "read_file", r#"{"file_path":"a.rs"}"#);
        assert_ne!(
            running.mark(&caps).1.fg,
            warn,
            "a running call is not a warning: {:?}",
            running.mark(&caps)
        );
        assert_eq!(
            running.mark(&caps).0,
            "●",
            "a call in flight has no verdict mark yet"
        );
        let head = running.lines(&crate::block::RenderCtx::bare(60)).remove(0);
        let named = head
            .spans
            .iter()
            .find(|s| s.text.contains("ReadFile"))
            .expect("the tool's name");
        assert_ne!(
            named.style.fg, warn,
            "the running name is not the warning yellow: {head:?}"
        );

        // A finished call's mark is its own colour, and never the warning one.
        for done in [
            Outcome::Ok("20 行".into()),
            Outcome::Failed("no such file".into()),
            Outcome::Interrupted,
        ] {
            let block =
                ToolCallBlock::pending("c", "read_file", r#"{"file_path":"a.rs"}"#).with(done);
            assert_ne!(block.mark(&caps).1.fg, warn, "{:?}", block.mark(&caps));
        }
    }

    /// `is_running` is what the host asks to decide whether to pulse a call's
    /// mark: true only while the call is in flight, false the moment any outcome
    /// lands.
    #[test]
    fn is_running_is_true_only_while_the_call_is_in_flight() {
        let live = ToolCallBlock::pending("c", "read_file", r#"{"file_path":"a.rs"}"#);
        assert!(live.is_running(), "a pending call is running");
        for done in [
            Outcome::Ok("20 行".into()),
            Outcome::Failed("no such file".into()),
            Outcome::Interrupted,
        ] {
            assert!(
                !live.with(done).is_running(),
                "a finished call is not running"
            );
        }
    }

    /// A todo update the model explained is its intent phrase and nothing else:
    /// one `● …` row, no `待办("action":…)` line and no result. A run of them
    /// then reads as its own summaries rather than a wall of state JSON.
    #[test]
    fn a_todo_update_is_just_its_intent_line_not_the_raw_args() {
        let call = ToolCallBlock::pending(
            "c",
            "todo",
            r#"{"intent":"转向 sha pin 兼容","action":"update","id":5,"status":"in_progress"}"#,
        )
        .with(Outcome::Ok("ok".into()));
        let lines = call.lines(&crate::block::RenderCtx::bare(80));
        assert_eq!(lines.len(), 1, "a todo update is one row: {lines:?}");
        let row = lines[0].plain();
        assert!(
            row.contains("转向 sha pin 兼容"),
            "the intent is the row: {row:?}"
        );
        assert!(!row.contains("action"), "the raw args are gone: {row:?}");
        assert!(
            !row.contains("in_progress"),
            "the status json is gone: {row:?}"
        );
        // Folded is that same single row — nothing to leave out.
        let folded = call.summary_lines(&crate::block::RenderCtx::bare(80));
        assert_eq!(folded.len(), 1, "folds to the one row: {folded:?}");
        assert!(folded[0].plain().contains("转向 sha pin 兼容"));
    }

    /// A todo update with no intent keeps the ordinary call shape: its args are
    /// then the only thing it has to say, so they are shown like any other
    /// unexplained call.
    #[test]
    fn a_todo_update_without_an_intent_keeps_its_args() {
        let call = ToolCallBlock::pending(
            "c",
            "todo",
            r#"{"action":"update","id":5,"status":"completed"}"#,
        );
        let text: String = call
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect();
        // The ordinary call shape — the tool names itself and shows its
        // argument subject (`Todo(5)`), rather than my intent-only single row.
        assert!(
            text.contains("Todo"),
            "an unexplained todo keeps the ordinary call shape: {text:?}"
        );
    }

    /// A todo update that FAILED keeps the full shape so its error is not
    /// swallowed by the intent-only collapse: the collapse is for running/clean
    /// updates, and a todo that did not apply is exactly what the reader — and
    /// the model re-reading — must be told.
    #[test]
    fn a_failed_todo_update_still_shows_its_error() {
        let call = ToolCallBlock::pending(
            "c",
            "todo",
            r#"{"intent":"标记 #5 完成","action":"update","id":5,"status":"done"}"#,
        )
        .with(Outcome::Failed("未知的任务 id 5".into()));
        let text: String = call
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            text.contains("未知的任务 id 5"),
            "the failure text must survive the todo collapse: {text:?}"
        );
    }

    /// A folded row's `点击展开` is the one thing on it a person can act on, and
    /// is drawn apart from the muted head it follows — in the terminal's own
    /// foreground, with the model's name — on a VL caption and on a background
    /// result alike.
    #[test]
    fn the_click_to_expand_tail_stands_apart_from_the_row_it_ends() {
        let ctx = crate::block::RenderCtx::bare(120);
        let hint = pt(PMsg::LidExpandHint).into_owned();
        let tail_of = |line: &Line| {
            line.spans
                .iter()
                .find(|s| s.text.contains(&hint))
                .map(|s| s.style.fg)
                .expect("the folded row says it opens")
        };
        // `None` is the terminal's own foreground: white on a dark screen.
        let plain = None;

        let caption = VlCaptionBlock {
            model: "qwen3.8-27b".into(),
            text: "x".repeat(795),
        }
        .summary(&ctx);
        assert_eq!(tail_of(&caption), plain, "{caption:?}");
        let fg_of = |needle: &str| {
            caption
                .spans
                .iter()
                .find(|s| s.text.contains(needle))
                .map(|s| s.style.fg)
                .unwrap_or_else(|| panic!("`{needle}` is on the row: {caption:?}"))
        };
        assert_eq!(
            fg_of("qwen3.8-27b"),
            plain,
            "the model reads as the tail does"
        );
        assert_eq!(
            fg_of("795"),
            Some(Color::role(Role::Muted)),
            "the recognised-N-chars part stays muted"
        );

        let result = InjectedBlock {
            kind: "injected:background",
            origin: "background".into(),
            text: "后台「x」的结果回来了\nthe report".into(),
            result: true,
        }
        .summary(&ctx);
        assert_eq!(tail_of(&result), plain, "{result:?}");
    }

    /// A finished folded call recedes: it is scaffolding over the answer rather
    /// than one more thing being said, so its rows take the muted grey — and
    /// take it *instead of* the state it is in. (An accent here read as louder
    /// than the open call.)
    ///
    /// A call still running does not: every call is folded from the moment it
    /// opens (`Presentation::fold_by_default`), so the folded rows are the only
    /// ones a call in flight has, and grey there read as "already done" under a
    /// mark pulsing that it is not. It keeps the open form's colour until its
    /// result lands.
    ///
    /// The note is the exception, and deliberately: `失败 · …` is the answer
    /// rather than the summary, and a fold must not swallow that.
    #[test]
    fn a_folded_call_recedes_to_the_muted_grey_once_done_and_keeps_its_failure_note() {
        let receded = Some(crate::frame::Color::role(Role::Muted));
        let pending = ToolCallBlock::pending(
            "c",
            "read_file",
            r#"{"file_path":"/Users/x/crates/atomcode-tui/src/content.rs"}"#,
        );

        // In flight: the open form's colour, on the name and the subject both.
        let running = pending.summary_lines(&crate::block::RenderCtx::bare(80));
        for text in ["ReadFile", "content.rs"] {
            let span = running
                .iter()
                .flat_map(|r| r.spans.iter())
                .find(|s| s.text.contains(text))
                .expect("the running call names itself");
            assert_eq!(
                span.style.fg,
                tool().fg,
                "a running call is drawn as if it were done: {running:?}"
            );
        }
        // And so is an explained one, whose row is the intent — the shape in
        // which this was reported.
        let explained = ToolCallBlock::pending(
            "c",
            "bash",
            r#"{"command":"cargo fmt --all","intent":"格式化并跑整个 tui 单测"}"#,
        );
        let rows = explained.summary_lines(&crate::block::RenderCtx::bare(80));
        let span = rows
            .iter()
            .flat_map(|r| r.spans.iter())
            .find(|s| s.text.contains("格式化"))
            .unwrap_or_else(|| panic!("the reason is on the folded row: {rows:?}"));
        assert_eq!(span.style.fg, tool().fg, "grey while running: {rows:?}");

        let finished = ToolCallBlock::pending(
            "c",
            "read_file",
            r#"{"file_path":"/Users/x/crates/atomcode-tui/src/content.rs"}"#,
        )
        .with(Outcome::Ok("1 行".into()));
        let folded = finished.summary_lines(&crate::block::RenderCtx::bare(80));
        let first = folded.first().expect("the folded call has a first row");
        let named = first
            .spans
            .iter()
            .find(|s| s.text.contains("ReadFile"))
            .expect("the tool's name");
        assert_eq!(named.style.fg, receded, "the folded name is not receding");
        let subject = first
            .spans
            .iter()
            .find(|s| s.text.contains("content.rs"))
            .expect("the subject");
        assert_eq!(
            subject.style.fg, receded,
            "the folded subject is not receding"
        );
        // Every row, so a folded line cannot be half-loud.
        for row in &folded {
            assert_ne!(
                row.spans.first().expect("the mark").style.fg,
                Some(crate::frame::Color::role(Role::Warning)),
                "a folded call is still painted as in flight: {row:?}"
            );
        }

        // And the note survives the fold in its own colour.
        let failed = pending.with(Outcome::Failed("no such file".into()));
        let rows = failed.summary_lines(&crate::block::RenderCtx::bare(80));
        let note = rows
            .iter()
            .flat_map(|r| r.spans.iter())
            .find(|s| s.text.contains("失败"))
            .expect("the failure note");
        assert_eq!(
            note.style.fg,
            Some(crate::frame::Color::role(Role::Error)),
            "a fold swallowed the one thing that had to survive it: {rows:?}"
        );
    }

    #[test]
    fn a_folded_thought_says_how_much_it_is_hiding() {
        let t = ModelThought("one\ntwo\nthree".into());
        assert!(t
            .summary(&crate::block::RenderCtx::bare(40))
            .plain()
            .contains("思考 3 行"));
    }

    /// The lid is the only handle a thought has, so it is drawn in [`lid_ink`] —
    /// the terminal's own foreground, bold, because nothing in this theme is
    /// brighter — while the thought beneath it is [`faint`], half the prose's own
    /// distance from the surface. It also says what a click does, in both states:
    /// folded it opens, open it puts the body away. Saying the wrong one would be
    /// a lie, and a tail wider than the row would be no hint at all.
    #[test]
    fn a_thought_lid_says_what_a_click_does_in_both_states() {
        let thought = ModelThought("one\ntwo\nthree".into());
        let ctx = crate::block::RenderCtx::bare(60);
        let expand = pt(PMsg::LidExpandHint).into_owned();
        let collapse = pt(PMsg::LidCollapseHint).into_owned();
        assert_ne!(expand, collapse, "two directions, two sentences");
        let handles = |line: &Line| {
            line.spans
                .iter()
                .all(|s| s.style.fg.is_none() && s.style.bold)
        };
        let body_ink = Some(crate::frame::Color::role(crate::theme::Role::Faint));

        let folded = thought.summary(&ctx);
        let plain = folded.plain();
        assert!(plain.contains(&expand), "folded says it opens: {plain:?}");
        assert!(
            !plain.contains(&collapse),
            "and not the other way round: {plain:?}"
        );
        assert!(
            plain.contains("思考 3 行"),
            "while still saying how much it hides: {plain:?}"
        );
        assert!(
            handles(&folded),
            "the whole row is the handle: the terminal's own ink, in bold: {folded:?}"
        );

        let open = thought.lines(&ctx);
        let lid = open[0].plain();
        assert!(lid.contains(&collapse), "open says it closes: {lid:?}");
        assert!(
            !lid.contains(&expand),
            "and not the other way round: {lid:?}"
        );
        assert!(
            lid.contains("思考 3 行"),
            "the lid is still the lid: {lid:?}"
        );
        assert!(
            handles(&open[0]),
            "the open lid is the same handle: {:?}",
            open[0]
        );
        assert!(open.len() > 1, "the body hangs under it: {open:?}");
        assert!(
            open[1..]
                .iter()
                .flat_map(|line| &line.spans)
                // `wrapped` draws each line's lead — the indent, or the `· ` it
                // was given — in `muted()` whatever the body's ink is, so what
                // this asks about is the words.
                .filter(|s| !s.text.trim().is_empty())
                .all(|s| s.style.fg == body_ink),
            "the thought itself recedes, half the prose's distance from the surface: {open:?}"
        );

        // No room for the tail: dropped, never half-written. At 14 cells the lid
        // itself still fits, so this is about the tail and nothing else.
        let narrow = thought.summary(&crate::block::RenderCtx::bare(14)).plain();
        assert!(
            narrow.contains("思考 3 行") && !narrow.contains(&expand),
            "the tail yields to the row, and the row keeps its own words: {narrow:?}"
        );
    }

    #[test]
    fn arguments_are_shown_in_the_form_a_person_scans() {
        // `brief` used to render `file_path=a.rs`, which reads like a debug
        // dump. `subject_of` picks the argument that names the thing acted on,
        // so the line reads `ReadFile(a.rs)` — and it has a fallback, so a
        // tool nobody wrote a rule for still says something.
        let c = ToolCallBlock::pending("c", "read_file", r#"{"file_path":"a.rs"}"#);
        assert_eq!(subject_of(&c.name, &c.args), "a.rs");
        assert!(c
            .summary(&crate::block::RenderCtx::bare(40))
            .plain()
            .contains("ReadFile(a.rs)"));

        let unknown = ToolCallBlock::pending("d", "some_new_tool", r#"{"thing":"x.rs"}"#);
        assert!(
            !subject_of(&unknown.name, &unknown.args).is_empty(),
            "an unknown tool still gets a subject, or the table would have to \
             track the catalog"
        );
    }

    /// The one call whose arguments are words addressed to the reader: the row
    /// says the question, not the payload it arrived in.
    ///
    /// It used to dump the whole wire shape — `("header":…,"mode":"single",
    /// "options":[…],"question":…)` — across five rows of the transcript, with
    /// the question buried in the middle of them, while the panel below said the
    /// same thing in the form the row could have used.
    #[test]
    fn a_question_call_reads_as_the_question_not_the_payload() {
        assert_eq!(
            subject_of(
                "request_user_input",
                r#"{"header":"要不要现在推","question":"现在推到 release/v5.2.0 吗?","mode":"single","options":[{"label":"推"},{"label":"先不推","description":"看完面板再决定"}]}"#
            ),
            "现在推到 release/v5.2.0 吗?"
        );

        // Several questions ride in one call: the row says the first of them and
        // never the payload, because what an answer means and which one it was
        // belong to the panel, which numbers every question it asks.
        assert_eq!(
            subject_of(
                "request_user_input",
                r#"{"questions":[{"header":"A","question":"先做哪个?","mode":"text"},{"header":"B","question":"叫什么?","mode":"text"}]}"#
            ),
            "先做哪个?"
        );

        // Whole, like every subject: the expanded head shows the question as it
        // was written, and the one-row forms flatten it themselves.
        assert_eq!(
            subject_of("request_user_input", r#"{"question":"第一行\n第二行"}"#),
            "第一行\n第二行"
        );

        // Words are what this call has; without any, the raw arguments are all
        // there is to say, and saying them beats an empty row.
        assert!(!subject_of("request_user_input", r#"{"header":"x"}"#).is_empty());
    }

    fn answered(args: &str, outcome: Outcome) -> Vec<String> {
        ToolCallBlock::pending("q", "request_user_input", args)
            .with(outcome)
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain().trim_end().to_string())
            .collect()
    }

    #[test]
    fn pending_questions_show_how_to_reply_without_dumping_the_wire_payload() {
        let question = atomcode_capabilities::tools::request_user_input::PendingUserQuestion::new(
            900,
            serde_json::json!({"header":"Account","question":"Which account?","mode":"text"}),
        );
        let rows = answered(
            r#"{"header":"Account","question":"Which account?","mode":"text"}"#,
            Outcome::Ok(question.result().content),
        );
        let text = rows.join("\n");
        assert!(text.contains("Which account?"));
        assert!(text.contains("/goal questions"));
        assert!(text.contains("900"));
        assert!(!text.contains("pending_question"));
        assert!(!text.contains("guidance"));
    }

    /// An answered question reads as the question beside its answer — the
    /// person's own words — and never as the sentence the model was told it in.
    #[test]
    fn an_answered_question_reads_as_the_question_and_its_answer() {
        let rows = answered(
            r#"{"header":"要不要现在推","question":"现在推到 release/v5.2.0 吗?","options":[{"label":"推"},{"label":"先不推"}]}"#,
            Outcome::Ok(r#"User selected: "推""#.into()),
        );
        assert_eq!(
            rows,
            vec![
                "● 提问".to_string(),
                "  ⎿ 现在推到 release/v5.2.0 吗? → 推".to_string()
            ]
        );

        // Several questions: one row each, in the order asked; one nobody
        // answered says so; words typed beside a pick ride with it.
        let rows = answered(
            r#"{"questions":[
                {"header":"用途","question":"拿来做什么?","options":[{"label":"RAG"}]},
                {"header":"规模","question":"多少条?","mode":"text"},
                {"header":"语言","question":"哪些语言?","mode":"multiple","options":[{"label":"Python"},{"label":"Go"}]}
            ]}"#,
            Outcome::Ok(
                "Q1 (用途): User selected: \"RAG\"\n\
                 Q2 (规模): No answer (declined).\n\
                 Q3 (语言): User selected: \"Python\", \"Go\", and User answered: \"还有 Rust\""
                    .into(),
            ),
        );
        assert_eq!(
            rows,
            vec![
                "● 提问".to_string(),
                "  ⎿ 拿来做什么? → RAG".to_string(),
                "    多少条? → （未回答）".to_string(),
                "    哪些语言? → Python, Go · 还有 Rust".to_string(),
            ]
        );

        // Nobody answered at all: every question says so.
        let rows = answered(
            r#"{"question":"现在推吗?","options":[{"label":"推"}]}"#,
            Outcome::Ok(atomcode_capabilities::tools::request_user_input::NO_ANSWER.into()),
        );
        assert_eq!(rows[1], "  ⎿ 现在推吗? → （未回答）");

        assert!(
            !rows
                .iter()
                .any(|r| r.contains("User ") || r.contains("No answer")),
            "the model's wording leaked onto the screen: {rows:#?}"
        );
    }

    /// It is never folded, and the one-row form — what a cancelled turn draws
    /// it as — says what was answered rather than what the model was told.
    #[test]
    fn a_question_is_not_folded_and_its_one_row_says_the_answer() {
        let block = ToolCallBlock::pending(
            "q",
            "request_user_input",
            r#"{"question":"现在推吗?","options":[{"label":"推"}]}"#,
        )
        .with(Outcome::Ok(r#"User selected: "推""#.into()));
        assert!(block.always_open(), "the answers would fold away");
        let one = block.summary(&crate::block::RenderCtx::bare(80)).plain();
        assert!(one.contains("现在推吗?") && one.contains("· 推"), "{one}");
        assert!(!one.contains("User"), "{one}");
    }

    /// A question that did not come back as an answer is drawn as the call it
    /// was: the error is the thing to read, and there is no answer to pair.
    #[test]
    fn a_question_that_failed_is_drawn_as_a_call() {
        let rows = answered(
            r#"{"question":"现在推吗?","options":[{"label":"推"}]}"#,
            Outcome::Failed("Interactive questions are not supported in this environment.".into()),
        );
        assert!(rows[0].contains("提问(现在推吗?)"), "{rows:#?}");
        assert!(
            rows.iter().any(|r| r.contains("not supported")),
            "{rows:#?}"
        );
    }

    /// The shell row folds its home paths; the file row leaves its path alone.
    ///
    /// The row is one line, and on a real machine the absolute home path eats
    /// most of it before the command has said anything — `$ /Users/someone/…`
    /// with the verb still to come. But it is the *shell* row: a `~` means the
    /// home directory because a shell expands it there, and a file path shown
    /// in a tool card is not a shell word. So the branch is part of the claim,
    /// and it is the half that rests on nothing when only the folder is pinned.
    #[test]
    fn a_shell_row_folds_its_home_paths_and_a_file_row_does_not() {
        // Spelled the way this host spells paths: the fold compares whole segments, so a
        // `/`-spelled fixture on Windows asserted a fold the screen never performs there.
        let home = std::path::Path::new(if cfg!(windows) {
            r"\home\me"
        } else {
            "/home/me"
        });
        let proj = home.join("proj").display().to_string();
        let file = home.join("a.rs").display().to_string();
        let mut folded = String::from("~");
        folded.push(std::path::MAIN_SEPARATOR);
        folded.push_str("proj");
        let command = serde_json::json!({ "command": format!("ls {proj}") }).to_string();
        assert_eq!(
            subject_of_within("bash", &command, Some(home)),
            format!("ls {folded}")
        );
        let opened = serde_json::json!({ "file_path": file }).to_string();
        assert_eq!(
            subject_of_within("read_file", &opened, Some(home)),
            file,
            "a path in a file card is not a shell word"
        );
    }

    #[test]
    fn a_long_subject_is_trimmed_on_a_character_boundary_not_a_byte_one() {
        // The command that killed the TUI four times: over 48 bytes, contains
        // '/', and `text.len() - 44` landed inside a Chinese character. The old
        // `&text[text.len() - 44..]` panicked here with "byte index 50 is not a
        // char boundary" — the abbreviation runs while rendering, so the panic
        // took the whole process down mid-turn.
        //
        // Asserted through `summary`, because that is where the cut lives for a
        // call nobody explained: `subject_of` returns the command whole and the
        // folded line abbreviates it to the room it has.
        let command = "中文".repeat(15) + "/尾";
        assert!(
            !command.is_char_boundary(command.len() - 44),
            "the sample must reproduce the old panic, or it guards nothing"
        );
        let c = ToolCallBlock::pending("c", "bash", format!(r#"{{"command":"{command}"}}"#));
        let line = c.summary(&crate::block::RenderCtx::bare(60)).plain();
        assert!(line.contains('…'), "{line:?} should be abbreviated");
        // Reading the line back is what panicked before: a cut at a byte offset
        // produced a string that could not be sliced again at all.
        let _ = line.chars().count();
        assert!(
            width::str_width(&line) <= 60,
            "{line:?} is {} cells",
            width::str_width(&line)
        );
    }

    #[test]
    fn no_row_keeps_a_newline_from_the_command_it_shows() {
        // A heredoc is one command written over several rows, and both forms of
        // the call have to be made of rows. A `Line` that keeps a newline is
        // written by the terminal as extra rows the scroll is not counting, so
        // whatever the next block draws lands on top of it: the lid put
        // `PY) · 34 行` on a row of its own, and the expanded head did the same
        // with the whole body.
        let command = "cd /tmp && python3 - <<'PY'\nimport json\nprint('hi')\nPY";
        // The args as they really arrive: the newlines are in the *value*, which
        // is what `subject_of` parses back out — a hand-written literal would be
        // invalid JSON and take the fallback path instead.
        let args = serde_json::json!({ "command": command }).to_string();
        let c = ToolCallBlock::pending("c", "bash", &args);

        let lid = c.summary(&crate::block::RenderCtx::bare(200)).plain();
        assert!(
            !lid.contains('\n') && !lid.contains('\r'),
            "the lid is more than one row: {lid:?}"
        );
        // Still the command, still readable at both ends, opened by the status
        // dot (muted while it runs).
        assert!(lid.starts_with("● $ cd /tmp"), "{lid:?}");
        assert!(lid.ends_with("PY · 运行中"), "{lid:?}");

        // Expanded: over as many rows as it takes, and every one of them one row.
        let rows = c.lines(&crate::block::RenderCtx::bare(200));
        assert!(rows.len() > 1, "the command came out as one row: {rows:#?}");
        for (i, line) in rows.iter().enumerate() {
            let text = line.plain();
            assert!(
                !text.contains('\n') && !text.contains('\r'),
                "row {i} of the expanded head carries a newline: {text:?}"
            );
        }
        // The body is on those rows rather than lost with the newlines.
        assert!(
            rows.iter().any(|l| l.plain().contains("import json")),
            "{rows:#?}"
        );
    }

    #[test]
    fn an_abbreviation_says_as_much_about_a_chinese_path_as_an_ascii_one() {
        // The budget is cells, not bytes: 44 *bytes* is 44 ASCII characters but
        // only fourteen CJK ones, so a byte budget truncated Chinese commands
        // harder for no reason — the same command on screen, described less.
        // Both spend the same budget to within the one cell a two-wide
        // character cannot fill — half a character is not a thing you can print.
        let ascii = ToolCallBlock::pending(
            "c",
            "bash",
            format!(r#"{{"command":"/x/{}"}}"#, "a".repeat(120)),
        );
        let cjk = ToolCallBlock::pending(
            "c",
            "bash",
            format!(r#"{{"command":"/x/{}"}}"#, "中".repeat(60)),
        );
        let a = width::str_width(&ascii.summary(&crate::block::RenderCtx::bare(60)).plain());
        let c = width::str_width(&cjk.summary(&crate::block::RenderCtx::bare(60)).plain());
        assert!(
            (a as i64 - c as i64).abs() <= 1,
            "ascii {a} vs cjk {c} cells"
        );
        assert_eq!(a, 60, "the line does not use the width it was given");
    }

    /// A shell call reads the way it was typed — `$ ls`, not `$(ls)`, which
    /// reads as a substitution — and a `cd` into the directory it ran in is
    /// left out. A `cd` elsewhere stays, and so does every `cd` of a call whose
    /// directory is not known.
    #[test]
    fn a_shell_call_reads_as_typed_without_a_cd_into_where_it_ran() {
        let ctx = crate::block::RenderCtx::bare(80);
        let call = |command: &str| {
            let args = serde_json::json!({ "command": command }).to_string();
            ToolCallBlock::pending("c", "bash", args)
        };
        let line = call("cd /work/proj && ls -la")
            .ran_in("/work/proj")
            .summary(&ctx)
            .plain();
        assert!(line.starts_with("● $ ls -la"), "{line:?}");
        let line = call("cd /tmp && ls")
            .ran_in("/work/proj")
            .summary(&ctx)
            .plain();
        assert!(line.starts_with("● $ cd /tmp && ls"), "{line:?}");
        let line = call("cd /work/proj && ls").summary(&ctx).plain();
        assert!(line.starts_with("● $ cd /work/proj && ls"), "{line:?}");
        assert!(!line.contains("$("), "{line:?}");
        // Under a reason, the `⎿` row is the same phrase.
        let args = serde_json::json!({ "command": "cd /work/proj && make", "intent": "构建" });
        let mut slow = ToolCallBlock::pending("c", "bash", args.to_string()).ran_in("/work/proj");
        slow.waited = Some(6);
        let rows: Vec<String> = slow.summary_lines(&ctx).iter().map(Line::plain).collect();
        assert!(rows[1].contains("⎿ $ make"), "{rows:?}");
    }

    /// A message's local command context is labelled below the user bar.
    #[test]
    fn a_message_that_carried_a_shell_command_shows_the_words_and_the_command() {
        let text = format!(
            "{}\n\n分析下这个项目",
            crate::shell::as_context("rm -rf pelican-bike.html", "")
        );
        let rows: Vec<String> = UserSaid::new(text)
            .lines(&crate::block::RenderCtx::bare(60))
            .iter()
            .map(Line::plain)
            .collect();
        assert!(!rows.iter().any(|r| r.contains("bash-")), "{rows:?}");
        assert!(rows[0].contains("分析下这个项目"), "{rows:?}");
        assert!(rows[1].is_empty(), "{rows:?}");
        assert_eq!(rows[2].trim(), t(Msg::ShellContextHeading));
        assert!(
            rows[3].trim_end().ends_with("! rm -rf pelican-bike.html"),
            "{rows:?}"
        );
        assert!(rows.iter().all(|r| width::str_width(r) <= 60), "{rows:?}");
    }

    /// A step in flight shows its command as it was written, a line a row, and
    /// for how long it has been running.
    #[test]
    fn a_running_command_is_shown_line_by_line_with_its_time() {
        let command = "cd /work && python3 - <<'EOF'\nimport re\n\n    print(1)\nEOF";
        let args = serde_json::json!({ "command": command, "intent": "改一处" });
        let mut call = ToolCallBlock::pending("c", "bash", args.to_string());
        call.waited = Some(66);
        let ctx = crate::block::RenderCtx::bare(60);
        let rows: Vec<String> = call.summary_lines(&ctx).iter().map(Line::plain).collect();
        assert_eq!(
            rows,
            [
                "● 改一处 · 1m06s",
                "  ⎿ $ python3 - <<'EOF'",
                "    import re",
                "    print(1)",
                "    EOF",
            ]
        );
    }

    /// A folded call whose command is too long says it was cut: the last row it
    /// keeps ends in `…` rather than wherever the wrap fell.
    #[test]
    fn a_folded_command_cut_short_ends_in_an_ellipsis() {
        let command = "find . -path ./node_modules -prune -o -type f -print | sort\n".repeat(9);
        let args = serde_json::json!({ "command": command, "intent": "列出全部文件" });
        let mut call = ToolCallBlock::pending("c", "bash", args.to_string());
        call.waited = Some(6);
        let rows = call.summary_lines(&crate::block::RenderCtx::bare(60));
        assert_eq!(rows.len(), 1 + RUNNING_ROWS, "{rows:?}");
        // A long one does not reach across a wide screen.
        for row in &call.summary_lines(&crate::block::RenderCtx::bare(200))[1..] {
            assert!(row.width() <= RUNNING_CELLS, "{row:?}");
        }
        let last = rows.last().expect("the command row").plain();
        assert!(last.contains('…'), "{last:?}");
        assert!(width::str_width(&last) <= 60, "{last:?}");
        // One that fits is not marked.
        let args = serde_json::json!({ "command": "ls", "intent": "看看" });
        let rows = ToolCallBlock::pending("c", "bash", args.to_string())
            .summary_lines(&crate::block::RenderCtx::bare(60));
        assert!(!rows.iter().any(|r| r.plain().contains('…')), "{rows:?}");
    }

    #[test]
    fn the_folded_line_keeps_both_ends_of_the_command_and_its_result() {
        // 「摘要太短，看不清楚」. The folded line used to cut the subject to 44
        // cells from the *end* — dropping `$ git log` and keeping a tail nobody
        // can place — and the line's own truncation then ate the result note off
        // the far end. A reader scanning for what ran got neither end.
        let command = "git log --oneline --all --decorate --stat --author=lichao";
        let mut c = ToolCallBlock::pending("c", "bash", format!(r#"{{"command":"{command}"}}"#));
        c = c.with(Outcome::Ok("a\nb\nc".into()));
        // Narrower than the command, so the line is forced to abbreviate.
        let line = c.summary(&crate::block::RenderCtx::bare(48)).plain();
        assert!(line.contains('…'), "nothing was abbreviated: {line:?}");
        assert!(
            line.starts_with("● $ git log"),
            "the head of the command is gone: {line:?}"
        );
        assert!(
            line.contains("lichao"),
            "the tail of the command is gone: {line:?}"
        );
        assert!(
            line.ends_with("· 3 行"),
            "the result was cut off the end: {line:?}"
        );
        assert!(
            width::str_width(&line) <= 48,
            "{line:?} is {} cells",
            width::str_width(&line)
        );
    }

    #[test]
    fn expanding_a_call_shows_the_command_whole_rather_than_abbreviated() {
        // 「点击展开时，命令同样展开全部」. The expanded head used to be the same
        // 44-cell abbreviation as the folded line and was then truncated at the
        // width, so clicking a call could reveal *less* of the command than the
        // summary it replaced.
        let command = "git log --oneline --all --decorate --stat --author=lichao";
        let c = ToolCallBlock::pending("c", "bash", format!(r#"{{"command":"{command}"}}"#));
        for w in [40u16, 72, 120] {
            let head: String = c
                .lines(&crate::block::RenderCtx::bare(w))
                .iter()
                .map(|l| l.plain())
                .collect::<Vec<_>>()
                .join("\n");
            let flat: String = head.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                flat.contains(command),
                "at {w} the command is not whole:\n{head}"
            );
            assert!(
                !head.contains('…'),
                "at {w} the expanded head is still abbreviated:\n{head}"
            );
        }
    }

    #[test]
    fn a_wrapped_head_stays_inside_the_width_it_was_given() {
        // The expanded head now runs over several rows. A hanging indent added
        // after the wrap is exactly how a row ends up one cell too wide, which
        // the containment check would then reject.
        let c = ToolCallBlock::pending(
            "c",
            "bash",
            format!(r#"{{"command":"{}"}}"#, "中".repeat(80)),
        );
        for w in 1u16..=40 {
            for line in c.lines(&crate::block::RenderCtx::bare(w)) {
                assert!(
                    width::str_width(&line.plain()) <= w as usize,
                    "at {w}: {:?} is {} cells",
                    line.plain(),
                    width::str_width(&line.plain())
                );
            }
        }
    }

    #[test]
    fn the_injection_tables_agree_with_each_other() {
        // Three lists have to say the same thing — `origin_kind` names the block,
        // `INJECTIONS` is what `/showinject` accepts, and `ENVIRONMENTAL_INJECTIONS`
        // is what opens hidden — and nothing but this test is watching them. The
        // failure they drift into is silent both ways: a kind with no name is a
        // block nobody can type their way back to, and a name with no kind is a
        // refusal for something that is on the screen.
        use crate::modules::transcript::origin_kind;
        use atomcode_harness::session::InjectionOrigin;

        let every = [
            InjectionOrigin::Reminder,
            InjectionOrigin::Memory,
            InjectionOrigin::Continuation,
            InjectionOrigin::CompactionSummary,
            InjectionOrigin::Peer {
                from: "lead-1/scout".into(),
                outside: false,
                source_turn: None,
            },
            InjectionOrigin::InternalNudge,
        ];
        for origin in &every {
            let kind = origin_kind(origin);
            assert!(
                INJECTIONS.iter().any(|(_, k)| *k == kind),
                "{origin:?} is filed under `{kind}`, which no name in INJECTIONS reaches"
            );
        }

        for (name, kind) in INJECTIONS {
            assert_eq!(
                injected_kind(name),
                Some(*kind),
                "`/showinject {name}` does not resolve to the kind it names"
            );
            assert_eq!(
                injected_kind(kind),
                Some(*kind),
                "`/showinject {kind}` does not resolve to itself"
            );
        }

        // The group is a subset, and it is the group minus the peer: a teammate's
        // report is the one injection that is an answer rather than a nudge.
        for kind in ENVIRONMENTAL_INJECTIONS {
            assert!(
                INJECTIONS.iter().any(|(_, k)| k == kind),
                "`{kind}` opens hidden but has no name to type"
            );
            assert_ne!(*kind, origin_kind(&every[4]), "a peer report opens hidden");
        }
        assert!(ENVIRONMENTAL_INJECTIONS.contains(&origin_kind(&InjectionOrigin::InternalNudge)));
        assert!(
            ENVIRONMENTAL_INJECTIONS.len() < INJECTIONS.len(),
            "the group gesture and `all` are the same gesture, so nothing is hidden by default"
        );
    }

    #[test]
    fn an_injection_is_labelled_by_its_origin_not_by_its_kind() {
        // The two are deliberately different strings: one is read, one is keyed.
        // A label that drifted into a kind would put `injected:` in front of every
        // reminder on screen, and a kind that drifted into a label would be a fold
        // state keyed by prose — the second is invisible, the first is not.
        let b = InjectedBlock {
            kind: "injected:reminder",
            origin: "reminder".into(),
            text: "keep going".into(),
            result: false,
        };
        assert_eq!(b.kind(), "injected:reminder");
        assert_eq!(
            b.lines(&crate::block::RenderCtx::bare(40))[0].plain(),
            "[reminder] keep going"
        );
        assert_eq!(
            b.summary(&crate::block::RenderCtx::bare(40)).plain(),
            "[reminder]"
        );
    }

    /// A background result is announced in one line and read behind a fold:
    /// `● 后台「…」的结果回来了` in the plain foreground, the report under it
    /// drawn as an answer is — not a muted `[来自后台]` aside with the markdown
    /// left raw.
    #[test]
    fn a_background_result_is_one_line_and_opens_into_the_report() {
        let b = InjectedBlock {
            kind: "injected:background",
            origin: "来自后台".into(),
            text: "后台「审查」的结果回来了:\n\n**没有发现问题**".into(),
            result: true,
        };
        let ctx = crate::block::RenderCtx::bare(60);
        let folded = b.summary(&ctx).plain();
        assert!(
            folded.starts_with("● 后台「审查」的结果回来了"),
            "{folded:?}"
        );
        assert!(
            !folded.contains("没有发现问题"),
            "the report waits: {folded:?}"
        );
        assert!(!folded.contains("回来了:"), "no dangling colon: {folded:?}");

        let open: Vec<String> = b.lines(&ctx).iter().map(|l| l.plain()).collect();
        assert_eq!(open[0], "● 后台「审查」的结果回来了");

        // The mark is a finished call's green, folded or open; the words keep
        // the plain foreground.
        for head in [b.summary(&ctx), b.lines(&ctx).remove(0)] {
            assert_eq!(head.spans[0].text, "●");
            assert_eq!(head.spans[0].style, ok());
            assert_eq!(head.spans[1].style, Style::new());
        }
        assert!(
            open.iter()
                .any(|l| l.contains("没有发现问题") && !l.contains("**")),
            "the report is markdown, drawn: {open:?}"
        );
        assert_eq!(
            open.iter().filter(|l| l.contains("结果回来了")).count(),
            1,
            "the head is said once: {open:?}"
        );
    }

    /// A call the model explained: the head row is the reason and nothing else,
    /// and the call itself moves to the gutter row under it — tool name and all.
    ///
    /// Both halves matter and they are asserted together on purpose. A build that
    /// dropped the tool's name from the row below would leave a bare path a
    /// reader cannot tell was read, written or searched; one that kept the name
    /// on the head would answer "why" by putting the mechanics back in front of
    /// it.
    #[test]
    fn a_reason_takes_the_head_and_the_call_moves_to_the_gutter() {
        let c = ToolCallBlock::pending(
            "c",
            "read_file",
            r#"{"file_path":"src/auth.rs","intent":"finding where credentials are loaded"}"#,
        );
        let rows: Vec<String> = c
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows[0].contains("finding where credentials are loaded"),
            "the head line carries the reason: {rows:?}"
        );
        assert!(
            !rows[0].contains("ReadFile") && !rows[0].contains("src/auth.rs"),
            "and nothing else — the call names itself on the row below: {rows:?}"
        );
        assert!(
            rows[1].contains("ReadFile(src/auth.rs)"),
            "the call keeps its tool name where the reason took the head: {rows:?}"
        );
    }

    /// The negative control: a call nobody annotated draws exactly what it drew
    /// before this existed — one head line, no extra row.
    ///
    /// Without this the whole feature could be a rewrite of every call in every
    /// existing session, and the criteria above would not notice.
    #[test]
    fn a_call_without_a_reason_draws_exactly_as_before() {
        let c = ToolCallBlock::pending("c", "read_file", r#"{"file_path":"src/auth.rs"}"#);
        let rows: Vec<String> = c
            .lines(&crate::block::RenderCtx::bare(80))
            .iter()
            .map(|l| l.plain())
            .collect();
        assert!(
            rows[0].contains("ReadFile(src/auth.rs)"),
            "the head is unchanged: {rows:?}"
        );
        assert_eq!(
            rows.iter().filter(|r| r.contains("src/auth.rs")).count(),
            1,
            "the subject is named once, on the head — no gutter line is added: {rows:?}"
        );
    }

    /// For a tool the table has never heard of, `subject_of` falls back to the
    /// raw argument text — and the reason is an argument. It must not end up
    /// flattened into that line, in either shape.
    #[test]
    fn an_unknown_tools_subject_never_quotes_the_reason() {
        let c = ToolCallBlock::pending(
            "c",
            "some_new_tool",
            r#"{"thing":"x.rs","intent":"checking the thing"}"#,
        );
        let ctx = crate::block::RenderCtx::bare(120);
        let rows: Vec<String> = c.lines(&ctx).iter().map(|l| l.plain()).collect();
        assert!(
            rows.iter().any(|r| r.contains("x.rs")),
            "the fallback still names the argument: {rows:?}"
        );
        assert!(
            !rows[1].contains("intent") && !rows[1].contains("checking the thing"),
            "the reason is not part of what it acted on: {rows:?}"
        );
        // The folded form is the reason itself, once.
        let folded: Vec<String> = c.summary_lines(&ctx).iter().map(|l| l.plain()).collect();
        assert!(
            !folded.iter().any(|r| r.contains("intent")),
            "the argument's own name is never shown: {folded:?}"
        );
        assert_eq!(folded, rows[..1], "folding rewrites nothing: {folded:?}");
    }

    /// The folded call is the OPEN call's first row.
    ///
    /// This is the whole contract of the shape: the two must be the same row,
    /// so that folding changes how much you see and not what you are looking at
    /// — and a second, hand-written summary is exactly how they drift apart.
    #[test]
    fn a_folded_call_is_the_open_calls_first_row() {
        let c = ToolCallBlock::pending(
            "c",
            "read_file",
            r#"{"file_path":"src/auth.rs","intent":"finding where credentials are loaded"}"#,
        )
        .with(Outcome::Ok("20 行".into()));
        let ctx = crate::block::RenderCtx::bare(80);
        let open: Vec<String> = c.lines(&ctx).iter().map(|l| l.plain()).collect();
        let folded: Vec<String> = c.summary_lines(&ctx).iter().map(|l| l.plain()).collect();

        assert_eq!(
            folded,
            open[..1],
            "the folded row must BE the open one: {folded:?} vs {open:?}"
        );
        assert!(
            !folded.iter().any(|r| r.contains("20 行")),
            "and the result is what folding leaves out: {folded:?}"
        );
    }

    #[test]
    fn a_narrow_group_never_shows_only_the_last_digit_of_a_failure_count() {
        let _locale = crate::i18n::test_lock();
        let failed = ToolCallBlock::pending("c", "read_file", "{}")
            .with(Outcome::Failed("no such file".into()));
        let mut tally = Tally::default();
        for _ in 0..12 {
            tally.add(&failed);
        }
        assert_eq!(tally.line(tally.dot(), false, 8).plain(), "失败");
        assert_eq!(tally.line(tally.dot(), false, 9).plain(), "12 步失败");
    }

    #[test]
    fn narrow_folds_keep_failures_and_interruptions_in_words() {
        for args in [
            r#"{"path":"src/some/very/long/file.rs"}"#,
            r#"{"path":"src/some/very/long/file.rs","intent":"checking the implementation"}"#,
        ] {
            for (outcome, label) in [
                (Outcome::Failed("permission denied".into()), "失败"),
                (Outcome::Interrupted, "已中断"),
            ] {
                let call = ToolCallBlock::pending("c", "read_file", args).with(outcome);
                for w in 6..=36 {
                    let rows = call.summary_lines(&RenderCtx::bare(w));
                    assert!(rows.iter().all(|row| row.width() <= w as usize));
                    assert!(
                        rows.iter().any(|row| row.plain().contains(label)),
                        "w={w}: {rows:?}"
                    );
                }
            }
        }
    }

    /// A successful call folds without its result; one that was interrupted or
    /// failed says so in words, beside the reason when both fit and on a second
    /// row when the cause is too long for that.
    ///
    /// The mark is a dot for all of them and its colour says how it went.
    #[test]
    fn a_folded_call_keeps_its_outcome_note_except_when_it_succeeded() {
        let ctx = crate::block::RenderCtx::bare(80);
        let call = || {
            ToolCallBlock::pending(
                "c",
                "read_file",
                r#"{"file_path":"src/auth.rs","intent":"finding the credentials loader"}"#,
            )
        };
        let folded = |b: ToolCallBlock| -> Vec<String> {
            b.summary_lines(&ctx).iter().map(|l| l.plain()).collect()
        };

        let mark = |b: ToolCallBlock| b.summary_lines(&ctx)[0].spans[0].style;
        assert_ne!(
            mark(call()),
            mark(call().with(Outcome::Ok("20 行".into()))),
            "a call still in flight reads like a finished one"
        );
        assert!(
            folded(call().with(Outcome::Interrupted))[0].contains("已中断"),
            "{:?}",
            folded(call().with(Outcome::Interrupted))
        );

        let rows = folded(call().with(Outcome::Failed("no such file".into())));
        assert!(
            rows.last().expect("a row").contains("no such file"),
            "a fold swallowed the one thing that had to survive it: {rows:?}"
        );
        assert_eq!(rows.len(), 1, "both fit on the row: {rows:?}");
        let long = "error: linking with `cc` failed: exit status: 1, see the full command above";
        let rows = folded(call().with(Outcome::Failed(long.into())));
        assert_eq!(rows.len(), 2, "a cause too long for the row: {rows:?}");
        assert!(rows[1].contains("linking with `cc` failed"), "{rows:?}");

        let done = folded(call().with(Outcome::Ok("20 行".into())));
        assert!(
            !done.iter().any(|r| r.contains("20 行")),
            "a successful result is what expanding the call is for: {done:?}"
        );
    }
}

#[cfg(test)]
mod recap_block_tests {
    use super::*;

    /// The mark and the word lead, the recap wraps under its own start, and
    /// the whole of it is in the receded ink — something to read on the way
    /// back in, not news.
    #[test]
    fn a_recap_reads_as_one_receded_line() {
        let block = RecapBlock("正在修端口绑定;下一步等你确认第 1~3 条改动。".repeat(3));
        let lines = block.lines(&RenderCtx::bare(40));
        assert!(lines.len() > 1, "wraps: {lines:?}");
        assert!(
            lines[0].plain().starts_with("※ 回顾: 正在修"),
            "{:?}",
            lines[0].plain()
        );
        let indent = crate::width::str_width("※ 回顾: ");
        assert!(
            lines[1].plain().starts_with(&" ".repeat(indent)),
            "{:?}",
            lines[1].plain()
        );
        assert!(lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .filter(|s| !s.text.trim().is_empty())
            .all(|s| s.style.fg == muted().fg));
        assert!(block.always_open());
    }
}

#[cfg(test)]
mod unread_page_display_tests {
    use super::*;

    const NEEDS_JS: &str = "web_fetch: page fetched but no readable text at https://x.example/app.\nThe HTML has an empty body and scripts, so its content is most likely loaded by JavaScript, which web_fetch does not run.\n\nThe page only declares:\nTitle: 小模型";

    fn fetch(args: &str, result: &str) -> ToolCallBlock {
        ToolCallBlock {
            call_id: "web-1".into(),
            name: "web_fetch".into(),
            args: args.into(),
            outcome: Outcome::Failed(result.into()),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        }
    }

    /// The text drawn in the alarm colour, the mark aside.
    fn alarmed(rows: &[Line]) -> String {
        rows.iter()
            .flat_map(|row| row.spans.iter())
            .filter(|span| span.style.fg == bad().fg && !matches!(span.text.trim(), "●" | "✗"))
            .map(|span| span.text.as_str())
            .collect()
    }

    #[test]
    fn a_page_that_needs_a_browser_says_so_quietly_and_opens_to_the_details() {
        let ctx = RenderCtx::bare(100);
        let explained = r#"{"url":"https://x.example/app","intent":"读取合集页"}"#;
        for args in [explained, r#"{"url":"https://x.example/app"}"#] {
            let block = fetch(args, NEEDS_JS);
            let folded = block.summary_lines(&ctx);
            let last = folded.last().expect("a row").plain();
            assert!(
                last.contains("WebFetch(https://x.example/app) · 需要浏览器加载，未能读取"),
                "{last}"
            );
            let rows = if args == explained { 2 } else { 1 };
            assert_eq!(folded.len(), rows, "{folded:?}");
            assert_eq!(alarmed(&folded), "");
            assert_eq!(folded[0].spans[0].style.fg, bad().fg, "the mark stays red");

            let open = block.lines(&ctx);
            assert_eq!(alarmed(&open), "");
            assert!(open.iter().any(|row| row.plain().contains("Title: 小模型")));
            assert!(block.is_failed(), "still a failure");
        }
    }

    #[test]
    fn a_narrow_row_shortens_the_address_not_the_tool_or_the_reason() {
        let args = serde_json::json!({
            "url": format!("https://x.example/{}", "long/".repeat(30)),
            "intent": "读取魔搭小模型合集页，筛选近半年发布的量化模型".repeat(3),
        })
        .to_string();
        let block = fetch(&args, NEEDS_JS);
        for w in [100, 60, 40] {
            let rows = block.summary_lines(&RenderCtx::bare(w));
            assert_eq!(rows.len(), 2, "{rows:?}");
            assert!(rows.iter().all(|row| row.width() <= w as usize), "{rows:?}");
            assert!(rows[0].plain().ends_with('…'), "{rows:?}");
            let last = rows[1].plain();
            assert!(last.contains("WebFetch"), "{last}");
            assert!(last.ends_with("需要浏览器加载，未能读取"), "{last}");
        }
        for w in 0..40 {
            let rows = block.summary_lines(&RenderCtx::bare(w));
            assert!(rows.iter().all(|row| row.width() <= w as usize), "{rows:?}");
        }
    }

    #[test]
    fn an_empty_page_is_not_blamed_on_the_browser() {
        // A page's own title must not decide the reason either.
        for result in [
            "web_fetch: page fetched but no readable text at https://x.example/.",
            "web_fetch: page fetched but no readable text at https://x.example/.\n\nThe page only declares:\nTitle: JavaScript",
        ] {
            let block = fetch("{}", result);
            for rows in [
                block.summary_lines(&RenderCtx::bare(100)),
                block.lines(&RenderCtx::bare(100)),
            ] {
                assert!(rows
                    .iter()
                    .any(|row| row.plain().contains("网页中没有可读取的正文")));
                assert_eq!(alarmed(&rows), "");
            }
        }
    }

    #[test]
    fn other_fetch_failures_keep_the_alarm_colour() {
        for result in [
            "web_fetch: HTTP 503 from https://x.example/",
            "web_fetch blocked: refusing to connect to 127.0.0.1",
        ] {
            let block = fetch("{}", result);
            assert!(alarmed(&block.lines(&RenderCtx::bare(100))).contains("失败"));
            assert!(!alarmed(&block.summary_lines(&RenderCtx::bare(100))).is_empty());
        }
    }
}

#[cfg(test)]
mod edit_mismatch_display_tests {
    use super::*;
    #[test]
    fn edit_no_match_folds_but_keeps_the_full_result() {
        let detail = "edit_file: old_string not found in a.md. The file was NOT modified.\n--- current lines 1-2 ---\nCURRENT CONTENT\n--- end current lines ---";
        let block = ToolCallBlock {
            call_id: "edit-1".into(),
            name: "edit_file".into(),
            args: r#"{"file_path":"a.md"}"#.into(),
            outcome: Outcome::Failed(detail.into()),
            dir: None,
            progress: None,
            waited: None,
            job: None,
            told: false,
        };
        assert!(!block.always_open());
        let hash = block.content_hash();
        let folded = block.summary_lines(&RenderCtx::bare(100));
        assert!(!folded
            .iter()
            .any(|line| line.plain().contains("CURRENT CONTENT")));
        assert!(folded
            .iter()
            .any(|line| line.plain().contains(&*t(Msg::EditTextMismatch))));
        assert!(block
            .lines(&RenderCtx::bare(100))
            .iter()
            .any(|line| line.plain().contains("CURRENT CONTENT")));
        assert_eq!(block.content_hash(), hash);
        assert!(matches!(&block.outcome, Outcome::Failed(text) if text == detail));
    }
    #[test]
    fn other_edit_errors_remain_open_and_a_success_shows_its_first_rows() {
        for (outcome, open) in [
            (
                Outcome::Failed("edit_file: cannot read a.md: permission denied".into()),
                true,
            ),
            (
                Outcome::Failed("edit_file: old_string appears 2 times".into()),
                true,
            ),
            (Outcome::Ok("Edited a.md".into()), false),
        ] {
            let block = ToolCallBlock {
                call_id: "edit-2".into(),
                name: "edit_file".into(),
                args: r#"{"file_path":"a.md"}"#.into(),
                outcome,
                dir: None,
                progress: None,
                waited: None,
                job: None,
                told: false,
            };
            assert_eq!(block.always_open(), open);
        }
    }
}

#[cfg(test)]
mod prompt_header_tests {
    use super::*;
    #[test]
    fn prompt_summary_is_one_sanitized_row_with_width_aware_elision() {
        let prompt = UserSaid::new("\x1b[31m中文问题\r\n后续内容 ".repeat(100));
        let hash = prompt.content_hash();
        let header = prompt.prompt_header(20).unwrap();
        assert!(header.width() <= 20);
        assert!(header.plain().contains('…'));
        assert!(!header.plain().contains('\x1b'));
        assert!(!header.plain().contains('\n'));
        assert_eq!(prompt.content_hash(), hash);
    }
}

#[cfg(test)]
mod user_clipboard_tests {
    use super::*;

    #[test]
    fn user_prompt_is_decoration_but_literal_chevrons_and_indents_are_text() {
        let ctx = RenderCtx::bare(40);
        for text in ["你好世界", "❯ literal", "  indented"] {
            let user = UserSaid::new(text.into());
            let lines = user.lines(&ctx);
            assert_eq!(lines[0].selected_text(0, 40).trim_end(), text);
            assert_eq!(user.reading_text(&ctx), text);
            let mut frame = crate::frame::Frame::new(40, 2);
            frame.place("user", crate::frame::Rect::sized(40, 2), lines);
            assert_eq!(frame.selected_text(&frame.line_at(0).unwrap()), text);
            if text == "你好世界" {
                assert_eq!(frame.selected_text(&frame.word_at(3, 0).unwrap()), text);
            }
            let header = user.prompt_header(40).unwrap();
            assert_eq!(header.selected_text(0, 40).trim_end(), text.trim_start());
        }
        let user = UserSaid::new("abcdefghij".into());
        let lines = user.lines(&RenderCtx::bare(6));
        assert!(lines.len() > 1);
        let copied: String = lines
            .iter()
            .map(|line| line.selected_text(0, 6).trim_end().to_owned())
            .collect();
        assert_eq!(copied, "abcdefghij");
    }
}
