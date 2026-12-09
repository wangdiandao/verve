//! Smooth rolling-digit throughput display with tabular glyph widths, directional
//! vertical transitions, smooth width and unit cross-glides, and `0fps` idle hygiene.

use std::sync::{Arc, LazyLock};
use std::time::Instant;

use gpui::{
    App, Bounds, ContentMask, ElementId, Font, FontFeatures, Hsla, InteractiveElement, IntoElement,
    ParentElement, Pixels, RenderOnce, Role, ShapedLine, SharedString, StatefulInteractiveElement,
    Styled, TextAlign, TextRun, Window, canvas, div, point, px, size,
};
#[cfg(any(test, feature = "test-support"))]
use gpui_base::TestSupportExt as _;
use gpui_base::motion::Easing;
use gpui_material::foundation::{color, current_material_theme, font_for_style};
use gpui_material::theme::{ColorRole, LayoutPolicy, TypeRole, TypographyEmphasis};

use crate::format::format_throughput_bps;

/// Duration (seconds) of a single digit's vertical glide within the same unit.
const SLOT_DURATION_SECS: f32 = 0.38;
/// Duration (seconds) of a cohesive value + unit cross-roll across unit boundaries.
const UNIT_CHANGE_DURATION_SECS: f32 = 0.40;
/// Right-to-left stagger step (seconds) between simultaneously changing digit slots.
const STAGGER_STEP_SECS: f32 = 0.018;
/// Maximum stagger steps applied so multi-digit transitions stay crisp well inside 1 Hz ticks.
const MAX_STAGGER_STEPS: usize = 3;
/// Vertical travel distance as a fraction of the glyph font size.
const VALUE_TRAVEL_EM: f32 = 0.52;
const UNIT_TRAVEL_EM: f32 = 0.58;
/// Tiny horizontal clip padding (px) so glyph side-bearings never clip at the edge of the mask.
const CLIP_HORIZONTAL_PAD_PX: f32 = 4.0;

static DIGIT_STRS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];

static TABULAR_FEATURES: LazyLock<FontFeatures> =
    LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_owned(), 1)])));

thread_local! {
    static ROLL_EASING: Easing =
        Easing::cubic_bezier(0.2, 0.0, 0.0, 1.0).unwrap_or(Easing::EaseOut);
}

/// Evaluates the smooth non-overshooting Material deceleration curve for `t` in `[0.0, 1.0]`.
#[inline]
fn ease_roll(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    ROLL_EASING.with(|easing| easing.sample(t))
}

/// Smooth opacity curve for an outgoing glyph: clears cleanly before the midpoint to avoid
/// muddy double-vision while preserving a soft exit trail.
#[inline]
fn outgoing_alpha(progress: f32) -> f32 {
    let raw = (1.0 - progress.clamp(0.0, 1.0) * 1.45).clamp(0.0, 1.0);
    raw.powf(1.2)
}

/// Smooth opacity curve for an incoming glyph: emerges right as the outgoing glyph clears out.
#[inline]
fn incoming_alpha(progress: f32) -> f32 {
    let raw = ((progress.clamp(0.0, 1.0) - 0.12) / 0.88).clamp(0.0, 1.0);
    raw.powf(0.85)
}

