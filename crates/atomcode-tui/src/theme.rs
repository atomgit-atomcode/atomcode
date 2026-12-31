//! Colour by role — resolved against the colours the terminal actually renders.
//!
//! # Why this is not a table of colour numbers
//!
//! It was, twice, and it was unreadable both times: bright cyan headings on a
//! white terminal, then dark blue ones on a black terminal. Hand-picking an
//! ANSI slot per role per theme cannot work, for two reasons that no amount of
//! care removes:
//!
//! * **A slot is not a colour.** `38;5;14` means "whatever *this* terminal calls
//!   bright cyan", which is the point — the UI sits inside the user's own
//!   scheme rather than fighting it — but it also means the author cannot know
//!   whether it will read. A scheme where slot 14 is a muted teal on a charcoal
//!   background is a legitimate scheme, and a table cannot see it.
//! * **Light and dark is one bit for a continuous question.** Two terminals can
//!   both be "dark" and disagree by 40% of the luminance range, and any single
//!   detection signal (OSC 11, `COLORFGBG`, a config line) can be missing,
//!   stale, or wrong — at which point a table is confidently inverted.
//!
//! So nothing here picks a colour. A role names *candidates in order of
//! preference*, and the resolver keeps the first one that is measurably legible
//! against the measured background. Nothing qualifying is itself an answer: the
//! colour is then synthesised, by pushing the candidate away from the
//! background until it reads. The one-bit question disappears — there is no
//! light branch and no dark branch, only a contrast ratio.
//!
//! # Resolution happens exactly once
//!
//! A module writes `Role::Accent`, never a colour, and never a `Theme`. The
//! role travels inside the `Style` as [`Color::Role`] and is resolved in
//! [`crate::ansi::sgr`], the single place that holds the measured
//! [`crate::caps::Caps`]. That is what makes this enforceable rather than
//! conventional: a module *cannot* resolve against the wrong palette, because
//! it is never given one. (It used to be given one, and `content.rs` promptly
//! hard-coded `Theme::Dark` — which is how a whole transcript stayed dark on a
//! light screen.)
//!
//! **Some roles deliberately have no colour.** `Secondary` and `ToolName`
//! resolve to `None`, meaning "emit no SGR" — the terminal's own foreground,
//! which is legible by construction. Body text that insists on a colour is body
//! text that clashes with half the colour schemes in the world.

use crate::caps::{Caps, Colors};
use crate::frame::{Color, Style};
use atomcode_i18n::product::{t as pt, Msg as PMsg};

/// A colour as the terminal renders it.
pub type Rgb = (u8, u8, u8);

/// Which way the background leans. Derived from a measurement, never guessed,
/// and used only where a direction genuinely is the question — which way a
/// raised panel should move.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

/// What a piece of text *is*, which is what decides its colour.
///
/// A module asks for `Role::Error`, never for red. That is what lets the
/// palette change in one place, and what `gates/tui-layers.sh` checks for: a
/// raw colour index above this layer is the palette having been bypassed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// The product's own mark.
    Brand,
    /// Interactive emphasis: selections, the prompt, headings.
    Accent,
    /// Chrome around things: borders, rules.
    Border,
    /// Metadata subordinate to what it describes.
    Muted,
    /// Half the distance the terminal's own text keeps from the surface.
    ///
    /// For text that is skimmed rather than read — the reasoning channel, which
    /// a person opens when they want the working and skips otherwise. The
    /// brightness is the classic front end's `resumed:` rule (SGR 2 on the
    /// default foreground, ~50% intensity); the ink is this module's, so it is a
    /// colour chosen against a measured palette, held to a floor, and reportable
    /// by `--probe-terminal` — none of which the terminal's own dimming is.
    Faint,
    /// Body text — the terminal's own foreground, on purpose.
    Secondary,
    Warning,
    Error,
    Success,
    DiffAdd,
    DiffRemove,
    /// A tool's name. Uncoloured: it sits in a line that already has a marker.
    ToolName,
    /// A mode badge.
    Mode,
    /// Foreground and background of a raised panel.
    PanelFg,
    PanelBg,
    /// The band across the one row of a panel that is being pointed at.
    ///
    /// A second step from the same ground as `PanelBg`, not the panel's colours
    /// inverted: "here" is a lighter patch of the same surface. Inverting is
    /// what it used to be, and on a dark terminal that is a near-white bar
    /// across a near-black panel — the loudest thing on screen, and the only
    /// mark in this file that was a guess about how a terminal paints instead of
    /// a measurement against it.
    PanelSelBg,
    /// One line of a chart, by its position in the series.
    ///
    /// Data ink, and the only role here whose *meaning is difference*: nothing
    /// is being said about a series by giving it slot 14 rather than slot 11,
    /// except that it is not the other one. That is why it is a role with an
    /// index rather than six roles with names — a name would claim the colour
    /// meant something.
    ///
    /// Indexed into the same slots a scheme already has, so a chart reads in
    /// the person's own colours and follows them into light mode. The classic
    /// front end wrote the 256-colour indices straight into the escape
    /// (`[75, 214, 208, 154, 183, 81]`), which assumed a dark terminal and
    /// disagreed with this front end about every one of them.
    Series(u8),
    /// One step of a heat ramp: how much, as a shade rather than a number.
    ///
    /// `0` is a day inside the range with nothing on it and `HEAT - 1` is the
    /// busiest. Computed from the terminal's own background and accent rather
    /// than picked from fixed slots, because a ramp is the one thing that
    /// *must* follow the ground it is drawn on: the classic front end's
    /// `[231, 217, 210, 174, 131, 88]` goes white → deep red, which reads as a
    /// ramp on a light terminal and as a row of bright blocks fading to
    /// invisible on a dark one.
    Heat(u8),
}

/// How many lines a chart can tell apart before it starts round-tripping.
pub const SERIES: u8 = 6;
/// How many steps the heat ramp has, counting the empty one.
pub const HEAT: u8 = 6;

/// Every role, so a check can walk them instead of keeping a list in step.
pub const ROLES: [Role; 28] = [
    Role::Brand,
    Role::Accent,
    Role::Border,
    Role::Muted,
    Role::Faint,
    Role::Secondary,
    Role::Warning,
    Role::Error,
    Role::Success,
    Role::DiffAdd,
    Role::DiffRemove,
    Role::ToolName,
    Role::Mode,
    Role::PanelFg,
    Role::PanelBg,
    Role::PanelSelBg,
    Role::Series(0),
    Role::Series(1),
    Role::Series(2),
    Role::Series(3),
    Role::Series(4),
    Role::Series(5),
    Role::Heat(0),
    Role::Heat(1),
    Role::Heat(2),
    Role::Heat(3),
    Role::Heat(4),
    Role::Heat(5),
];

/// xterm's sixteen, the fallback for a terminal that will not say what its own
/// are. Being wrong here costs contrast, not correctness: the resolver checks
/// whatever it is given, so a bad assumption is caught by the same arithmetic
/// that catches a bad scheme.
const XTERM: [Rgb; 16] = [
    (0x00, 0x00, 0x00),
    (0xcd, 0x00, 0x00),
    (0x00, 0xcd, 0x00),
    (0xcd, 0xcd, 0x00),
    (0x00, 0x00, 0xee),
    (0xcd, 0x00, 0xcd),
    (0x00, 0xcd, 0xcd),
    (0xe5, 0xe5, 0xe5),
    (0x7f, 0x7f, 0x7f),
    (0xff, 0x00, 0x00),
    (0x00, 0xff, 0x00),
    (0xff, 0xff, 0x00),
    (0x5c, 0x5c, 0xff),
    (0xff, 0x00, 0xff),
    (0x00, 0xff, 0xff),
    (0xff, 0xff, 0xff),
];

/// What the terminal actually renders: its background, and its sixteen slots.
///
/// Every field is a measurement with a fallback, and [`Palette::measured`] says
/// how much of it is real — which is what `--probe-terminal` prints, because a
/// palette that silently fell back to assumptions is the failure worth seeing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    bg: Rgb,
    bg_measured: bool,
    /// What the terminal draws ordinary text in, if it said. Body text uses the
    /// terminal's own foreground and therefore needs no number; [`Role::Muted`]
    /// does, because "quieter than that" is a measurement against it rather
    /// than a slot a scheme author guessed at.
    fg: Option<Rgb>,
    slots: [Option<Rgb>; 16],
}

impl Default for Palette {
    fn default() -> Self {
        Self::assumed(Theme::Dark)
    }
}

impl Palette {
    /// Nothing measured: xterm's slots on a black or white ground.
    pub const fn assumed(theme: Theme) -> Self {
        Self {
            bg: match theme {
                Theme::Dark => (0, 0, 0),
                Theme::Light => (0xff, 0xff, 0xff),
            },
            bg_measured: false,
            fg: None,
            slots: [None; 16],
        }
    }

    pub fn with_background(mut self, rgb: Rgb) -> Self {
        self.bg = rgb;
        self.bg_measured = true;
        self
    }

    pub fn with_foreground(mut self, rgb: Rgb) -> Self {
        self.fg = Some(rgb);
        self
    }

    pub fn with_slot(mut self, n: u8, rgb: Rgb) -> Self {
        if let Some(slot) = self.slots.get_mut(n as usize) {
            *slot = Some(rgb);
        }
        self
    }

    pub fn background(&self) -> Rgb {
        self.bg
    }

    /// The terminal's own text colour, when it answered for it.
    pub fn foreground(&self) -> Option<Rgb> {
        self.fg
    }

    /// Whether the terminal itself said what this slot renders as.
    ///
    /// The distinction is the whole of [`Role::Muted`]'s bug report. A slot the
    /// terminal did not answer is xterm's value for a *different* terminal's
    /// scheme — plausible-looking, and the reason a status line measured at
    /// 4.7:1 arrived on screen nearer 3:1: the arithmetic was right about a
    /// colour nobody was rendering.
    pub fn answered(&self, n: u8) -> bool {
        self.slots.get(n as usize).is_some_and(Option::is_some)
    }