/// Semantic place-value key for aligning characters in a formatted numeric value (`"32"`, `"12.4"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum TokenKey {
    /// Integer digit indexed from the ones place (`0` = ones, `1` = tens, `2` = hundreds, ...).
    Int(usize),
    /// Decimal separator `'.'`.
    Dot,
    /// Fractional digit indexed to the right of `'.'` (`0` = tenths, `1` = hundredths, ...).
    Frac(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NumericToken {
    key: TokenKey,
    ch: char,
}

fn tokenize_numeric(value: &str) -> Vec<NumericToken> {
    let (int_part, frac_part) = match value.split_once('.') {
        Some((int_s, frac_s)) => (int_s, Some(frac_s)),
        None => (value, None),
    };
    let int_chars: Vec<char> = int_part.chars().collect();
    let int_len = int_chars.len();
    let mut tokens = Vec::with_capacity(value.len());
    for (idx, ch) in int_chars.into_iter().enumerate() {
        tokens.push(NumericToken {
            key: TokenKey::Int(int_len - 1 - idx),
            ch,
        });
    }
    if let Some(frac_s) = frac_part {
        tokens.push(NumericToken {
            key: TokenKey::Dot,
            ch: '.',
        });
        for (idx, ch) in frac_s.chars().enumerate() {
            tokens.push(NumericToken {
                key: TokenKey::Frac(idx),
                ch,
            });
        }
    }
    tokens
}

fn split_throughput(bps: u64) -> (String, String) {
    let formatted = format_throughput_bps(bps);
    match formatted.split_once(' ') {
        Some((value, unit)) => (value.to_owned(), unit.to_owned()),
        None => (formatted, String::new()),
    }
}

#[inline]
fn token_advance(ch: char, digit_width: f32, dot_width: f32) -> f32 {
    if ch == '.' { dot_width } else { digit_width }
}

fn measure_tokens_width(tokens: &[NumericToken], digit_width: f32, dot_width: f32) -> f32 {
    tokens
        .iter()
        .map(|tok| token_advance(tok.ch, digit_width, dot_width))
        .sum()
}

fn token_x_positions(tokens: &[NumericToken], digit_width: f32, dot_width: f32) -> Vec<f32> {
    let mut xs = Vec::with_capacity(tokens.len());
    let mut cursor = 0.0_f32;
    for tok in tokens {
        xs.push(cursor);
        cursor += token_advance(tok.ch, digit_width, dot_width);
    }
    xs
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct DigitSlot {
    from_ch: Option<char>,
    to_ch: Option<char>,
    /// Index in `from_tokens` (used to resolve live `from_x` from current font metrics).
    from_idx: Option<usize>,
    /// Index in `to_tokens` (used to resolve live `to_x` from current font metrics).
    to_idx: Option<usize>,
    /// Delay (seconds) before this slot starts moving.
    stagger_secs: f32,
}

impl DigitSlot {
    const fn is_changing(&self) -> bool {
        match (self.from_ch, self.to_ch) {
            (Some(a), Some(b)) => a != b,
            _ => true,
        }
    }
}

#[derive(Clone, Debug)]
enum RollMode {
    /// Same unit: unchanged digits remain crisp and still while changed/added/removed digits
    /// glide smoothly in place-value order with subtle right-to-left stagger.
    PerDigit {
        from_tokens: Vec<NumericToken>,
        to_tokens: Vec<NumericToken>,
        slots: Vec<DigitSlot>,
        total_duration_secs: f32,
    },
    /// Unit boundary crossed (`B/s <-> KB/s <-> MB/s`): old value & unit glide out together
    /// while new value & unit glide in cohesively in the same direction.
    WholeCrossRoll {
        from_tokens: Vec<NumericToken>,
        to_tokens: Vec<NumericToken>,
        total_duration_secs: f32,
    },
}

impl RollMode {
    const fn total_duration_secs(&self) -> f32 {
        match self {
            Self::PerDigit {
                total_duration_secs,
                ..
            }
            | Self::WholeCrossRoll {
                total_duration_secs,
                ..
            } => *total_duration_secs,
        }
    }
}

fn build_per_digit_slots(
    from_tokens: &[NumericToken],
    to_tokens: &[NumericToken],
) -> (Vec<DigitSlot>, f32) {
    let from_max_int = from_tokens
        .iter()
        .filter_map(|t| match t.key {
            TokenKey::Int(p) => Some(p),
            _ => None,
        })
        .max();
    let to_max_int = to_tokens
        .iter()
        .filter_map(|t| match t.key {
            TokenKey::Int(p) => Some(p),
            _ => None,
        })
        .max();
    let max_int = match (from_max_int, to_max_int) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    let has_dot = from_tokens.iter().any(|t| t.key == TokenKey::Dot)
        || to_tokens.iter().any(|t| t.key == TokenKey::Dot);

    let from_max_frac = from_tokens
        .iter()
        .filter_map(|t| match t.key {
            TokenKey::Frac(p) => Some(p),
            _ => None,
        })
        .max();
    let to_max_frac = to_tokens
        .iter()
        .filter_map(|t| match t.key {
            TokenKey::Frac(p) => Some(p),
            _ => None,
        })
        .max();
    let max_frac = match (from_max_frac, to_max_frac) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };

    let mut ordered_keys = Vec::with_capacity(from_tokens.len().max(to_tokens.len()) + 1);
    if let Some(top) = max_int {
        for place in (0..=top).rev() {
            ordered_keys.push(TokenKey::Int(place));
        }
    }
    if has_dot {
        ordered_keys.push(TokenKey::Dot);
    }
    if let Some(top_frac) = max_frac {
        for place in 0..=top_frac {
            ordered_keys.push(TokenKey::Frac(place));
        }
    }

    let mut slots = Vec::with_capacity(ordered_keys.len());
    for key in ordered_keys {
        let from_match = from_tokens.iter().enumerate().find(|(_, t)| t.key == key);
        let to_match = to_tokens.iter().enumerate().find(|(_, t)| t.key == key);
        slots.push(DigitSlot {
            from_ch: from_match.map(|(_, t)| t.ch),
            to_ch: to_match.map(|(_, t)| t.ch),
            from_idx: from_match.map(|(i, _)| i),
            to_idx: to_match.map(|(i, _)| i),
            stagger_secs: 0.0,
        });
    }

    // Assign subtle right-to-left stagger only across slots whose character actually changes.
    let mut changing_rank = 0usize;
    let mut max_stagger = 0.0_f32;
    for slot in slots.iter_mut().rev() {
        if slot.is_changing() {
            let delay = (changing_rank.min(MAX_STAGGER_STEPS) as f32) * STAGGER_STEP_SECS;
            slot.stagger_secs = delay;
            max_stagger = max_stagger.max(delay);
            changing_rank += 1;
        }
    }

    (slots, SLOT_DURATION_SECS + max_stagger)
}

#[derive(Clone, Debug)]
struct ActiveRoll {
    started_at: Instant,
    /// `+1` when throughput increased (rolls upward), `-1` when throughput decreased (rolls downward).
    direction: i8,
    from_unit: String,
    to_unit: String,
    /// Optional width overrides captured on mid-flight retarget so container widths never jump.
    from_value_w_override: Option<f32>,
    from_unit_w_override: Option<f32>,
    mode: RollMode,
}

/// Snapshot of a single frame evaluated from [`RollingThroughputState`].
#[derive(Clone, Debug)]
enum PaintFrame {
    Settled {
        tokens: Vec<NumericToken>,
        unit: SharedString,
        value_width: f32,
        unit_width: f32,
    },
    Rolling {
        elapsed_secs: f32,
        direction: i8,
        from_unit: SharedString,
        to_unit: SharedString,
        value_width: f32,
        unit_width: f32,
        width_eased: f32,
        mode: RollMode,
    },
}

/// Keyed animation state for one [`RollingThroughput`] readout.
#[derive(Default)]
struct RollingThroughputState {
    initialized: bool,
    last_bps: u64,
    current_value: String,
    current_unit: String,
    current_tokens: Vec<NumericToken>,
    active: Option<ActiveRoll>,
}

impl RollingThroughputState {
    /// Returns `true` when already settled on the exact formatted `(value, unit)`, allowing
    /// the render path to skip mutable state updates and request zero animation frames.
    fn is_settled_for(&self, value: &str, unit: &str) -> bool {
        self.initialized
            && self.active.is_none()
            && self.current_value == value
            && self.current_unit == unit
    }

    fn snap_to(&mut self, bps: u64, value: String, unit: String) {
        self.initialized = true;
        self.last_bps = bps;
        self.current_tokens = tokenize_numeric(&value);
        self.current_value = value;
        self.current_unit = unit;
        self.active = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_and_sample(
        &mut self,
        target_bps: u64,
        target_value: String,
        target_unit: String,
        digit_width: f32,
        dot_width: f32,
        measure_unit: impl Fn(&str) -> f32,
        now: Instant,
        snap: bool,
    ) -> (PaintFrame, bool) {
        if !self.initialized || snap {
            self.snap_to(target_bps, target_value, target_unit);
            return (
                self.build_settled_frame(digit_width, dot_width, &measure_unit),
                false,
            );
        }

        let formatted_changed =
            self.current_value != target_value || self.current_unit != target_unit;

        if formatted_changed {
            let direction = if target_bps > self.last_bps {
                1
            } else if target_bps < self.last_bps {
                -1
            } else {
                1
            };

            // If interrupting an in-flight transition, preserve the live interpolated widths so
            // the unit and neighboring metrics glide continuously with zero horizontal snap.
            let (from_value_w_override, from_unit_w_override) = if let Some(prev) = &self.active {
                let prev_total = prev.mode.total_duration_secs().max(0.001);
                let prev_elapsed = now.saturating_duration_since(prev.started_at).as_secs_f32();
                let prev_eased = ease_roll(prev_elapsed / prev_total);
                let (prev_from_vw, prev_to_vw) = match &prev.mode {
                    RollMode::PerDigit {
                        from_tokens,
                        to_tokens,
                        ..
                    }
                    | RollMode::WholeCrossRoll {
                        from_tokens,
                        to_tokens,
                        ..
                    } => (
                        prev.from_value_w_override.unwrap_or_else(|| {
                            measure_tokens_width(from_tokens, digit_width, dot_width)
                        }),
                        measure_tokens_width(to_tokens, digit_width, dot_width),
                    ),
                };
                let prev_from_uw = prev
                    .from_unit_w_override
                    .unwrap_or_else(|| measure_unit(&prev.from_unit));
                let prev_to_uw = measure_unit(&prev.to_unit);
                (
                    Some(prev_from_vw + (prev_to_vw - prev_from_vw) * prev_eased),
                    Some(prev_from_uw + (prev_to_uw - prev_from_uw) * prev_eased),
                )
            } else {
                (None, None)
            };

            let from_tokens = self.current_tokens.clone();
            let to_tokens = tokenize_numeric(&target_value);
            let same_unit = self.current_unit == target_unit;

            let mode = if same_unit {
                let (slots, total_duration_secs) = build_per_digit_slots(&from_tokens, &to_tokens);
                RollMode::PerDigit {
                    from_tokens,
                    to_tokens: to_tokens.clone(),
                    slots,
                    total_duration_secs,
                }
            } else {
                RollMode::WholeCrossRoll {
                    from_tokens,
                    to_tokens: to_tokens.clone(),
                    total_duration_secs: UNIT_CHANGE_DURATION_SECS,
                }
            };

            self.current_value = target_value;
            let from_unit = std::mem::replace(&mut self.current_unit, target_unit);
            self.current_tokens = to_tokens;
            self.last_bps = target_bps;
            self.active = Some(ActiveRoll {
                started_at: now,
                direction,
                from_unit,
                to_unit: self.current_unit.clone(),
                from_value_w_override,
                from_unit_w_override,
                mode,
            });
        } else {
            self.last_bps = target_bps;
        }

        if let Some(active) = &self.active {
            let elapsed_secs = now
                .saturating_duration_since(active.started_at)
                .as_secs_f32();
            let total_secs = active.mode.total_duration_secs().max(0.001);
            if elapsed_secs >= total_secs {
                self.active = None;
                return (
                    self.build_settled_frame(digit_width, dot_width, &measure_unit),
                    false,
                );
            }

            let width_eased = ease_roll(elapsed_secs / total_secs);
            let (from_vw, to_vw) = match &active.mode {
                RollMode::PerDigit {
                    from_tokens,
                    to_tokens,
                    ..
                }
                | RollMode::WholeCrossRoll {
                    from_tokens,
                    to_tokens,
                    ..
                } => (
                    active.from_value_w_override.unwrap_or_else(|| {
                        measure_tokens_width(from_tokens, digit_width, dot_width)
                    }),
                    measure_tokens_width(to_tokens, digit_width, dot_width),
                ),
            };
            let from_uw = active
                .from_unit_w_override
                .unwrap_or_else(|| measure_unit(&active.from_unit));
            let to_uw = measure_unit(&active.to_unit);

            let frame = PaintFrame::Rolling {
                elapsed_secs,
                direction: active.direction,
                from_unit: SharedString::from(active.from_unit.clone()),
                to_unit: SharedString::from(active.to_unit.clone()),
                value_width: from_vw + (to_vw - from_vw) * width_eased,
                unit_width: from_uw + (to_uw - from_uw) * width_eased,
                width_eased,
                mode: active.mode.clone(),
            };
            return (frame, true);
        }

        (
            self.build_settled_frame(digit_width, dot_width, &measure_unit),
            false,
        )
    }

    fn build_settled_frame(
        &self,
        digit_width: f32,
        dot_width: f32,
        measure_unit: &impl Fn(&str) -> f32,
    ) -> PaintFrame {
        let value_width = measure_tokens_width(&self.current_tokens, digit_width, dot_width);
        let unit_width = measure_unit(&self.current_unit);
        PaintFrame::Settled {
            tokens: self.current_tokens.clone(),
            unit: SharedString::from(self.current_unit.clone()),
            value_width,
            unit_width,
        }
    }
}

#[inline]
fn char_shared_str(ch: char) -> SharedString {
    match ch {
        '0'..='9' => SharedString::new_static(DIGIT_STRS[(ch as u8 - b'0') as usize]),
        '.' => SharedString::new_static("."),
        _ => SharedString::from(ch.to_string()),
    }
}

fn shape_glyph(
    text: SharedString,
    font: &Font,
    font_size: Pixels,
    color: Hsla,
    window: &Window,
) -> ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: font.clone(),
        color,
        ..Default::default()
    };
    window
        .text_system()
        .shape_line(text, font_size, &[run], None)
}

#[inline]
fn baseline_offset_y(line_height: Pixels, ascent: Pixels, descent: Pixels) -> Pixels {
    (line_height - ascent - descent) / 2.0 + ascent
}

/// Live throughput readout with smooth per-digit rolling transitions, tabular glyph widths,
/// cohesive cross-unit glides, and `0fps` idle settling.
#[derive(IntoElement)]
pub struct RollingThroughput {
    id: ElementId,
    bps: u64,
    value_role: TypeRole,
    unit_role: TypeRole,
    emphasized: bool,
    value_color: ColorRole,
    unit_color: ColorRole,
    arrow_suffix: SharedString,
    value_unit_gap: Pixels,
    min_width: Option<Pixels>,
}

impl RollingThroughput {
    /// Creates a rolling throughput readout bound to a stable `id` and current rate `bps`.
    pub fn new(id: impl Into<ElementId>, bps: u64) -> Self {
        Self {
            id: id.into(),
            bps,
            value_role: TypeRole::DisplayLarge,
            unit_role: TypeRole::TitleMedium,
            emphasized: true,
            value_color: ColorRole::OnSurface,
            unit_color: ColorRole::Primary,
            arrow_suffix: SharedString::new_static(""),
            value_unit_gap: px(8.0),
            min_width: None,
        }
    }