    /// Whether the background came from the terminal rather than an assumption.
    pub fn background_measured(&self) -> bool {
        self.bg_measured
    }

    /// How many of the sixteen the terminal reported.
    pub fn measured(&self) -> usize {
        self.slots.iter().filter(|s| s.is_some()).count()
    }

    /// What the terminal renders for a slot, or xterm's value for it.
    pub fn slot(&self, n: u8) -> Rgb {
        let i = (n as usize).min(15);
        self.slots[i].unwrap_or(XTERM[i])
    }

    /// What the terminal renders for any index, above the scheme's own sixteen
    /// included.
    ///
    /// Slots 0..15 are the person's scheme and only the terminal can say what
    /// they are; 16 and up are the standard cube and ramp, which every
    /// 256-colour terminal renders identically. That asymmetry is the whole
    /// reason a computed surface can be placed at all on a terminal that never
    /// answered — see [`cube`].
    pub fn rendered(&self, n: u8) -> Rgb {
        if n < 16 {
            self.slot(n)
        } else {
            cube(n)
        }
    }

    /// Which way the background leans.
    pub fn theme(&self) -> Theme {
        if luminance(self.bg) > 0.18 {
            Theme::Light
        } else {
            Theme::Dark
        }
    }
}

// ---- the arithmetic -----------------------------------------------------