    /// Sets the Material typography role for the numeric value (defaults to [`TypeRole::DisplayLarge`]).
    pub fn value_role(mut self, role: TypeRole) -> Self {
        self.value_role = role;
        self
    }

    /// Sets the Material typography role for the unit and arrow suffix (defaults to [`TypeRole::TitleMedium`]).
    pub fn unit_role(mut self, role: TypeRole) -> Self {
        self.unit_role = role;
        self
    }

    /// Toggles Material 3 emphasized font weight (defaults to `true`).
    pub fn emphasized(mut self, emphasized: bool) -> Self {
        self.emphasized = emphasized;
        self
    }

    /// Sets the semantic color role for the numeric value (defaults to [`ColorRole::OnSurface`]).
    pub fn value_color(mut self, role: ColorRole) -> Self {
        self.value_color = role;
        self
    }

    /// Sets the semantic color role for the unit and arrow suffix (defaults to [`ColorRole::Primary`]).
    pub fn unit_color(mut self, role: ColorRole) -> Self {
        self.unit_color = role;
        self
    }

    /// Sets a steady trailing suffix (e.g. `" ↓"` or `" ↑"`) that stays solid across unit rolls.
    pub fn arrow_suffix(mut self, suffix: impl Into<SharedString>) -> Self {
        self.arrow_suffix = suffix.into();
        self
    }

    /// Sets the horizontal gap between the numeric value and unit label (defaults to `8px`).
    pub fn value_unit_gap(mut self, gap: Pixels) -> Self {
        self.value_unit_gap = gap;
        self
    }

    /// Sets an optional minimum width so adjacent sibling metrics remain horizontally anchored.
    pub fn min_width(mut self, width: Pixels) -> Self {
        self.min_width = Some(width);
        self
    }
}

impl RenderOnce for RollingThroughput {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = current_material_theme(window, cx);
        let emphasis = if self.emphasized {
            TypographyEmphasis::Emphasized
        } else {
            TypographyEmphasis::Baseline
        };
        let value_style = LayoutPolicy::scale_text(
            theme
                .typography
                .scale_style(self.value_role.style(emphasis)),
            1.0,
        );
        let unit_style = LayoutPolicy::scale_text(
            theme.typography.scale_style(self.unit_role.style(emphasis)),
            1.0,
        );

        let value_tint = color(theme.colors.color(self.value_color));
        let unit_tint = color(theme.colors.color(self.unit_color));

        let mut value_font = font_for_style(&theme.typography, value_style, cx);
        value_font.features = TABULAR_FEATURES.clone();
        let unit_font = font_for_style(&theme.typography, unit_style, cx);

        let value_font_size = px(value_style.size);
        let value_line_height = px(value_style.line_height);
        let unit_font_size = px(unit_style.size);
        let unit_line_height = px(unit_style.line_height);

        // Measure uniform tabular digit advance (`0..=9`), decimal point, and vertical baselines.
        let mut digit_width = 0.0_f32;
        let mut value_ascent = px(value_style.size * 0.8);
        let mut value_descent = px(value_style.size * 0.2);
        for d in DIGIT_STRS {
            let shaped = shape_glyph(
                SharedString::new_static(d),
                &value_font,
                value_font_size,
                value_tint,
                window,
            );
            digit_width = digit_width.max(f32::from(shaped.width()));
            if d == "0" {
                value_ascent = shaped.ascent;
                value_descent = shaped.descent;
            }
        }
        let digit_width = digit_width.ceil().max(1.0);
        let dot_shaped = shape_glyph(
            SharedString::new_static("."),
            &value_font,
            value_font_size,
            value_tint,
            window,
        );
        let dot_width = f32::from(dot_shaped.width()).max(1.0);

        let (target_value, target_unit) = split_throughput(self.bps);
        let unit_ref_shaped = shape_glyph(
            SharedString::from(if target_unit.is_empty() {
                "B/s".to_owned()
            } else {
                target_unit.clone()
            }),
            &unit_font,
            unit_font_size,
            unit_tint,
            window,
        );
        let unit_ascent = unit_ref_shaped.ascent;
        let unit_descent = unit_ref_shaped.descent;

        let suffix_shaped = (!self.arrow_suffix.is_empty()).then(|| {
            shape_glyph(
                self.arrow_suffix.clone(),
                &unit_font,
                unit_font_size,
                unit_tint,
                window,
            )
        });
        let suffix_width = suffix_shaped
            .as_ref()
            .map_or(0.0, |line| f32::from(line.width()));

        let accessible_label: SharedString =
            format!("{target_value} {target_unit}{}", self.arrow_suffix.as_ref()).into();

        let can_animate = !cx.reduce_motion() && window.is_visible() && window.is_window_active();
        let snap = !can_animate;

        let state_entity =
            window.use_keyed_state((self.id.clone(), "rolling-throughput"), cx, |_, _| {
                RollingThroughputState::default()
            });

        let measure_unit = |unit_str: &str| -> f32 {
            if unit_str.is_empty() {
                return 0.0;
            }
            let shaped = shape_glyph(
                SharedString::from(unit_str.to_owned()),
                &unit_font,
                unit_font_size,
                unit_tint,
                window,
            );
            f32::from(shaped.width()).ceil()
        };

        let fast_hit = {
            let state = state_entity.read(cx);
            state
                .is_settled_for(&target_value, &target_unit)
                .then(|| state.build_settled_frame(digit_width, dot_width, &measure_unit))
        };

        let (frame, running) = if let Some(frame) = fast_hit {
            (frame, false)
        } else {
            let now = cx.background_executor().now();
            state_entity.update(cx, |state, _| {
                state.sync_and_sample(
                    self.bps,
                    target_value,
                    target_unit,
                    digit_width,
                    dot_width,
                    measure_unit,
                    now,
                    snap,
                )
            })
        };

        if running && can_animate {
            window.request_animation_frame();
        }

        let (value_w, unit_w) = match &frame {
            PaintFrame::Settled {
                value_width,
                unit_width,
                ..
            }
            | PaintFrame::Rolling {
                value_width,
                unit_width,
                ..
            } => (*value_width, *unit_width),
        };

        let gap_px = f32::from(self.value_unit_gap);
        let natural_width = (value_w + gap_px + unit_w + suffix_width).ceil();
        let final_width = match self.min_width {
            Some(min_w) => natural_width.max(f32::from(min_w)),
            None => natural_width,
        };

        // Align unit + arrow suffix onto the exact typographic baseline of the Display/Headline value.
        let val_baseline = baseline_offset_y(value_line_height, value_ascent, value_descent);
        let unit_baseline = baseline_offset_y(unit_line_height, unit_ascent, unit_descent);
        let unit_origin_y_offset = val_baseline - unit_baseline;

        let value_travel_px = value_style.size * VALUE_TRAVEL_EM;
        let unit_travel_px = unit_style.size * UNIT_TRAVEL_EM;