/// WCAG relative luminance, 0.0 (black) to 1.0 (white).
pub fn luminance((r, g, b): Rgb) -> f32 {
    fn linear(c: u8) -> f32 {
        let c = c as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

/// WCAG contrast ratio, 1.0 (identical) to 21.0 (black on white).
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (x, y) = (luminance(a), luminance(b));
    let (hi, lo) = if x > y { (x, y) } else { (y, x) };
    (hi + 0.05) / (lo + 0.05)
}

fn mix((ar, ag, ab): Rgb, (br, bg_, bb): Rgb, t: f32) -> Rgb {
    let f = |a: u8, b: u8| {
        (a as f32 + (b as f32 - a as f32) * t)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    (f(ar, br), f(ag, bg_), f(ab, bb))
}

/// Push `base` away from `bg` until it reads, keeping as much of it as possible.
///
/// Both directions are tried and the *smaller* move wins, so a colour stays
/// recognisably itself: on a charcoal background a warning brightens rather
/// than turning white, and on paper it darkens rather than turning black.
/// When neither direction reaches `need` — a mid-grey background, where nothing
/// can — the best available is returned rather than an error, because a
/// slightly-too-low contrast is a far better answer than no colour at all.
fn lift(base: Rgb, bg: Rgb, need: f32) -> Rgb {
    if contrast(base, bg) >= need {
        return base;
    }
    const STEPS: u8 = 24;
    let mut best = base;
    let mut best_ratio = contrast(base, bg);
    let mut winner: Option<(u8, Rgb)> = None;
    for toward in [(255, 255, 255), (0, 0, 0)] {
        for step in 1..=STEPS {
            let c = mix(base, toward, step as f32 / STEPS as f32);
            let ratio = contrast(c, bg);
            if ratio > best_ratio {
                best_ratio = ratio;
                best = c;
            }
            if ratio >= need {
                // The smaller move keeps more of the original hue.
                if winner.is_none_or(|(s, _)| step < s) {
                    winner = Some((step, c));
                }
                break;
            }
        }
    }
    winner.map(|(_, c)| c).unwrap_or(best)
}

/// The theme a person asked for, if they asked: `ATOMCODE_THEME`, else `named`
/// (the surface row's `theme`, which the launcher fills from `--theme` or
/// `[ui] theme`). `None` — and `auto` — mean measure the terminal.
///
/// One place for the order, so the screen and `--probe-terminal` cannot
/// disagree about which palette is in force. The env var wins: it is how a
/// person overrides one session without editing the tree they share with
/// everyone else.
pub fn forced(named: Option<&str>) -> Result<Option<Theme>, String> {
    let env = std::env::var("ATOMCODE_THEME")
        .ok()
        .filter(|v| !v.is_empty());
    named_theme(env.as_deref().or(named))
}

fn named_theme(named: Option<&str>) -> Result<Option<Theme>, String> {
    match named {
        None | Some("auto") => Ok(None),
        Some("dark") => Ok(Some(Theme::Dark)),
        Some("light") => Ok(Some(Theme::Light)),
        Some(other) => Err(pt(PMsg::TuiThemeNotAutoDarkLight {
            value: &other.to_string(),
        })
        .into_owned()),
    }
}

/// The contrast a role must clear against the background.
///
/// The floors were raised in response to exactly the complaint "the palette is
/// correct and still hard to read": the resolver is designed to *stop at* the
/// floor — [`quietest`] picks the dimmest ink that qualifies, [`lift`] halts the
/// moment the ratio clears — so a floor set at the legal minimum produces a
/// palette that sits on the legal minimum everywhere, all at once. WCAG AA
/// (4.5) is a threshold below which text is *faulty*, not a target at which
/// text is comfortable; terminals render small monospace glyphs through video
/// compression and antialiasing that a printed page never meets, so the target
/// here is the AAA band (7.0) for anything carrying meaning — an error, a diff
/// half, the line that says which model is running.
///
/// - **7.0** — meaning-carrying ink: errors, diffs, warnings, success, the
///   brand and accent marks.
/// - **4.5** — [`Role::Muted`]. AA, and no higher: a muted role's whole job is
///   to recede, and most schemes' dim grey (slot 8) lands around 5:1 on a dark
///   ground. A 6.0 target rejected that grey and stepped up to the *louder* slot
///   7 — a status row and its prose in the same near-white, the opposite of
///   muted (see `muted_uses_the_schemes_dim_grey_when_the_terminal_reports_one`).
///   AA keeps it readable while letting the scheme's own recessive ink through.
/// - **4.5** — [`Role::Mode`]. A badge sits on a filled ground it does not
///   control; AA there, bold weight does the rest.
/// - **3.0** — [`Role::Border`] alone. Lines are chrome, not prose: a border
///   that shouted would be a border competing with the words, and its
///   legibility is carried by shape (a rule, a box edge), not by colour.
fn floor(role: Role) -> f32 {
    match role {
        Role::Border => 3.0,
        // Chart ink: it has to read, but it is not prose and it is not asked to
        // carry a sentence. The same floor a mode badge gets.
        Role::Mode | Role::Series(_) => 4.5,
        // A filled square, not a letter. A text floor does not apply to it and
        // *cannot*: the emptiest step's whole job is to sit just off the
        // surface, and a rule that forced it to read as ink would destroy the
        // ramp it is the bottom of. What has to be true instead — each step
        // visibly more than the one below — is its own criterion
        // (`a_heat_ramp_climbs_on_any_ground`).
        Role::Heat(_) => 0.0,
        // Lowered from 6.0 on the release branch, to sit where the classic
        // front end's metadata sits. Kept.
        Role::Muted => 4.5,
        // Not a legibility target — half of Muted's, which is what the role *is*
        // (see [`Role::Faint`]). It exists so the sweep over [`ROLES`] has a
        // number to hold the derived ink to, and it is the one floor here that is
        // a consequence rather than a decision.
        Role::Faint => 1.8,
        _ => 7.0,
    }
}

/// How far [`Role::Muted`] is pulled from the terminal's own text colour toward
/// its background — the whole definition of the role, when the terminal has
/// told us both ends.
///
/// Two measured values and one ratio, instead of a slot number that means
/// "whatever this terminal calls bright black". On a scheme whose foreground
/// reads against its background, a third of the way is a grey that visibly
/// recedes and still lands around 6:1 on a dark ground and 7:1 on paper — the
/// range a person reads as "secondary text" without leaning in. `lift` raises it
/// further if the terminal's own foreground is itself dim, so the floor holds
/// whatever the scheme is.
const MUTED_REACH: f32 = 0.35;

/// How much louder than the measured mix ([`muted_ink`]) a scheme's own slot
/// may be and still be used for [`Role::Muted`]: 10%, so a scheme whose dim
/// grey is the same grey by another name keeps it, and one whose quietest
/// readable slot is a near-white does not.
const SLOT_LEEWAY: f32 = 1.10;

/// How much of the terminal's own text contrast [`Role::Muted`] may keep.
///
/// [`MUTED_REACH`] says where the mix *starts*; this says where it may end up.
/// Both are needed, because `lift` raises the mix to the floor whenever the
/// scheme's own text is dim: on a scheme whose prose sits at that floor
/// (Solarized either polarity, anything around 4.5:1) the lifted ink arrives
/// level with the prose — measured 0.98× on Solarized Dark and 1.12× on a
/// 4.05:1 scheme — and "recedes" stops being visible at all. A fifth off reads
/// as a recession without the metadata going illegible.
///
/// The two close one failure from either end: [`SLOT_LEEWAY`] keeps a scheme's
/// own slot from being louder than the mix, this keeps the mix from being
/// louder than the prose.
const MUTED_CEILING: f32 = 0.8;

/// How far [`Role::Faint`] is pulled from the terminal's own text toward its
/// background — half the way.
///
/// Half is not arbitrary: it is the brightness the classic front end draws its
/// `resumed:` rule and label with (SGR 2 on the default foreground, "~50%
/// intensity"), so the two front ends agree about how far back "skimmed" text
/// sits. The look is the classic one; the mechanism is this module's — an ink
/// chosen against a measured palette, held to a floor, and printable by
/// `--probe-terminal`, none of which the terminal's own dimming is.
const FAINT_REACH: f32 = 0.5;

/// Ink for metadata: the terminal's own text colour, moved toward its
/// background, held at the floor. `None` when nothing measured anchors the
/// colour at all.
///
/// The anchor is the terminal's own foreground when it answered for it. When it
/// did not — OSC 10 is not implemented everywhere, and answering for the
/// background is not a promise to answer for this — the *direction* is still a
/// measurement, and xterm's default foreground for that direction is the right
/// thing to start from. That is a milder assumption than the one this module
/// refuses elsewhere: it does not guess which way the terminal leans, it only
/// fills in the far end of a direction that was measured.
fn muted_ink(p: &Palette, need: f32) -> Option<Rgb> {
    let anchor = p.foreground().or_else(|| {
        p.background_measured().then(|| match p.theme() {
            Theme::Dark => XTERM[7],
            Theme::Light => XTERM[0],
        })
    })?;
    Some(lift(
        mix(anchor, p.background(), MUTED_REACH),
        p.background(),
        need,
    ))
}

/// The slots a role will accept, best first. Meaning, not brightness — which
/// one survives is decided by measurement.
fn candidates(role: Role) -> &'static [u8] {
    match role {
        Role::Brand => &[13, 5],
        Role::Accent => &[14, 6, 12, 4],
        Role::Border => &[6, 14, 12, 4],
        Role::Muted => &[8, 7, 15, 0],
        Role::Warning => &[11, 3],
        Role::Error | Role::DiffRemove => &[9, 1],
        Role::Success | Role::DiffAdd => &[10, 2],
        Role::Mode => &[12, 4, 13, 5],
        Role::Secondary
        | Role::ToolName
        | Role::Faint
        | Role::PanelFg
        | Role::PanelBg
        | Role::PanelSelBg => &[],
        // Mixed, not chosen: see [`Role::Heat`].
        Role::Heat(_) => &[],
        // Six hues a scheme is near certain to have set apart from each other,
        // bright first and the dim twin behind it. Round-tripped rather than
        // extended past six: a seventh line a reader cannot name is worse than
        // a seventh line that shares a colour with the first.
        Role::Series(n) => match n % SERIES {
            0 => &[14, 6],
            1 => &[11, 3],
            2 => &[13, 5],
            3 => &[10, 2],
            4 => &[12, 4],
            _ => &[9, 1],
        },
    }
}

/// How far off the panel the *emptiest* heat step sits.
///
/// Not zero: a cell the same colour as its surface is a hole in the grid, and
/// the grid is the thing being read — where the gaps are is half of what a
/// calendar says. Small enough that it still reads as "nothing happened".
const HEAT_FLOOR: f32 = 0.10;

/// Which slot the accent resolved to, for a role that mixes rather than picks.
///
/// Asked of [`resolve`] rather than hard-coded, so a ramp built out of the
/// accent stays the same colour as everything else the accent draws.
fn accent_slot(caps: Caps) -> u8 {
    match resolve(Role::Accent, caps) {
        Some(Color::Ansi(n)) => n,
        // Truecolor terminals resolve the accent to an exact colour rather than
        // a slot; the first candidate is the slot it was chosen from.
        _ => candidates(Role::Accent).first().copied().unwrap_or(6),
    }
}

/// A raised surface: the background moved a little away from itself, so a panel
/// reads as sitting on top rather than as a hole.
fn panel_bg(p: &Palette) -> Rgb {
    panel_ground(p, PANEL_REACH)
}

/// How far a raised surface is moved off the screen's own background.
const PANEL_REACH: f32 = 0.12;
/// How far the band on the pointed-at row is moved: the same direction again, so
/// it is the same surface one step brighter rather than a second colour. Small
/// on purpose — this marks a row, it does not shout about it, and the whole
/// complaint about the thing it replaces was that it shouted.
const PANEL_SEL_REACH: f32 = 0.24;

/// A panel surface `reach` of the way off the background, in the direction the
/// theme leans. Two of these are one surface and the row being pointed at on it.
fn panel_ground(p: &Palette, reach: f32) -> Rgb {
    let toward = match p.theme() {
        Theme::Dark => (255, 255, 255),
        Theme::Light => (0, 0, 0),
    };
    mix(p.background(), toward, reach)
}

/// The colour for a role, or `None` for "leave the terminal's own".
///
/// The single resolution point. Everything above states a role.
pub fn resolve(role: Role, caps: Caps) -> Option<Color> {
    let p = &caps.palette;
    match role {
        Role::Secondary | Role::ToolName => None,
        Role::PanelBg => Some(exact(panel_bg(p), caps.colors, p)),
        Role::PanelSelBg => Some(exact(panel_ground(p, PANEL_SEL_REACH), caps.colors, p)),
        // The accent, mixed into the background by how much there was. Step 0
        // is the panel's own surface — a day in range with nothing on it, which
        // has to read as part of the grid rather than as a hole in it, so it is
        // drawn and not left blank. Steps climb to the accent at full strength.
        Role::Heat(n) => {
            let step = f32::from(n.min(HEAT - 1)) / f32::from(HEAT - 1);
            let ink = p.slot(accent_slot(caps));
            Some(exact(
                mix(panel_bg(p), ink, HEAT_FLOOR + (1.0 - HEAT_FLOOR) * step),
                caps.colors,
                p,
            ))
        }
        Role::PanelFg => {
            // Read against the panel, not against the screen behind it.
            let on = panel_bg(p);
            let ink = if contrast((255, 255, 255), on) >= contrast((0, 0, 0), on) {
                (255, 255, 255)
            } else {
                (0, 0, 0)
            };
            Some(exact(ink, caps.colors, p))
        }
        // Half the distance the terminal's own text keeps from the surface. Same
        // anchoring as [`muted_ink`]: xterm's default fills the far end when the
        // terminal did not answer for its own text.
        //
        // And when it answered for nothing at all (Windows, where the palette is
        // never queried; a terminal that ignores OSC 10/11), the same mix from
        // the assumed ends — xterm's text for the assumed direction, over the
        // assumed ground. Not the synthesiser: with no truecolor it picks the
        // *loudest* candidate slot, which is right for an error and the opposite
        // of this role, and with no candidates it fell to slot 7 — body-text grey
        // on a dark screen, and 1.26:1 on white, under this role's own floor.
        Role::Faint => {
            let anchor = p.foreground().unwrap_or(match p.theme() {
                Theme::Dark => XTERM[7],
                Theme::Light => XTERM[0],
            });
            let ink = lift(
                mix(anchor, p.background(), FAINT_REACH),
                p.background(),
                floor(role),
            );
            Some(match caps.colors {
                Colors::Ansi256 => legible_index(ink, p.background(), floor(role)),
                _ => exact(ink, caps.colors, p),
            })
        }
        Role::Muted => {
            let need = floor(role);
            // The scheme's own dim slot — but only a slot the terminal said it
            // renders as. An unanswered slot is xterm's value, i.e. a guess
            // about someone else's scheme, and for this role it is a *reliably*
            // wrong guess: slot 8's whole job in most schemes is to be the
            // dimmest grey there is. Believing it is how a status line that
            // measured 4.7:1 arrived on screen nearer 3:1. See
            // [`Palette::answered`].
            //
            // And it has to be the *quietest* slot that reads, not the first
            // that reads: "quietest" cannot be a fixed order, because slot 8 is
            // the dim one on a dark ground and one of the loud ones on a light
            // ground. Contrast knows which way round the scheme is; a list of
            // slot numbers does not.
            //
            // And quieter than the terminal's own text, when it said what that
            // is: a slot that clears the floor can still be *louder* than the
            // prose. Solarized Dark is the case — its bright black (slot 8) is
            // the background colour, so the quietest slot that reads is slot 7,
            // a near-white well above its own body text (#839496). Taking it drew
            // reasoning and metadata brighter than the answer they sit beside.
            // The measured mix below is the right answer then.
            //
            // And *meaningfully* quieter, not quieter by a shade: Catppuccin
            // Mocha's slot 8 (#585b70) misses the floor, so the quietest slot
            // that reads is its white (#a6adc8, 7.4:1) against body text at
            // 11.3:1 — commands and reasoning drawn nearly as loud as the prose
            // (a cmux user's report, 2026-09-30). The measured mix is the yard-
            // stick: the scheme's slot keeps its place while it is within
            // [`SLOT_LEEWAY`] of the mix's loudness, and gives way beyond it.
            let bg = p.background();
            // Cap before measuring: [`SLOT_LEEWAY`] below compares the scheme's
            // slot against the mix this role will actually use, so the mix has
            // to be the capped one — see [`MUTED_CEILING`]. Quieter-than-prose
            // wins over the floor here: the floor keeps metadata legible, it is
            // not a target to rise to. And only when the terminal said what its
            // own text is, like the slot path — an assumed foreground is a guess
            // about someone else's scheme, and a guess is not a measurement to
            // cap against.
            let need = match p.foreground() {
                Some(fg) => need.min(contrast(fg, p.background()) * MUTED_CEILING),
                None => need,
            };
            let mixed = muted_ink(p, need);
            if let Some(n) = quietest(role, caps, true) {
                let slot = contrast(p.slot(n), bg);
                let quieter_than_prose = p.foreground().is_none_or(|fg| slot < contrast(fg, bg));
                let near_the_mix = mixed.is_none_or(|ink| slot <= contrast(ink, bg) * SLOT_LEEWAY);
                if quieter_than_prose && near_the_mix {
                    return Some(Color::Ansi(n));
                }
            }
            // Otherwise the two measured ends: the terminal's own text colour,
            // moved toward its own background until the ink recedes. Truecolor
            // keeps the ratio that was just computed; a 256-colour terminal
            // gets the nearest standard index that still clears the floor (the
            // nearest by distance alone landed a step under it on blue and
            // green grounds); sixteen colours get the nearest slot, which is the
            // honest answer when slots are the only vocabulary there is.
            if let Some(ink) = mixed {
                return Some(match caps.colors {
                    Colors::Ansi256 => legible_index(ink, bg, need),
                    _ => exact(ink, caps.colors, p),
                });
            }
            // Without measurements, a sixteen-colour terminal can only use a
            // palette slot. Pick the quietest readable grey before falling back
            // to synthesis, which favours maximum contrast at this depth.
            if caps.colors == Colors::Ansi16 {
                if let Some(slot) = quietest(role, caps, false) {
                    return Some(Color::Ansi(slot));
                }
            }
            synthesise(role, caps)
        }
        _ => from_slots(role, caps),
    }
}

/// The candidate slot for `role` that reads with the *least* contrast — the
/// quietest ink that still clears the floor.
///
/// `only_answered` restricts it to slots the terminal reported the colour of.
fn quietest(role: Role, caps: Caps, only_answered: bool) -> Option<u8> {
    let p = &caps.palette;
    let bg = p.background();
    let need = floor(role);
    candidates(role)
        .iter()
        .copied()
        .filter(|&n| (!only_answered || p.answered(n)) && contrast(p.slot(n), bg) >= need)
        .min_by(|&a, &b| {
            contrast(p.slot(a), bg)
                .partial_cmp(&contrast(p.slot(b), bg))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
}

/// Keep the role's hue and move the lightness: the colour's own anchor is the
/// first candidate, which in a measured scheme is what the role *is*.
///
/// Used when nothing the scheme offers reads — including the case where nothing
/// was measured at all.
fn synthesise(role: Role, caps: Caps) -> Option<Color> {
    let p = &caps.palette;
    let truecolor = caps.colors == Colors::True;
    let need = floor(role);
    let bg = p.background();
    let slots = candidates(role);
    let mut base = slots.first().map(|&n| p.slot(n)).unwrap_or(bg);
    // A scheme whose slot for this role is essentially grey gives the
    // synthesiser no hue to preserve, and every role would come out the same
    // grey — an error indistinguishable from a heading. Fall back to the
    // standard hue for the slot, which at least keeps red red.
    if chroma(base) < 12 {
        if let Some(&n) = slots.first() {
            base = XTERM[n as usize];
        }
    }
    if truecolor {
        return Some(Color::rgb(lift(base, bg, need)));
    }
    // 256 colours: the cube and ramp are the standard, rendered the same by
    // every such terminal (see [`cube`]), so the lifted colour has an index
    // nearby — the nearest one that still clears the floor. The sixteen alone
    // were the bug: on white, xterm's yellow and green are the *best* of their
    // candidates and still read at 1.7:1 and 2.2:1, so a warning and every
    // added diff line were near-invisible on Terminal.app and on Windows
    // Terminal, which both run at 256.
    if caps.colors == Colors::Ansi256 {
        return Some(legible_index(lift(base, bg, need), bg, need));
    }
    // Sixteen colours have no such vocabulary, so take the least bad slot
    // rather than the most preferred one.
    let best = slots
        .iter()
        .copied()
        .max_by(|&a, &b| {
            contrast(p.slot(a), bg)
                .partial_cmp(&contrast(p.slot(b), bg))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(7);
    Some(Color::Ansi(best))
}

/// The slot table's answer: the first candidate the user's own scheme defines
/// that measurably reads, or a synthesis from the best candidate there is.
///
/// This is what keeps the UI inside the colours the person chose, and it is the
/// right answer whenever the slots are real — either because the terminal
/// reported them, or because nothing at all was measured and the assumptions
/// then agree with each other.
fn from_slots(role: Role, caps: Caps) -> Option<Color> {
    let p = &caps.palette;
    let bg = p.background();
    let need = floor(role);
    // First choice: a slot the user's own scheme already defines, that
    // measurably reads. This is the case that keeps the UI inside their
    // colours instead of imposing ours.
    if let Some(&n) = candidates(role)
        .iter()
        .find(|&&n| contrast(p.slot(n), bg) >= need)
    {
        return Some(Color::Ansi(n));
    }
    synthesise(role, caps)
}

/// The colour xterm's index table renders for index `n`, 16 and up.
///
/// 16..231 is the 6×6×6 cube, 232..255 the 24-step grey ramp. Both are part of
/// the *standard*, not of anybody's scheme: unlike slots 0..15 — which a person
/// redefines in their profile, so assuming one is assuming someone else's
/// colours — every 256-colour terminal draws these the same. That is what makes
/// them usable on a terminal that answered nothing at all, which is the state
/// every Windows terminal is in (the palette query needs a tty descriptor;
/// see `surface::query_terminal`).
fn cube(n: u8) -> Rgb {
    match n {
        0..=15 => XTERM[n as usize],
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 0x5f, 0x87, 0xaf, 0xd7, 0xff];
            let i = n as usize - 16;
            (LEVELS[i / 36 % 6], LEVELS[i / 6 % 6], LEVELS[i % 6])
        }
        // 8, 18, ... 238 — xterm's ramp starts at eight, not zero, so the first
        // step is a grey that is *not* the black it would otherwise equal.
        232..=255 => {
            let g = 8 + 10 * (n - 232);
            (g, g, g)
        }
    }
}

/// An exact colour when the terminal has one, and the nearest index when it does
/// not — a panel is a background, and a wrong background is worse than a plain
/// one.
///
/// The search runs over all 256 indices on a 256-colour terminal, not just the
/// scheme's sixteen. Sixteen was the bug: the surfaces this resolves are the
/// background moved a *little* (12% and 24% of the way to white), and on a black
/// ground the nearest of the sixteen to `#1f1f1f` is slot 0 — black — so the
/// raised panel came out identical to the screen and the pointed-at row
/// identical to the panel. The cube has an index for every hexstep and the ramp
/// steps by ten, so both land on something that is actually a step away. Ties go
/// to the lower index, so a slot the person's own scheme defines still wins
/// whenever it is exactly as close as a cube entry.
///
/// Sixteen colours have no such vocabulary — there, any answer that is not the
/// ground is also not a colour the person chose — so an [`Colors::Ansi16`]
/// terminal keeps the old behaviour and its panels stay flat. Inventing a slot
/// there is the guess this module refuses everywhere else.
fn exact(rgb: Rgb, colors: Colors, p: &Palette) -> Color {
    if colors == Colors::True {
        return Color::rgb(rgb);
    }
    let last = if colors == Colors::Ansi256 { 255 } else { 15 };
    let best = (0u8..=last)
        .min_by(|&a, &b| {
            distance(p.rendered(a), rgb)
                .partial_cmp(&distance(p.rendered(b), rgb))
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .unwrap_or(7);
    Color::Ansi(best)
}

/// Ink at 256 colours, from the standard indices (16 and up), which every
/// 256-colour terminal renders the same; the sixteen are a scheme's own and,
/// unanswered, a guess. [`exact`] is the right door for a *surface*, which
/// wants to be near a colour and has no floor; ink has one, and
/// nearest-by-distance alone can land a step under it.
///
/// In order:
///
/// 1. the index nearest `target` that keeps its hue and clears `need`;
/// 2. the same hue at the AA floor (4.5), the one that reads best — the cube
///    has six levels a channel, and on white no yellow in it reaches 7:1
///    (`#5f5f00` is 6.7:1). Without this step a warning came out `#3a3a3a`:
///    legible, and no longer a warning;
/// 3. whatever clears `need`, nearest — a target with no hue to keep (metadata
///    grey) lands here directly;
/// 4. the index that reads best, where nothing can (a mid-tone ground).
fn legible_index(target: Rgb, bg: Rgb, need: f32) -> Color {
    // Every role is resolved per span, per frame (`ansi::sgr`), and a search
    // over 240 indices is ~5µs where a slot pick is ~0.2µs. The answer is a
    // pure function of three small values, and a screen asks the same handful
    // over and over, so it is remembered.
    thread_local! {
        static SEEN: std::cell::RefCell<std::collections::HashMap<(Rgb, Rgb, u32), Color>> =
            std::cell::RefCell::new(std::collections::HashMap::new());
    }
    let key = (target, bg, need.to_bits());
    if let Some(hit) = SEEN.with(|seen| seen.borrow().get(&key).copied()) {
        return hit;
    }
    let found = search_legible_index(target, bg, need);
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        // A palette change brings new keys; a few roles on a few grounds is
        // all a session produces, so this bound is only a backstop.
        if seen.len() > 1024 {
            seen.clear();
        }
        seen.insert(key, found);
    });
    found
}

fn search_legible_index(target: Rgb, bg: Rgb, need: f32) -> Color {
    // Luminance and hue come from a table rather than raising 240 colours to
    // the 2.4th power on every miss.
    let table = standard_indices();
    let ground = luminance(bg);
    let target_hue = hue(target);
    let near = |n: u8| distance(cube(n), target);
    let reads = |n: u8| {
        let (hi, lo) = {
            let x = table[n as usize].0;
            if x > ground {
                (x, ground)
            } else {
                (ground, x)
            }
        };
        (hi + 0.05) / (lo + 0.05)
    };
    let same_hue = |n: u8| match (target_hue, table[n as usize].1) {
        (Some(a), Some(b)) => {
            let d = (a - b).abs();
            d.min(360.0 - d) <= HUE_KEPT
        }
        _ => false,
    };
    let all = || 16u8..=255;
    let n = all()
        .filter(|&n| same_hue(n) && reads(n) >= need)
        .min_by(|&a, &b| near(a).total_cmp(&near(b)))
        .or_else(|| {
            all()
                .filter(|&n| same_hue(n) && reads(n) >= need.min(AA))
                .max_by(|&a, &b| reads(a).total_cmp(&reads(b)))
        })
        .or_else(|| {
            all()
                .filter(|&n| reads(n) >= need)
                .min_by(|&a, &b| near(a).total_cmp(&near(b)))
        })
        .or_else(|| all().max_by(|&a, &b| reads(a).total_cmp(&reads(b))))
        .unwrap_or(231);
    Color::Ansi(n)
}

/// Luminance and hue of each standard index, computed once: the indices are
/// the standard's, not a scheme's, so they never change.
fn standard_indices() -> &'static [(f32, Option<f32>); 256] {
    static TABLE: std::sync::OnceLock<[(f32, Option<f32>); 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|n| (luminance(cube(n as u8)), hue(cube(n as u8)))))
}

/// WCAG AA for body text: the least a role may fall back to for its hue.
const AA: f32 = 4.5;
/// How far a hue may turn and still be the same colour by name — yellow stays
/// yellow, and does not become orange or green.
const HUE_KEPT: f32 = 20.0;

/// Hue in degrees, or `None` for a grey, which has none to keep.
fn hue(c: Rgb) -> Option<f32> {
    if chroma(c) < 12 {
        return None;
    }
    let (r, g, b) = (c.0 as f32, c.1 as f32, c.2 as f32);
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    let h = if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    Some(h * 60.0)
}

/// How much colour there is in a colour, as opposed to lightness.
fn chroma((r, g, b): Rgb) -> u8 {
    r.max(g).max(b) - r.min(g).min(b)
}

fn distance((ar, ag, ab): Rgb, (br, bg_, bb): Rgb) -> f32 {
    let d = |a: u8, b: u8| (a as f32 - b as f32).powi(2);
    d(ar, br) + d(ag, bg_) + d(ab, bb)
}

/// An exact colour, or the nearest one this terminal can actually show.
///
/// **The only door an arbitrary RGB enters a frame by.** A bitmap of a photograph
/// or a rendered chart states colours nobody chose, so — unlike a role — they
/// cannot come from the palette; but they must still be *resolved against* it.
/// Two reasons, and the second is the one that has bitten:
///
/// 1. A 24-bit sequence on a terminal that only has 256 indices is a colour the
///    terminal has to guess at, and the guesses differ.
/// 2. `Color::Rgb` means "an exact colour, from a measured triple … only the
///    palette resolver produces these" (`frame.rs`). Code that builds one
///    directly has left the palette behind, and the layering gate exists to
///    notice exactly that.
pub fn exact_colour(rgb: Rgb, caps: Caps) -> Color {
    exact(rgb, caps.colors, &caps.palette)
}

/// A picture's own 256-index colour, as this terminal can draw it.
///
/// The second door, beside [`exact_colour`], for the other way a picture states
/// colour: baked pixel art says "index 202", not "rgb(255,95,0)". `atomcode-tuix`
///'s mascot is exactly that (`mascot_color`), and on the terminals tuix supports
/// this returns the same index, so the same bytes go out.
///
/// Narrower than the cube, the index is **resolved against the palette** rather
/// than passed through. That is the one place this is stricter than tuix, which
/// gates the art on "has colour at all" and would send `38;5;202` to a sixteen
/// colour terminal — a sequence such a terminal may map to anything. Resolving
/// costs nothing on the way in and keeps the promise the layering gate makes.
pub fn indexed_colour(index: u8, caps: Caps) -> Color {
    match caps.colors {
        // The picture asks for this exact index, and this terminal has the cube.
        Colors::True | Colors::Ansi256 => Color::Ansi(index),
        // No cube: the nearest index this terminal really has.
        _ => exact(cube(index), caps.colors, &caps.palette),
    }
}

/// One line per role: what it resolved to on this terminal, and how far it
/// stands out from what it sits on.
///
/// Here rather than at the caller because taking a resolved colour apart means
/// naming `Color::Ansi` and `Color::Rgb`, and outside this file that is exactly
/// what the layering gate forbids — a diagnostic is not a reason to bypass the
/// palette. So the palette explains itself.
pub fn explain(caps: Caps) -> Vec<String> {
    let hex = |(r, g, b): Rgb| format!("#{r:02x}{g:02x}{b:02x}");
    let rgb_of = |c: Option<Color>| match c {
        Some(Color::Ansi(n)) => Some((
            format!("slot {n:<3} {}", hex(caps.palette.rendered(n))),
            caps.palette.rendered(n),
        )),
        Some(Color::Rgb(r, g, b)) => Some((format!("exact    {}", hex((r, g, b))), (r, g, b))),
        _ => None,
    };
    let panel = rgb_of(resolve(Role::PanelBg, caps)).map(|(_, c)| c);
    ROLES
        .iter()
        .map(|&role| {
            let Some((what, c)) = rgb_of(resolve(role, caps)) else {
                return format!(
                    "  {:<11} the terminal's own foreground",
                    format!("{role:?}")
                );
            };
            // `PanelBg` *is* the ground, so a contrast floor is not a question
            // it can be asked: reporting it against the screen it sits on is
            // how the one line about a raised surface read as a failure.
            if role == Role::PanelBg {
                return format!("  {:<11} {:<22} a raised surface", "PanelBg", what);
            }
            // Not a contrast question either: this role exists to be a *different*
            // patch of the same surface, and its worth is the step it makes.
            if role == Role::PanelSelBg {
                let step = rgb_of(resolve(Role::PanelBg, caps)).map(|(_, c)| c);
                let how = match step {
                    Some(step) => format!(" one step above {}", hex(step)),
                    None => String::new(),
                };
                return format!(
                    "  {:<11} {:<22} the pointed-at row on a panel{how}",
                    "PanelSelBg", what
                );
            }
            // A panel is read against the panel, not against the screen behind.
            let against = match role {
                Role::PanelFg => panel.unwrap_or_else(|| caps.palette.background()),
                _ => caps.palette.background(),
            };
            format!(
                "  {:<11} {:<22} contrast {:>5.2} (floor {:.1}) against {}",
                format!("{role:?}"),
                what,
                contrast(c, against),
                floor(role),
                hex(against)
            )
        })
        .collect()
}

/// A style carrying this role's foreground.
///
/// The role, not a colour: it is resolved once, at paint, against the palette
/// that was actually measured. No caller passes a theme, because no caller has
/// any business holding one.
pub fn fg(role: Role) -> Style {
    Style::new().fg(Color::Role(role))
}

/// A style carrying this role as a background.
pub fn bg(role: Role) -> Style {
    Style::new().bg(Color::Role(role))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps_on(bg: Rgb) -> Caps {
        Caps {
            palette: Palette::assumed(Theme::Dark).with_background(bg),
            colors: Colors::True,
            ..Caps::default()
        }
    }

    /// The resolved colour as RGB, so a test can measure what a person sees.
    fn seen(role: Role, caps: Caps) -> Option<Rgb> {
        match resolve(role, caps)? {
            Color::Rgb(r, g, b) => Some((r, g, b)),
            Color::Ansi(n) => Some(caps.palette.rendered(n)),
            Color::Role(_) => unreachable!("resolution does not produce a role"),
            Color::Picture(_) => unreachable!("resolution does not produce a picture colour"),
            Color::Chosen(..) => unreachable!("resolution does not produce a chosen colour"),
            Color::Ground => unreachable!("resolution does not produce the ground"),
        }
    }

    #[test]
    fn metadata_stays_quieter_than_the_prose_it_annotates() {
        // The over-correction this guards against: `Muted` missing a floor by a
        // hair and falling through to near-white, which is legible and wrong —
        // the whole point of the role is that it recedes.
        //
        // "Quieter" means quieter than the strongest ink on that ground, which
        // is the prose. Not quieter than the accent: a role's contrast ratio is
        // a property of its hue as much as of its brightness, and cyan on white
        // is a low-contrast accent however it is drawn. Comparing the two made
        // this test read as a hierarchy rule while it was measuring a hue.
        for bg in [
            (0x1e, 0x1e, 0x1e),
            (0, 0, 0),
            (255, 255, 255),
            (0xfd, 0xf6, 0xe3),
        ] {
            let caps = caps_on(bg);
            let muted = seen(Role::Muted, caps).unwrap();
            let ratio = contrast(muted, bg);
            assert!(ratio >= 4.5, "unreadable at {ratio:.2} on {bg:?}");
            let loudest = contrast((255, 255, 255), bg).max(contrast((0, 0, 0), bg));
            assert!(
                ratio < loudest,
                "muted ({ratio:.2}) is as loud as plain text ({loudest:.2}) on {bg:?}"
            );
        }
    }

    /// A terminal that reports its palette has a real dim grey in slot 8 — the
    /// scheme's own muted ink, whose whole job is to recede. `Role::Muted` must
    /// use it, not step up to the louder slot 7 just because the dim one misses a
    /// contrast target: a status row and its prose in the same near-white is the
    /// exact "muted renders white" bug this guards.
    /// PowerShell's classic console, as its colour table reports it (the
    /// surface reads it through the console API): a navy ground and near-white
    /// text, the Campbell slots otherwise. Muted balanced for an assumed black
    /// ground fell to about 3.4:1 here; measured, it clears the floor.
    #[test]
    fn muted_reads_on_powershells_navy() {
        let campbell = [
            (12, 12, 12),
            (197, 15, 31),
            (19, 161, 14),
            (193, 156, 0),
            (0, 55, 218),
            (1, 36, 86),
            (58, 150, 221),
            (204, 204, 204),
            (118, 118, 118),
            (231, 72, 86),
            (22, 198, 12),
            (249, 241, 165),
            (59, 120, 255),
            (180, 0, 158),
            (97, 214, 214),
            (242, 242, 242),
        ];
        let mut palette = Palette::assumed(Theme::Dark)
            .with_background((1, 36, 86))
            .with_foreground((238, 237, 240));
        for (n, rgb) in campbell.iter().enumerate() {
            palette = palette.with_slot(n as u8, *rgb);
        }
        let navy = Caps {
            palette,
            colors: Colors::Ansi256,
            ..Caps::default()
        };
        let muted = seen(Role::Muted, navy).unwrap();
        assert!(
            contrast(muted, (1, 36, 86)) >= 4.5,
            "{muted:?} on navy is {:.2}:1",
            contrast(muted, (1, 36, 86))
        );
        assert!(
            contrast(muted, (1, 36, 86)) < contrast((238, 237, 240), (1, 36, 86)),
            "and quieter than the text"
        );
    }

    #[test]
    fn an_unmeasured_sixteen_colour_screen_has_distinct_metadata() {
        let caps = Caps {
            colors: Colors::Ansi16,
            ..Caps::default()
        };
        assert_eq!(resolve(Role::Muted, caps), Some(Color::Ansi(8)));
    }

    #[test]
    fn muted_uses_the_schemes_dim_grey_when_the_terminal_reports_one() {
        // A typical dark scheme: black ground, a mid grey in slot 8 (~5.3:1) and a
        // light grey in slot 7 (~13:1), both answered by the terminal.
        let caps = Caps {
            palette: Palette::assumed(Theme::Dark)
                .with_background((0, 0, 0))
                .with_foreground((0xcc, 0xcc, 0xcc))
                .with_slot(7, (0xcc, 0xcc, 0xcc))
                .with_slot(8, (0x80, 0x80, 0x80)),
            colors: Colors::Ansi256,
            ..Caps::default()
        };
        let muted = seen(Role::Muted, caps).unwrap();
        assert_eq!(
            muted,
            (0x80, 0x80, 0x80),
            "muted must take the scheme's dim grey (slot 8), not the louder slot 7"
        );
    }

    /// Solarized Dark, as iTerm2 ships it: bright black (slot 8) *is* the
    /// background, so the quietest slot that clears the floor is slot 7 — a
    /// near-white louder than the scheme's own body text. Muted must not take it:
    /// reasoning and metadata drawn brighter than the answer read as the answer.
    ///
    /// "Not louder" is the floor of the rule; what a person needs is a *visible*
    /// recession, so the margin is asserted too — see [`MUTED_CEILING`], and note
    /// the assertion allows a tenth where the ceiling asks for a fifth, because
    /// `lift` moves in 24 steps.
    #[test]
    fn muted_is_never_louder_than_the_terminals_own_text() {
        let bg = (0x00, 0x2b, 0x36);
        let fg = (0x83, 0x94, 0x96);
        let caps = Caps {
            palette: Palette::assumed(Theme::Dark)
                .with_background(bg)
                .with_foreground(fg)
                .with_slot(0, (0x07, 0x36, 0x42))
                .with_slot(7, (0xee, 0xe8, 0xd5))
                .with_slot(8, (0x00, 0x2b, 0x36))
                .with_slot(15, (0xfd, 0xf6, 0xe3)),
            colors: Colors::True,
            ..Caps::default()
        };
        let muted = seen(Role::Muted, caps).unwrap();
        assert_ne!(muted, (0xee, 0xe8, 0xd5), "not slot 7's near-white");
        assert!(
            contrast(muted, bg) < contrast(fg, bg),
            "muted {muted:?} ({:.2}) is louder than the text it sits beside ({:.2})",
            contrast(muted, bg),
            contrast(fg, bg)
        );
        assert!(
            contrast(muted, bg) <= contrast(fg, bg) * 0.9,
            "and quieter by a visible margin, not by a hundredth: muted {muted:?} ({:.2}) against prose ({:.2})",
            contrast(muted, bg),
            contrast(fg, bg)
        );

        // The other polarity of the same failure, and the one the ceiling is
        // for: a scheme whose own text sits *below* the floor. Lifting the mix
        // to 4.5 put metadata *above* its prose — measured at 1.12× — so an
        // expanded thought read brighter than the answer it belongs to.
        let dim_bg = (0x1e, 0x1e, 0x1e);
        let dim_fg = (0x7d, 0x7d, 0x7d);
        let dim = Caps {
            palette: Palette::assumed(Theme::Dark)
                .with_background(dim_bg)
                .with_foreground(dim_fg),
            colors: Colors::True,
            ..Caps::default()
        };
        let muted = seen(Role::Muted, dim).unwrap();
        assert!(
            contrast(muted, dim_bg) <= contrast(dim_fg, dim_bg) * 0.9,
            "muted {muted:?} ({:.2}) must recede behind a prose of ({:.2})",
            contrast(muted, dim_bg),
            contrast(dim_fg, dim_bg)
        );
    }

    /// The names a person can give, and the one they cannot.
    #[test]
    fn a_named_theme_is_auto_dark_or_light() {
        assert_eq!(named_theme(None), Ok(None));
        assert_eq!(named_theme(Some("auto")), Ok(None));
        assert_eq!(named_theme(Some("dark")), Ok(Some(Theme::Dark)));
        assert_eq!(named_theme(Some("light")), Ok(Some(Theme::Light)));
        assert!(named_theme(Some("chartreuse")).is_err());
    }

    #[test]
    fn every_role_reads_against_any_background() {
        every_role_reads_at(Colors::True);
    }

    /// The same sweep at 256 colours, which is what Terminal.app and Windows
    /// Terminal run at (neither sets `COLORTERM`). Truecolor alone was checked,
    /// and on white at 256 a warning read at 1.7:1 and an added diff line at
    /// 2.2:1 — the synthesiser fell back to the sixteen slots instead of the
    /// cube a 256-colour terminal is guaranteed to have.
    #[test]
    fn every_role_reads_against_any_background_at_256_colours() {
        every_role_reads_at(Colors::Ansi256);
    }

    /// At 256 colours a role may trade the AAA target for its own hue, never
    /// below AA: a warning on white stays a yellow (`#5f5f00`, 6.7:1) rather
    /// than turning into a 7:1 grey nobody would read as a warning.
    #[test]
    fn a_warning_on_white_at_256_colours_is_still_yellow() {
        let caps = Caps {
            colors: Colors::Ansi256,
            ..caps_on((255, 255, 255))
        };
        for role in [Role::Warning, Role::Success, Role::DiffAdd, Role::Error] {
            let c = seen(role, caps).unwrap();
            assert!(contrast(c, (255, 255, 255)) >= AA, "{role:?} {c:?}");
            assert!(chroma(c) >= 12, "{role:?} lost its hue: {c:?}");
        }
        let warning = seen(Role::Warning, caps).unwrap();
        assert!(
            warning.0 == warning.1 && warning.2 < warning.0,
            "yellow: {warning:?}"
        );
    }

    fn every_role_reads_at(colors: Colors) {
        // The property the whole scheme exists for, checked over the colour
        // cube rather than over the two backgrounds someone happened to try.
        // Both shipped palettes failed this: the first was invisible on white,
        // the second on charcoal.
        let mut worst: Vec<String> = Vec::new();
        for r in (0..=255u8).step_by(51) {
            for g in (0..=255u8).step_by(51) {
                for b in (0..=255u8).step_by(51) {
                    let caps = Caps {
                        colors,
                        ..caps_on((r, g, b))
                    };
                    for role in ROLES {
                        if matches!(role, Role::PanelFg | Role::PanelBg | Role::PanelSelBg) {
                            continue; // surfaces and the ink on them, below
                        }
                        let Some(c) = seen(role, caps) else { continue };
                        let ratio = contrast(c, (r, g, b));
                        // A mid-grey background cannot reach 4.5 by any colour;
                        // the guarantee there is "the best there is".
                        let ceiling = contrast((255, 255, 255), (r, g, b))
                            .max(contrast((0, 0, 0), (r, g, b)));
                        // At 256 colours a hue is kept down to AA (see
                        // `legible_index`), so that is the floor held there.
                        let floor = match colors {
                            Colors::Ansi256 => floor(role).min(AA),
                            _ => floor(role),
                        };
                        let need = floor.min(ceiling - 0.01);
                        if ratio < need {
                            worst.push(format!(
                                "{role:?} on #{r:02x}{g:02x}{b:02x}: {ratio:.2} < {need:.2}"
                            ));
                        }
                    }
                }
            }
        }
        assert!(worst.is_empty(), "unreadable:\n{}", worst.join("\n"));
    }

    /// Every step of the heat ramp is visibly more than the step below it, on
    /// a dark ground and on a light one.
    ///
    /// This is what a heat map claims, and it is not the claim the text roles
    /// make: the ramp's bottom step has to be *nearly* the surface, so holding
    /// it to a reading floor would flatten the ramp into six shades of the same
    /// loud colour. The classic front end fixed the six colours outright
    /// (`[231, 217, 210, 174, 131, 88]`, white → deep red), which climbs on a
    /// light terminal and falls off a dark one.
    #[test]
    fn a_heat_ramp_climbs_on_any_ground() {
        for bg in [(0, 0, 0), (255, 255, 255), (40, 42, 54), (250, 250, 245)] {
            let caps = caps_on(bg);
            let steps: Vec<f32> = (0..HEAT)
                .map(|n| {
                    let c = seen(Role::Heat(n), caps).expect("a heat step resolves");
                    contrast(c, bg)
                })
                .collect();
            for (n, pair) in steps.windows(2).enumerate() {
                assert!(
                    (pair[1] - pair[0]).abs() > 0.02,
                    "step {} and {} are the same shade on {bg:?}: {steps:?}",
                    n,
                    n + 1
                );
            }
            // And it climbs the same way all the way up — a ramp that turned
            // round in the middle would read as two ramps.
            let up = steps[1] > steps[0];
            assert!(
                steps.windows(2).all(|pair| (pair[1] > pair[0]) == up),
                "the ramp changes direction on {bg:?}: {steps:?}"
            );
        }
    }

    #[test]
    fn a_panel_reads_against_the_panel_not_the_screen_behind_it() {
        // The bug this replaces: `PanelFg` was black and `PanelBg` was a fixed
        // charcoal, so a light terminal got black text on near-black.
        for bg in [
            (0, 0, 0),
            (255, 255, 255),
            (0x1c, 0x1c, 0x1c),
            (0xfd, 0xf6, 0xe3),
        ] {
            let caps = caps_on(bg);
            let panel = seen(Role::PanelBg, caps).unwrap();
            let pointed = seen(Role::PanelSelBg, caps).unwrap();
            let ink = seen(Role::PanelFg, caps).unwrap();
            assert!(
                contrast(ink, panel) >= 4.5,
                "panel {ink:?} on {panel:?} over {bg:?} is {:.2}",
                contrast(ink, panel)
            );
            assert!(
                contrast(ink, pointed) >= 4.5,
                "the row being pointed at {ink:?} on {pointed:?} over {bg:?} is {:.2}",
                contrast(ink, pointed)
            );
            assert_ne!(panel, bg, "a raised panel has to be visible as one");
            assert_ne!(
                pointed, panel,
                "the pointed-at row has to be a step off the panel it is on"
            );
            assert!(
                contrast(pointed, bg) > contrast(panel, bg),
                "and the step has to be *away* from the ground: {pointed:?} over {bg:?}"
            );
        }
    }

    #[test]
    fn a_grey_line_on_a_panel_still_shows() {
        // The prompt preview is boxed in `Muted`, which is balanced against the
        // screen and not the panel, so it loses some contrast there. 3:1 is what
        // `floor` asks of a line.
        for colors in [Colors::Ansi16, Colors::Ansi256, Colors::True] {
            for bg in [
                (0, 0, 0),
                (0x1e, 0x1e, 0x1e),
                (255, 255, 255),
                (0xfd, 0xf6, 0xe3),
            ] {
                let caps = Caps {
                    colors,
                    ..caps_on(bg)
                };
                let line = seen(Role::Muted, caps).unwrap();
                let panel = seen(Role::PanelBg, caps).unwrap();
                let ratio = contrast(line, panel);
                println!("{colors:?} {bg:?} {line:?} on {panel:?} {ratio:.2}");
                assert!(ratio >= 3.0, "{colors:?} over {bg:?} is {ratio:.2}");
            }
        }
    }

    #[test]
    fn a_raised_panel_is_visible_without_truecolor_too() {
        // The Windows case, and every other terminal that will not report
        // itself: nothing measured and no truecolor, so `exact` has only the
        // index table to answer from. It searched the first sixteen and stopped
        // — and the panel it computed for a black ground, `#1f1f1f`, twelve
        // percent of the way to white, is nearest to slot 0, which *is* the
        // ground. The raised surface and the pointed-at row both sank into the
        // screen behind them, on the terminals least able to report it back.
        for theme in [Theme::Dark, Theme::Light] {
            let caps = Caps {
                palette: Palette::assumed(theme),
                colors: Colors::Ansi256,
                ..Caps::default()
            };
            let bg = caps.palette.background();
            let panel = seen(Role::PanelBg, caps).unwrap();
            let pointed = seen(Role::PanelSelBg, caps).unwrap();
            assert_ne!(panel, bg, "the panel is the ground it sits on ({theme:?})");
            assert_ne!(
                pointed, panel,
                "the pointed-at row is its panel ({theme:?})"
            );
            assert!(
                contrast(pointed, bg) > contrast(panel, bg),
                "the step has to be *away* from the ground: {panel:?} / {pointed:?} over {bg:?}"
            );
        }
    }

    #[test]
    fn a_pictures_own_index_survives_where_the_cube_exists_and_is_resolved_where_it_does_not() {
        // The mascot's orange, index 202, as tuix bakes it. On a terminal with the
        // cube the picture's index is passed through, so the bytes match tuix
        // exactly; on a narrower one it is resolved, because `38;5;202` to a
        // sixteen-colour terminal is a colour nobody chose.
        let cube = Caps {
            colors: Colors::Ansi256,
            ..Caps::default()
        };
        assert_eq!(indexed_colour(202, cube), Color::Ansi(202));
        assert_eq!(indexed_colour(166, cube), Color::Ansi(166));
        assert_eq!(indexed_colour(232, cube), Color::Ansi(232));

        let sixteen = Caps {
            colors: Colors::Ansi16,
            ..Caps::default()
        };
        match indexed_colour(202, sixteen) {
            Color::Ansi(n) => assert!(n <= 15, "slot {n} is not one of the sixteen"),
            other => panic!("expected a real slot, got {other:?}"),
        }

        // Truecolour keeps the index too: `Ansi` is a sequence every truecolour
        // terminal still understands, and it is what the art asked for.
        let true_ = Caps {
            colors: Colors::True,
            ..Caps::default()
        };
        assert_eq!(indexed_colour(202, true_), Color::Ansi(202));
    }

    #[test]
    fn a_sixteen_colour_terminal_is_not_sent_to_the_cube() {
        // The boundary of the fix above, and the reason `exact` takes a
        // `Colors` rather than a `bool`: the cube and the ramp are the one part
        // of the index table every 256-colour terminal draws the same, and a
        // terminal that has only sixteen of them does not draw them *at all* —
        // it maps the index back into its own sixteen, so a computed surface
        // would land on whatever approximation the terminal chose rather than
        // on the step we asked for. Sixteen colours therefore keep the flat
        // panel: no colour is better than a colour we cannot predict.
        let caps = Caps {
            palette: Palette::assumed(Theme::Dark),
            colors: Colors::Ansi16,
            ..Caps::default()
        };
        for role in [Role::PanelBg, Role::PanelSelBg] {
            let Some(Color::Ansi(n)) = resolve(role, caps) else {
                panic!("{role:?} did not resolve to an index");
            };
            assert!(
                n < 16,
                "{role:?} reached for index {n} on a 16-colour terminal"
            );
        }
    }

    #[test]
    fn the_users_own_scheme_is_preferred_over_a_colour_of_ours() {
        // Synthesis is the fallback, not the default: when the scheme's slot
        // measurably reads, an ordinary terminal lands on one of its own named
        // slots, so the UI sits inside the scheme the person chose.
        //
        // `Muted` is deliberately absent from this list — see the tests below.
        // So is `Error`: xterm's assumed red reads 5.25:1 on black, which
        // cannot clear the 7.0 a meaning-carrying colour now owes, and an
        // *assumed* slot is not a scheme the person chose anyway — overriding
        // it is what
        // `a_scheme_whose_slots_do_not_read_is_overridden_rather_than_obeyed`
        // already prescribes; the raised floor merely moved to where that
        // override starts to bite.
        for bg in [(0, 0, 0), (255, 255, 255)] {
            let caps = caps_on(bg);
            for role in [Role::Accent, Role::Border] {
                assert!(
                    matches!(resolve(role, caps), Some(Color::Ansi(_))),
                    "{role:?} on {bg:?} reached for a colour of its own"
                );
            }
        }
    }

    #[test]
    fn a_stock_dark_profile_carries_meaning_at_the_new_floors() {
        // The report this raise answers: nothing measured, xterm's own numbers
        // — a terminal nobody customised. Every meaning-carrying role must
        // land at its floor against black, not at the 4.5 that measured as
        // passing and still read as washed out.
        let caps = caps_on((0, 0, 0));
        for role in ROLES {
            if matches!(
                role,
                Role::Secondary | Role::ToolName | Role::PanelBg | Role::PanelSelBg
            ) {
                continue; // no ink of their own, or not a contrast question
            }
            let Some(c) = seen(role, caps) else { continue };
            let against = match role {
                // Panel ink reads against the panel, as on any ground.
                Role::PanelFg => seen(Role::PanelBg, caps).unwrap(),
                _ => (0, 0, 0),
            };
            let ratio = contrast(c, against);
            let need = floor(role);
            assert!(
                ratio >= need,
                "{role:?} on black is only {ratio:.2}:1 (floor {need:.1})"
            );
        }
    }

    /// `Caps` as Warp hands them over — the terminal that produced the bug
    /// report. It answers what its background is and nothing about its sixteen
    /// slots, so `--probe-terminal` printed `slots answered: 0/16` and
    /// `Muted ... slot 8 #7f7f7f contrast 4.68`. That colour was xterm's, not
    /// Warp's: the arithmetic was right about a colour nobody was rendering,
    /// and the status line arrived dimmer than the number said.
    fn as_warp_reports_itself() -> Caps {
        Caps {
            palette: Palette::assumed(Theme::Dark)
                .with_background((0x12, 0x12, 0x12))
                .with_foreground((0xe5, 0xe5, 0xe5)),
            colors: Colors::True,
            ..Caps::default()
        }
    }

    #[test]
    fn metadata_is_made_from_the_two_ends_the_terminal_did_answer_for() {
        let caps = as_warp_reports_itself();
        let bg = (0x12, 0x12, 0x12);
        let ink = (0xe5, 0xe5, 0xe5);
        let muted = seen(Role::Muted, caps).unwrap();
        let ratio = contrast(muted, bg);
        assert!(ratio >= 4.5, "metadata at {ratio:.2}:1 is the bug report");
        assert!(
            ratio >= 5.0,
            "at {ratio:.2}:1 it clears the floor and still reads as washed out"
        );
        assert!(
            ratio < contrast(ink, bg),
            "and it is quieter than the prose it annotates ({muted:?} vs {ink:?})"
        );
    }

    #[test]
    fn metadata_still_reads_when_only_the_background_was_answered() {
        // OSC 10 is not implemented everywhere. The *direction* is still a
        // measurement, so metadata must not fall back to an assumed slot 8 —
        // the whole failure being repaired.
        let caps = Caps {
            palette: Palette::assumed(Theme::Dark).with_background((0x12, 0x12, 0x12)),
            colors: Colors::True,
            ..Caps::default()
        };
        assert!(!matches!(resolve(Role::Muted, caps), Some(Color::Ansi(8))));
        let ratio = contrast(seen(Role::Muted, caps).unwrap(), (0x12, 0x12, 0x12));
        assert!(ratio >= 4.5, "only {ratio:.2}:1");
        // …and on paper, the other direction.
        let light = Caps {
            palette: Palette::assumed(Theme::Dark).with_background((0xff, 0xff, 0xff)),
            colors: Colors::True,
            ..Caps::default()
        };
        let ratio = contrast(seen(Role::Muted, light).unwrap(), (0xff, 0xff, 0xff));
        assert!(ratio >= 4.5, "only {ratio:.2}:1 on paper");
    }

    /// Faint with nothing measured — Windows, or a terminal that answers no
    /// colour query — on an indexed terminal: it recedes from the body text on
    /// a dark screen and still clears its floor on a light one. The fallback
    /// that took slot 7 did neither.
    #[test]
    fn faint_recedes_and_reads_when_nothing_was_measured() {
        for (theme, colors) in [
            (Theme::Dark, Colors::Ansi16),
            (Theme::Dark, Colors::Ansi256),
            (Theme::Light, Colors::Ansi16),
            (Theme::Light, Colors::Ansi256),
        ] {
            let caps = Caps {
                palette: Palette::assumed(theme),
                colors,
                ..Caps::default()
            };
            let bg = caps.palette.background();
            let faint = seen(Role::Faint, caps).expect("an ink");
            let body = match theme {
                Theme::Dark => XTERM[7],
                Theme::Light => XTERM[0],
            };
            let ratio = contrast(faint, bg);
            assert!(
                ratio >= floor(Role::Faint),
                "{theme:?}/{colors:?}: {faint:?} at {ratio:.2}:1 under the floor"
            );
            assert!(
                ratio < contrast(body, bg),
                "{theme:?}/{colors:?}: {faint:?} at {ratio:.2}:1 is as loud as the text"
            );
        }
    }

    /// Catppuccin Mocha as Ghostty (and cmux, which reads Ghostty's config)
    /// reports it — the palette from the report, 2026-09-30. Slot 8 misses the
    /// floor, and the quietest slot that reads (slot 7, #a6adc8) is barely
    /// quieter than the prose; metadata has to recede visibly instead.
    #[test]
    fn muted_recedes_on_catppuccin_mocha() {
        let bg = (0x1e, 0x1e, 0x2e);
        let fg = (0xcd, 0xd6, 0xf4);
        let mut p = Palette::assumed(Theme::Dark)
            .with_background(bg)
            .with_foreground(fg);
        for (n, rgb) in [
            (0u8, (0x45, 0x47, 0x5a)),
            (7, (0xa6, 0xad, 0xc8)),
            (8, (0x58, 0x5b, 0x70)),
            (15, (0xba, 0xc2, 0xde)),
        ] {
            p = p.with_slot(n, rgb);
        }
        let caps = Caps {
            palette: p,
            colors: Colors::True,
            ..Caps::default()
        };
        let muted = seen(Role::Muted, caps).unwrap();
        let ratio = contrast(muted, bg);
        assert!(ratio >= 4.5, "still readable: {ratio:.2}:1");
        assert!(
            ratio <= contrast(fg, bg) * 0.6,
            "{muted:?} at {ratio:.2}:1 does not recede from the prose at {:.2}:1",
            contrast(fg, bg)
        );
    }

    #[test]
    fn a_scheme_that_says_what_its_dim_colour_is_gets_to_use_it() {
        // The other half: when the terminal does answer for the slot and it
        // measurably reads, the person's own dim colour wins over our
        // arithmetic — the same rule as every other role.
        let p = Palette::assumed(Theme::Dark)
            .with_background((0x12, 0x12, 0x12))
            .with_slot(8, (0x9a, 0x9a, 0x9a));
        let caps = Caps {
            palette: p,
            colors: Colors::True,
            ..Caps::default()
        };
        assert_eq!(resolve(Role::Muted, caps), Some(Color::Ansi(8)));
    }

    #[test]
    fn the_quietest_slot_that_reads_wins_on_either_ground() {
        // "Quietest" cannot be a fixed order of slot numbers: slot 8 is the dim
        // one on black and one of the loud ones on white. Reading the candidate
        // list in order would put black — the loudest ink there is — on a white
        // terminal as "muted", which is the shape of the bug this module is a
        // reaction to.
        for bg in [(0, 0, 0), (255, 255, 255)] {
            let mut p = Palette::assumed(Theme::Dark).with_background(bg);
            // Both answered, and only one of them reads on each ground.
            for (n, rgb) in [(8u8, (0x8a, 0x8a, 0x8a)), (7, (0xe5, 0xe5, 0xe5))] {
                p = p.with_slot(n, rgb);
            }
            let caps = Caps {
                palette: p,
                colors: Colors::True,
                ..Caps::default()
            };
            let muted = seen(Role::Muted, caps).unwrap();
            let ratio = contrast(muted, bg);
            let loudest = contrast((255, 255, 255), bg).max(contrast((0, 0, 0), bg));
            assert!(ratio >= 4.5, "{muted:?} on {bg:?} is only {ratio:.2}:1");
            assert!(
                ratio < loudest,
                "{muted:?} on {bg:?} is {ratio:.2}:1 — as loud as plain text"
            );
        }
    }

    #[test]
    fn a_scheme_whose_slots_do_not_read_is_overridden_rather_than_obeyed() {
        // The case a table of slot numbers cannot see: a legitimate low-contrast
        // scheme. Every candidate for `Accent` is near the background, so no
        // slot qualifies and the colour has to be made.
        let flat = (0x30, 0x30, 0x30);
        let mut p = Palette::assumed(Theme::Dark).with_background(flat);
        for n in candidates(Role::Accent) {
            p = p.with_slot(*n, (0x36, 0x38, 0x3a));
        }
        let caps = Caps {
            palette: p,
            colors: Colors::True,
            ..Caps::default()
        };
        let c = seen(Role::Accent, caps).unwrap();
        assert!(
            contrast(c, flat) >= 4.5,
            "{c:?} on {flat:?} is {:.2}",
            contrast(c, flat)
        );
    }

    #[test]
    fn a_greyscale_scheme_does_not_collapse_every_role_into_one_grey() {
        // The degenerate input: a scheme where the slot for each role is the
        // same near-grey. Synthesising from it would make an error and a
        // heading the same colour, which is legible and useless.
        let bg = (0x30, 0x30, 0x30);
        let mut p = Palette::assumed(Theme::Dark).with_background(bg);
        for n in 0..16u8 {
            p = p.with_slot(n, (0x36, 0x38, 0x3a));
        }
        let caps = Caps {
            palette: p,
            colors: Colors::True,
            ..Caps::default()
        };
        let hues: Vec<Rgb> = [Role::Accent, Role::Warning, Role::Error, Role::Success]
            .iter()
            .map(|&r| seen(r, caps).unwrap())
            .collect();
        for (i, a) in hues.iter().enumerate() {
            assert!(contrast(*a, bg) >= 4.5, "{a:?} is unreadable");
            for b in &hues[i + 1..] {
                assert_ne!(a, b, "two roles came out the same colour: {hues:?}");
            }
        }
    }

    #[test]
    fn body_text_keeps_the_terminals_own_foreground() {
        // Deliberate: prose that insists on a colour clashes with half the
        // colour schemes in the world, and the terminal's own foreground is
        // legible by construction.
        for bg in [(0, 0, 0), (255, 255, 255)] {
            assert_eq!(resolve(Role::Secondary, caps_on(bg)), None);
            assert_eq!(resolve(Role::ToolName, caps_on(bg)), None);
        }
        assert_eq!(
            fg(Role::Secondary),
            Style::new().fg(Color::Role(Role::Secondary))
        );
    }

    #[test]
    fn a_role_is_carried_not_resolved_by_whoever_asked_for_it() {
        // The structural half of the fix. A module that could resolve could
        // resolve against the wrong palette — which is exactly what happened
        // when `content.rs` was handed a `Theme` and hard-coded `Dark`.
        assert_eq!(fg(Role::Accent).fg, Some(Color::Role(Role::Accent)));
        assert_eq!(bg(Role::PanelBg).bg, Some(Color::Role(Role::PanelBg)));
    }

    #[test]
    fn without_truecolor_the_least_bad_slot_wins_not_the_most_preferred() {
        // A 16-colour terminal has nothing to synthesise with, so the ordering
        // has to change rather than the answer being wrong.
        let caps = Caps {
            palette: Palette::assumed(Theme::Light),
            colors: Colors::Ansi16,
            ..Caps::default()
        };
        match resolve(Role::Warning, caps) {
            // Not 11 (bright yellow), which is invisible on white.
            Some(Color::Ansi(n)) => assert_eq!(n, 3, "picked slot {n}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_background_decides_the_direction_and_nothing_else_does() {
        assert_eq!(Palette::assumed(Theme::Dark).theme(), Theme::Dark);
        assert_eq!(Palette::assumed(Theme::Light).theme(), Theme::Light);
        // Solarized, both ways round — the pair a luminance threshold has to
        // separate, and the pair a naive average gets wrong.
        let p = |rgb| Palette::assumed(Theme::Dark).with_background(rgb).theme();
        assert_eq!(p((0x00, 0x2b, 0x36)), Theme::Dark);
        assert_eq!(p((0xfd, 0xf6, 0xe3)), Theme::Light);
        assert_eq!(p((0x1c, 0x1c, 0x1c)), Theme::Dark);
    }

    #[test]
    fn contrast_is_the_wcag_ratio_and_not_something_that_looks_like_it() {
        // An independent oracle: the two ends of the scale are defined values.
        assert!((contrast((0, 0, 0), (255, 255, 255)) - 21.0).abs() < 0.01);
        assert!((contrast((0, 0, 0), (0, 0, 0)) - 1.0).abs() < 0.001);
        assert!(contrast((255, 255, 255), (255, 255, 255)) - 1.0 < 0.001);
    }
}