        let paint_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| {
                let paint_char = |ch: char,
                                  cell_x: f32,
                                  y_offset: f32,
                                  alpha: f32,
                                  window: &mut Window,
                                  cx: &mut App| {
                    if alpha <= 0.004 {
                        return;
                    }
                    let mut tint = value_tint;
                    tint.a *= alpha;
                    let shaped = shape_glyph(
                        char_shared_str(ch),
                        &value_font,
                        value_font_size,
                        tint,
                        window,
                    );
                    let cell_w = token_advance(ch, digit_width, dot_width);
                    let glyph_x = cell_x + ((cell_w - f32::from(shaped.width())) * 0.5).max(0.0);
                    let origin = point(
                        bounds.origin.x + px(glyph_x),
                        bounds.origin.y + px(y_offset),
                    );
                    let _ =
                        shaped.paint(origin, value_line_height, TextAlign::Left, None, window, cx);
                };

                // Clip numeric digits strictly within the value's vertical line-height bounds.
                let value_mask = ContentMask {
                    bounds: Bounds::new(
                        point(
                            bounds.origin.x - px(CLIP_HORIZONTAL_PAD_PX),
                            bounds.origin.y,
                        ),
                        size(
                            bounds.size.width + px(CLIP_HORIZONTAL_PAD_PX * 2.0),
                            value_line_height,
                        ),
                    ),
                };

                let unit_x = value_w + gap_px;
                let unit_mask = ContentMask {
                    bounds: Bounds::new(
                        point(
                            bounds.origin.x - px(CLIP_HORIZONTAL_PAD_PX),
                            bounds.origin.y + unit_origin_y_offset,
                        ),
                        size(
                            bounds.size.width + px(CLIP_HORIZONTAL_PAD_PX * 2.0),
                            unit_line_height,
                        ),
                    ),
                };

                match &frame {
                    PaintFrame::Settled { tokens, unit, .. } => {
                        let xs = token_x_positions(tokens, digit_width, dot_width);
                        window.with_content_mask(Some(value_mask), |window| {
                            for (tok, x) in tokens.iter().zip(xs.iter()) {
                                paint_char(tok.ch, *x, 0.0, 1.0, window, cx);
                            }
                        });
                        if !unit.is_empty() {
                            let shaped = shape_glyph(
                                unit.clone(),
                                &unit_font,
                                unit_font_size,
                                unit_tint,
                                window,
                            );
                            let origin = point(
                                bounds.origin.x + px(unit_x),
                                bounds.origin.y + unit_origin_y_offset,
                            );
                            let _ = shaped.paint(
                                origin,
                                unit_line_height,
                                TextAlign::Left,
                                None,
                                window,
                                cx,
                            );
                        }
                    }
                    PaintFrame::Rolling {
                        elapsed_secs,
                        direction,
                        from_unit,
                        to_unit,
                        width_eased,
                        mode,
                        ..
                    } => {
                        let dir = f32::from(*direction);
                        window.with_content_mask(Some(value_mask), |window| match mode {
                            RollMode::PerDigit {
                                from_tokens,
                                to_tokens,
                                slots,
                                ..
                            } => {
                                let from_xs =
                                    token_x_positions(from_tokens, digit_width, dot_width);
                                let to_xs = token_x_positions(to_tokens, digit_width, dot_width);
                                for slot in slots {
                                    let slot_t = ((*elapsed_secs - slot.stagger_secs)
                                        / SLOT_DURATION_SECS)
                                        .clamp(0.0, 1.0);
                                    let eased = ease_roll(slot_t);
                                    let x = match (slot.from_idx, slot.to_idx) {
                                        (Some(fi), Some(ti)) => {
                                            let fx = from_xs[fi];
                                            let tx = to_xs[ti];
                                            fx + (tx - fx) * *width_eased
                                        }
                                        (Some(fi), None) => from_xs[fi],
                                        (None, Some(ti)) => to_xs[ti],
                                        (None, None) => 0.0,
                                    };

                                    match (slot.from_ch, slot.to_ch) {
                                        (Some(a), Some(b)) if a == b => {
                                            paint_char(a, x, 0.0, 1.0, window, cx);
                                        }
                                        (Some(a), Some(b)) => {
                                            let out_y = -dir * value_travel_px * eased;
                                            let in_y = dir * value_travel_px * (1.0 - eased);
                                            paint_char(
                                                a,
                                                x,
                                                out_y,
                                                outgoing_alpha(eased),
                                                window,
                                                cx,
                                            );
                                            paint_char(
                                                b,
                                                x,
                                                in_y,
                                                incoming_alpha(eased),
                                                window,
                                                cx,
                                            );
                                        }
                                        (Some(a), None) => {
                                            let out_y = -dir * value_travel_px * eased;
                                            paint_char(
                                                a,
                                                x,
                                                out_y,
                                                outgoing_alpha(eased),
                                                window,
                                                cx,
                                            );
                                        }
                                        (None, Some(b)) => {
                                            let in_y = dir * value_travel_px * (1.0 - eased);
                                            paint_char(
                                                b,
                                                x,
                                                in_y,
                                                incoming_alpha(eased),
                                                window,
                                                cx,
                                            );
                                        }
                                        (None, None) => {}
                                    }
                                }
                            }
                            RollMode::WholeCrossRoll {
                                from_tokens,
                                to_tokens,
                                ..
                            } => {
                                let from_xs =
                                    token_x_positions(from_tokens, digit_width, dot_width);
                                let to_xs = token_x_positions(to_tokens, digit_width, dot_width);
                                let out_y = -dir * value_travel_px * *width_eased;
                                let in_y = dir * value_travel_px * (1.0 - *width_eased);
                                let out_a = outgoing_alpha(*width_eased);
                                let in_a = incoming_alpha(*width_eased);
                                for (tok, x) in from_tokens.iter().zip(from_xs.iter()) {
                                    paint_char(tok.ch, *x, out_y, out_a, window, cx);
                                }
                                for (tok, x) in to_tokens.iter().zip(to_xs.iter()) {
                                    paint_char(tok.ch, *x, in_y, in_a, window, cx);
                                }
                            }
                        });

                        // Paint unit: solid when unchanged, smoothly cross-rolled on unit changes.
                        if from_unit == to_unit {
                            if !to_unit.is_empty() {
                                let shaped = shape_glyph(
                                    to_unit.clone(),
                                    &unit_font,
                                    unit_font_size,
                                    unit_tint,
                                    window,
                                );
                                let origin = point(
                                    bounds.origin.x + px(unit_x),
                                    bounds.origin.y + unit_origin_y_offset,
                                );
                                let _ = shaped.paint(
                                    origin,
                                    unit_line_height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    cx,
                                );
                            }
                        } else {
                            window.with_content_mask(Some(unit_mask), |window| {
                                let out_a = outgoing_alpha(*width_eased);
                                if out_a > 0.004 && !from_unit.is_empty() {
                                    let mut tint = unit_tint;
                                    tint.a *= out_a;
                                    let shaped = shape_glyph(
                                        from_unit.clone(),
                                        &unit_font,
                                        unit_font_size,
                                        tint,
                                        window,
                                    );
                                    let out_y = -dir * unit_travel_px * *width_eased;
                                    let origin = point(
                                        bounds.origin.x + px(unit_x),
                                        bounds.origin.y + unit_origin_y_offset + px(out_y),
                                    );
                                    let _ = shaped.paint(
                                        origin,
                                        unit_line_height,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }

                                let in_a = incoming_alpha(*width_eased);
                                if in_a > 0.004 && !to_unit.is_empty() {
                                    let mut tint = unit_tint;
                                    tint.a *= in_a;
                                    let shaped = shape_glyph(
                                        to_unit.clone(),
                                        &unit_font,
                                        unit_font_size,
                                        tint,
                                        window,
                                    );
                                    let in_y = dir * unit_travel_px * (1.0 - *width_eased);
                                    let origin = point(
                                        bounds.origin.x + px(unit_x),
                                        bounds.origin.y + unit_origin_y_offset + px(in_y),
                                    );
                                    let _ = shaped.paint(
                                        origin,
                                        unit_line_height,
                                        TextAlign::Left,
                                        None,
                                        window,
                                        cx,
                                    );
                                }
                            });
                        }
                    }
                }

                // Paint steady arrow suffix anchored cleanly right after the animated unit width.
                if let Some(suffix) = &suffix_shaped {
                    let origin = point(
                        bounds.origin.x + px(unit_x + unit_w),
                        bounds.origin.y + unit_origin_y_offset,
                    );
                    let _ =
                        suffix.paint(origin, unit_line_height, TextAlign::Left, None, window, cx);
                }
            },
        )
        .size_full();

        let container = div()
            .id(self.id)
            .flex_none()
            .w(px(final_width))
            .h(value_line_height)
            .role(Role::Label)
            .aria_value(accessible_label.clone())
            .aria_label(accessible_label)
            .child(paint_canvas);
        #[cfg(any(test, feature = "test-support"))]
        let container = container.test_support();
        container
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn unit_width_stub(unit: &str) -> f32 {
        (unit.len() as f32) * 10.0
    }

    #[test]
    fn tokenizes_integer_and_decimal_values_by_place_value() {
        assert_eq!(
            tokenize_numeric("32"),
            vec![
                NumericToken {
                    key: TokenKey::Int(1),
                    ch: '3'
                },
                NumericToken {
                    key: TokenKey::Int(0),
                    ch: '2'
                },
            ]
        );
        assert_eq!(
            tokenize_numeric("12.4"),
            vec![
                NumericToken {
                    key: TokenKey::Int(1),
                    ch: '1'
                },
                NumericToken {
                    key: TokenKey::Int(0),
                    ch: '2'
                },
                NumericToken {
                    key: TokenKey::Dot,
                    ch: '.'
                },
                NumericToken {
                    key: TokenKey::Frac(0),
                    ch: '4'
                },
            ]
        );
    }

    #[test]
    fn per_digit_alignment_keeps_unchanged_digits_stationary_and_staggers_right_to_left() {
        let from = tokenize_numeric("12.4");
        let to = tokenize_numeric("18.9");
        let (slots, total_secs) = build_per_digit_slots(&from, &to);
        assert_eq!(slots.len(), 4);
        // '1' and '.' are unchanged (no stagger).
        assert!(!slots[0].is_changing());
        assert_eq!(slots[0].stagger_secs, 0.0);
        assert!(!slots[2].is_changing());
        assert_eq!(slots[2].stagger_secs, 0.0);
        // Rightmost changing digit ('4' -> '9') leads with 0 delay; '2' -> '8' follows.
        assert!(slots[3].is_changing());
        assert_eq!(slots[3].stagger_secs, 0.0);
        assert!(slots[1].is_changing());
        assert!((slots[1].stagger_secs - STAGGER_STEP_SECS).abs() < 1e-6);
        assert!((total_secs - (SLOT_DURATION_SECS + STAGGER_STEP_SECS)).abs() < 1e-6);
    }

    #[test]
    fn same_formatted_value_produces_zero_animation_frames() {
        let mut state = RollingThroughputState::default();
        let t0 = Instant::now();

        let (v0, u0) = split_throughput(1_536); // "1.5 KB/s"
        let (_, running0) =
            state.sync_and_sample(1_536, v0, u0, 32.0, 12.0, unit_width_stub, t0, false);
        assert!(!running0);

        // 1_540 B/s still formats as "1.5 KB/s" — must remain idle at 0fps.
        let (v1, u1) = split_throughput(1_540);
        assert!(state.is_settled_for(&v1, &u1));
        let (_, running1) = state.sync_and_sample(
            1_540,
            v1,
            u1,
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_secs(1),
            false,
        );
        assert!(!running1);
    }

    #[test]
    fn same_unit_and_cross_unit_transitions_animate_and_settle_cleanly() {
        let mut state = RollingThroughputState::default();
        let t0 = Instant::now();

        // Mount at 32 B/s -> settled immediately.
        let (v0, u0) = split_throughput(32);
        let (_, r0) = state.sync_and_sample(32, v0, u0, 32.0, 12.0, unit_width_stub, t0, false);
        assert!(!r0);

        // Increase within B/s: 32 -> 535 -> PerDigit mode, upward direction (+1).
        let (v1, u1) = split_throughput(535);
        let (frame1, r1) = state.sync_and_sample(
            535,
            v1.clone(),
            u1.clone(),
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_secs(1),
            false,
        );
        assert!(r1);
        match frame1 {
            PaintFrame::Rolling {
                direction,
                mode: RollMode::PerDigit { .. },
                ..
            } => assert_eq!(direction, 1),
            other => panic!("expected PerDigit rolling frame, got {other:?}"),
        }

        // Mid-flight at +180ms: width interpolates strictly between 2*32=64 and 3*32=96.
        let (frame_mid, r_mid) = state.sync_and_sample(
            535,
            v1.clone(),
            u1.clone(),
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_millis(1_180),
            false,
        );
        assert!(r_mid);
        if let PaintFrame::Rolling { value_width, .. } = frame_mid {
            assert!(
                value_width > 64.0 && value_width < 96.0,
                "expected smoothly interpolated width in (64, 96), got {value_width}"
            );
        } else {
            panic!("expected rolling frame at mid-flight");
        }

        // Past duration (+600ms): settled cleanly at 0fps.
        let (frame_done, r_done) = state.sync_and_sample(
            535,
            v1,
            u1,
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_millis(1_600),
            false,
        );
        assert!(!r_done);
        assert!(matches!(frame_done, PaintFrame::Settled { .. }));

        // Cross unit boundary: 535 B/s -> 1.4 KB/s (1434 B/s) -> WholeCrossRoll upward (+1), no snap!
        let (v2, u2) = split_throughput(1_434);
        let (frame2, r2) = state.sync_and_sample(
            1_434,
            v2.clone(),
            u2.clone(),
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_secs(2),
            false,
        );
        assert!(r2);
        match frame2 {
            PaintFrame::Rolling {
                direction,
                mode: RollMode::WholeCrossRoll { .. },
                from_unit,
                to_unit,
                ..
            } => {
                assert_eq!(direction, 1);
                assert_eq!(from_unit.as_ref(), "B/s");
                assert_eq!(to_unit.as_ref(), "KB/s");
            }
            other => panic!("expected WholeCrossRoll frame, got {other:?}"),
        }

        // Decrease across unit boundary mid-flight: 1.4 KB/s -> 32 B/s -> downward (-1) with continuous width.
        let (v3, u3) = split_throughput(32);
        let (frame3, r3) = state.sync_and_sample(
            32,
            v3.clone(),
            u3.clone(),
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_millis(2_150),
            false,
        );
        assert!(r3);
        if let PaintFrame::Rolling { direction, .. } = frame3 {
            assert_eq!(direction, -1);
        } else {
            panic!("expected rolling frame on mid-flight retarget");
        }

        // Snap mode (reduced motion / inactive window) settles immediately at 0fps.
        let (frame_snap, r_snap) = state.sync_and_sample(
            32,
            v3,
            u3,
            32.0,
            12.0,
            unit_width_stub,
            t0 + Duration::from_millis(2_200),
            true,
        );
        assert!(!r_snap);
        assert!(matches!(frame_snap, PaintFrame::Settled { .. }));
    }

    #[test]
    fn opacity_curves_stay_bounded_and_clear_overlap() {
        assert_eq!(outgoing_alpha(0.0), 1.0);
        assert_eq!(outgoing_alpha(1.0), 0.0);
        assert_eq!(incoming_alpha(0.0), 0.0);
        assert_eq!(incoming_alpha(1.0), 1.0);
        // At midpoint, outgoing is already faded down while incoming is emerging cleanly.
        assert!(outgoing_alpha(0.5) < 0.3);
        assert!(incoming_alpha(0.5) > 0.35);
    }

    #[gpui::test]
    fn rolling_throughput_renders_across_same_unit_cross_unit_and_reduced_motion(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext as _, Context, Render, px};

        use crate::theme::{AppearanceMode, DEFAULT_SEED_ARGB, build_material_theme, init_ui_kit};

        cx.update(|cx| {
            let dark = build_material_theme(AppearanceMode::Dark, Some(DEFAULT_SEED_ARGB), true);
            init_ui_kit(dark, cx);
            cx.set_reduce_motion(false);
        });

        struct ThroughputHost {
            down_bps: u64,
            up_bps: u64,
        }

        impl Render for ThroughputHost {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div()
                    .w(px(640.0))
                    .h(px(120.0))
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(28.0))
                    .child(
                        RollingThroughput::new("test-down-bps", self.down_bps)
                            .arrow_suffix(" ↓")
                            .min_width(px(196.0)),
                    )
                    .child(
                        RollingThroughput::new("test-up-bps", self.up_bps)
                            .value_role(TypeRole::HeadlineLarge)
                            .unit_role(TypeRole::TitleSmall)
                            .value_color(ColorRole::OnSurfaceVariant)
                            .unit_color(ColorRole::Secondary)
                            .arrow_suffix(" ↑")
                            .value_unit_gap(px(6.0)),
                    )
            }
        }

        let window = cx.add_window(|_window, _cx| ThroughputHost {
            down_bps: 32,
            up_bps: 535,
        });

        // Initial settled draw + same-unit roll + cross-unit roll + downward roll.
        for (down_bps, up_bps) in [
            (32_u64, 535_u64),
            (535, 980),
            (1_434, 24_576),
            (12_800_000, 1_572_864),
            (32, 0),
        ] {
            window
                .update(cx, |view, window, _cx| {
                    view.down_bps = down_bps;
                    view.up_bps = up_bps;
                    window.refresh();
                })
                .expect("update throughput host");
            cx.update_window(window.into(), |_, window, cx| {
                let _ = window.draw(cx);
                let _ = window.draw(cx);
                assert!(
                    gpui_base::test_support::find(window, &[], &ElementId::from("test-down-bps"))
                        .is_some(),
                    "download RollingThroughput must be discoverable via test_support"
                );
                assert!(
                    gpui_base::test_support::find(window, &[], &ElementId::from("test-up-bps"))
                        .is_some(),
                    "upload RollingThroughput must be discoverable via test_support"
                );
            })
            .expect("draw succeeds");
        }

        // Verify reduce_motion snaps cleanly without panicking.
        cx.update(|cx| cx.set_reduce_motion(true));
        window
            .update(cx, |view, window, _cx| {
                view.down_bps = 8_388_608;
                view.up_bps = 131_072;
                window.refresh();
            })
            .expect("update throughput host for reduced motion");
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("reduced motion draw succeeds");
    }
}
