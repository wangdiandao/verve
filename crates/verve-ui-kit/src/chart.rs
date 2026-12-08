//! GPU-accelerated Canvas Wavy Activity Horizon traffic chart and smooth mini sparkline.

use std::panic::Location;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use gpui::{
    App, Bounds, ElementId, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Point,
    RenderOnce, Styled, Window, canvas, div, linear_color_stop, linear_gradient, point, px,
};
use gpui_material::Text;
use gpui_material::theme::ColorRole;
use serde::{Deserialize, Serialize};

use crate::format::format_throughput_bps_shared;
use crate::theme::theme_tokens;

const MIN_SCALE_PEAK_BPS: u64 = 1024;
const CHART_VERTICAL_PADDING_PX: f32 = 8.0;
const SLIDE_DURATION_SECS: f32 = 0.82;
const PEAK_RISE_TAU_SECS: f64 = 0.14;
const PEAK_DECAY_TAU_SECS: f64 = 0.42;
const PEAK_SETTLE_REL_EPSILON: f64 = 0.002;

/// Single throughput sample in bytes per second for upload and download streams.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficDataPoint {
    /// Upload throughput in bytes per second.
    pub up_bps: u64,
    /// Download throughput in bytes per second.
    pub down_bps: u64,
}

/// Time window presets supported by the traffic chart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ChartWindow {
    /// 60 one-second samples (1 minute).
    #[default]
    OneMinute,
    /// 300 one-second samples (5 minutes).
    FiveMinutes,
}

impl ChartWindow {
    /// Returns the sample capacity for this window.
    pub const fn sample_count(&self) -> usize {
        match self {
            Self::OneMinute => 60,
            Self::FiveMinutes => 300,
        }
    }

    /// Returns a compact UI label for this window (`"1m"` or `"5m"`).
    pub const fn label(&self) -> &'static str {
        match self {
            Self::OneMinute => "1m",
            Self::FiveMinutes => "5m",
        }
    }
}

/// Normalized, right-aligned upload and download series ready for canvas path rendering.
#[derive(Clone, Debug, PartialEq)]
pub struct NormalizedTrafficSeries {
    /// Peak throughput in bytes per second across the visible window (floored at `1024`).
    pub peak_bps: u64,
    /// Number of real samples present in the visible window (`<= capacity`).
    pub sample_count: usize,
    /// Right-aligned normalized upload points in `0.0..=1.0`.
    pub up: Vec<f32>,
    /// Right-aligned normalized download points in `0.0..=1.0`.
    pub down: Vec<f32>,
}

/// Normalizes `points` into `[0.0..=1.0]` coordinates across a fixed-width `capacity` window.
///
/// - When `points.len() > capacity`, only the trailing `capacity` samples are retained.
/// - When `points.len() < capacity`, samples are right-aligned (leading slots are `0.0`) so live
///   telemetry enters from the right edge like an oscilloscope.
/// - `peak_bps` is floored at `1024` B/s to avoid division by zero when traffic is idle.
pub fn normalize_series(points: &[TrafficDataPoint], capacity: usize) -> NormalizedTrafficSeries {
    if capacity == 0 {
        return NormalizedTrafficSeries {
            peak_bps: MIN_SCALE_PEAK_BPS,
            sample_count: 0,
            up: Vec::new(),
            down: Vec::new(),
        };
    }

    let start = points.len().saturating_sub(capacity);
    let visible = &points[start..];

    let max_bps = visible.iter().fold(0_u64, |acc, point| {
        acc.max(point.up_bps).max(point.down_bps)
    });
    let peak_bps = max_bps.max(MIN_SCALE_PEAK_BPS);
    let peak_f64 = peak_bps as f64;

    let pad = capacity.saturating_sub(visible.len());
    let mut up = Vec::with_capacity(capacity);
    let mut down = Vec::with_capacity(capacity);
    up.resize(pad, 0.0_f32);
    down.resize(pad, 0.0_f32);

    for point in visible {
        let norm_up = ((point.up_bps as f64) / peak_f64).clamp(0.0, 1.0) as f32;
        let norm_down = ((point.down_bps as f64) / peak_f64).clamp(0.0, 1.0) as f32;
        up.push(norm_up);
        down.push(norm_down);
    }

    NormalizedTrafficSeries {
        peak_bps,
        sample_count: visible.len(),
        up,
        down,
    }
}

/// Normalizes an exact-size cloneable iterator of [`TrafficDataPoint`]s directly into
/// `[0.0..=1.0]` coordinates across a fixed-width `capacity` window without allocating
/// an intermediate `Vec<TrafficDataPoint>`.
///
/// Useful when reading directly from a ring buffer such as `VecDeque` via `.iter().map(...)`.
pub fn normalize_series_from_iter<I>(points: I, capacity: usize) -> NormalizedTrafficSeries
where
    I: IntoIterator<Item = TrafficDataPoint>,
    I::IntoIter: ExactSizeIterator + Clone,
{
    if capacity == 0 {
        return NormalizedTrafficSeries {
            peak_bps: MIN_SCALE_PEAK_BPS,
            sample_count: 0,
            up: Vec::new(),
            down: Vec::new(),
        };
    }

    let iter = points.into_iter();
    let total_len = iter.len();
    let skip = total_len.saturating_sub(capacity);
    let visible_len = total_len - skip;

    let max_bps = iter.clone().skip(skip).fold(0_u64, |acc, point| {
        acc.max(point.up_bps).max(point.down_bps)
    });
    let peak_bps = max_bps.max(MIN_SCALE_PEAK_BPS);
    let peak_f64 = peak_bps as f64;

    let pad = capacity.saturating_sub(visible_len);
    let mut up = Vec::with_capacity(capacity);
    let mut down = Vec::with_capacity(capacity);
    up.resize(pad, 0.0_f32);
    down.resize(pad, 0.0_f32);

    for point in iter.skip(skip) {
        let norm_up = ((point.up_bps as f64) / peak_f64).clamp(0.0, 1.0) as f32;
        let norm_down = ((point.down_bps as f64) / peak_f64).clamp(0.0, 1.0) as f32;
        up.push(norm_up);
        down.push(norm_down);
    }

    NormalizedTrafficSeries {
        peak_bps,
        sample_count: visible_len,
        up,
        down,
    }
}

enum TrafficSeriesSource {
    Owned(Vec<TrafficDataPoint>),
    SharedSlice(Arc<[TrafficDataPoint]>),
    SharedVec(Arc<Vec<TrafficDataPoint>>),
    Normalized(Arc<NormalizedTrafficSeries>),
}

enum PaintedSeries {
    Owned(NormalizedTrafficSeries),
    Shared(Arc<NormalizedTrafficSeries>),
}

impl PaintedSeries {
    fn as_ref(&self) -> &NormalizedTrafficSeries {
        match self {
            Self::Owned(series) => series,
            Self::Shared(series) => series,
        }
    }
}

impl TrafficSeriesSource {
    fn into_painted(self, capacity: usize) -> PaintedSeries {
        match self {
            Self::Owned(points) => PaintedSeries::Owned(normalize_series(&points, capacity)),
            Self::SharedSlice(points) => PaintedSeries::Owned(normalize_series(&points, capacity)),
            Self::SharedVec(points) => PaintedSeries::Owned(normalize_series(&points, capacity)),
            Self::Normalized(series) => PaintedSeries::Shared(series),
        }
    }
}

/// Full-width Material 3 Expressive Wavy Activity Horizon chart with smooth monotone cubic curves,
/// animated Y-axis scaling and live sample glide, vertical tonal area gradients, and zero heavy
/// box borders.
#[derive(IntoElement)]
pub struct TrafficChart {
    id: ElementId,
    source: TrafficSeriesSource,
    window: ChartWindow,
    height: Pixels,
    show_peak_label: bool,
    borderless: bool,
}

impl TrafficChart {
    /// Creates a traffic chart from a slice or vector of throughput samples.
    #[track_caller]
    pub fn new(points: impl Into<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(
            ElementId::CodeLocation(*Location::caller()),
            TrafficSeriesSource::Owned(points.into()),
        )
    }

    /// Creates a traffic chart from a shared slice without copying the underlying samples.
    #[track_caller]
    pub fn from_shared(points: Arc<[TrafficDataPoint]>) -> Self {
        Self::with_source(
            ElementId::CodeLocation(*Location::caller()),
            TrafficSeriesSource::SharedSlice(points),
        )
    }

    /// Creates a traffic chart from a shared `Vec` without copying the underlying samples.
    #[track_caller]
    pub fn from_arc_vec(points: Arc<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(
            ElementId::CodeLocation(*Location::caller()),
            TrafficSeriesSource::SharedVec(points),
        )
    }

    /// Creates a traffic chart directly from a borrowed slice for `window` without allocating
    /// an intermediate `Vec<TrafficDataPoint>`.
    ///
    /// Because the series is normalized immediately for `window`, subsequent calls to
    /// [`Self::window`] do not re-normalize it.
    #[track_caller]
    pub fn from_slice(points: &[TrafficDataPoint], window: ChartWindow) -> Self {
        let series = normalize_series(points, window.sample_count());
        Self {
            id: ElementId::CodeLocation(*Location::caller()),
            source: TrafficSeriesSource::Normalized(Arc::new(series)),
            window,
            height: px(124.0),
            show_peak_label: true,
            borderless: false,
        }
    }

    /// Creates a traffic chart directly from a cloneable exact-size iterator (such as a mapped
    /// `VecDeque` iterator) without allocating an intermediate `Vec<TrafficDataPoint>`.
    ///
    /// Because the series is normalized immediately for `window`, subsequent calls to
    /// [`Self::window`] do not re-normalize it.
    #[track_caller]
    pub fn from_iter_window<I>(points: I, window: ChartWindow) -> Self
    where
        I: IntoIterator<Item = TrafficDataPoint>,
        I::IntoIter: ExactSizeIterator + Clone,
    {
        let series = normalize_series_from_iter(points, window.sample_count());
        Self {
            id: ElementId::CodeLocation(*Location::caller()),
            source: TrafficSeriesSource::Normalized(Arc::new(series)),
            window,
            height: px(124.0),
            show_peak_label: true,
            borderless: false,
        }
    }

    /// Creates a traffic chart from a pre-normalized series, avoiding per-frame normalization.
    ///
    /// Subsequent calls to [`Self::window`] do not re-normalize the provided series.
    #[track_caller]
    pub fn from_normalized(series: impl Into<Arc<NormalizedTrafficSeries>>) -> Self {
        Self::with_source(
            ElementId::CodeLocation(*Location::caller()),
            TrafficSeriesSource::Normalized(series.into()),
        )
    }

    fn with_source(id: ElementId, source: TrafficSeriesSource) -> Self {
        Self {
            id,
            source,
            window: ChartWindow::OneMinute,
            height: px(124.0),
            show_peak_label: true,
            borderless: false,
        }
    }

    /// Assigns a stable [`ElementId`] for preserving scale/slide animation state across renders.
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    /// Sets the sample window capacity ([`ChartWindow::OneMinute`] or [`ChartWindow::FiveMinutes`]).
    pub fn window(mut self, window: ChartWindow) -> Self {
        self.window = window;
        self
    }

    /// Overrides the chart canvas height (defaults to `124px`).
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }

    /// Toggles the top-right peak scale caption (enabled by default).
    pub fn show_peak_label(mut self, show: bool) -> Self {
        self.show_peak_label = show;
        self
    }

    /// Renders directly on the parent surface without a tonal container backdrop (Editorial Sanctuary horizon style).
    pub fn borderless(mut self, borderless: bool) -> Self {
        self.borderless = borderless;
        self
    }
}

impl RenderOnce for TrafficChart {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let series = self.source.into_painted(self.window.sample_count());
        let reduced_motion = cx.reduce_motion();
        let window_visible = window.is_visible();
        let now = cx.background_executor().now();

        let anim_state =
            window.use_keyed_state((self.id.clone(), "traffic-chart-anim"), cx, |_, _| {
                TrafficChartAnimState::default()
            });

        let (frame, running) = anim_state.update(cx, |state, _| {
            state.sync_and_step(series.as_ref(), now, reduced_motion || !window_visible)
        });
        if running && window_visible {
            window.request_animation_frame();
        }

        // Concept C borderless Wavy Activity Horizon suppresses the floating peak badge pill
        // and rests inside a serene `rounded(22px)` `surface_container_low` vessel.
        let peak_caption = (!self.borderless && self.show_peak_label)
            .then(|| format_throughput_bps_shared(frame.displayed_peak_bps));

        let down_color = tokens.primary;
        let up_color = if self.borderless {
            tokens.secondary.opacity(0.55)
        } else {
            tokens.tertiary
        };
        let baseline_color = (!self.borderless).then(|| {
            tokens
                .outline_variant
                .opacity(if tokens.is_dark { 0.32 } else { 0.42 })
        });
        let borderless = self.borderless;

        let chart_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, _cx| {
                paint_traffic_frame(
                    bounds,
                    &frame,
                    TrafficCanvasStyle {
                        down_color,
                        up_color,
                        baseline_color,
                        down_stroke_width: px(2.4),
                        up_stroke_width: px(1.8),
                        fill_alpha: if borderless {
                            if tokens.is_dark { 0.16 } else { 0.13 }
                        } else if tokens.is_dark {
                            0.24
                        } else {
                            0.20
                        },
                        serene_resting_horizon: borderless,
                    },
                    window,
                );
            },
        )
        .size_full();

        let mut root = div()
            .relative()
            .w_full()
            .h(self.height)
            .rounded(if self.borderless { px(22.0) } else { px(20.0) })
            .bg(tokens.surface_container_low)
            .overflow_hidden()
            .child(chart_canvas);

        if let Some(peak_caption) = peak_caption {
            root = root.child(
                div()
                    .absolute()
                    .top(px(8.0))
                    .right(px(10.0))
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded_full()
                    .bg(tokens.surface_container_high.opacity(0.88))
                    .child(
                        Text::label_medium(peak_caption)
                            .color(ColorRole::OnSurfaceVariant)
                            .emphasized(true),
                    ),
            );
        }

        root
    }
}

/// Borderless `40px`-tall mini sparkline for `AppShell`'s sidebar footer telemetry pod.
#[derive(IntoElement)]
pub struct MiniSparkline {
    source: TrafficSeriesSource,
    window: ChartWindow,
    height: Pixels,
}

impl MiniSparkline {
    /// Creates a compact sparkline from a slice or vector of throughput samples.
    pub fn new(points: impl Into<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(TrafficSeriesSource::Owned(points.into()))
    }

    /// Creates a compact sparkline from a shared slice without copying the underlying samples.
    pub fn from_shared(points: Arc<[TrafficDataPoint]>) -> Self {
        Self::with_source(TrafficSeriesSource::SharedSlice(points))
    }

    /// Creates a compact sparkline from a shared `Vec` without copying the underlying samples.
    pub fn from_arc_vec(points: Arc<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(TrafficSeriesSource::SharedVec(points))
    }

    /// Creates a compact sparkline directly from a borrowed slice for `window` without allocating
    /// an intermediate `Vec<TrafficDataPoint>`.
    ///
    /// Because the series is normalized immediately for `window`, subsequent calls to
    /// [`Self::window`] do not re-normalize it.
    pub fn from_slice(points: &[TrafficDataPoint], window: ChartWindow) -> Self {
        let series = normalize_series(points, window.sample_count());
        Self {
            source: TrafficSeriesSource::Normalized(Arc::new(series)),
            window,
            height: px(40.0),
        }
    }

    /// Creates a compact sparkline directly from a cloneable exact-size iterator (such as a mapped
    /// `VecDeque` iterator) without allocating an intermediate `Vec<TrafficDataPoint>`.
    ///
    /// Because the series is normalized immediately for `window`, subsequent calls to
    /// [`Self::window`] do not re-normalize it.
    pub fn from_iter_window<I>(points: I, window: ChartWindow) -> Self
    where
        I: IntoIterator<Item = TrafficDataPoint>,
        I::IntoIter: ExactSizeIterator + Clone,
    {
        let series = normalize_series_from_iter(points, window.sample_count());
        Self {
            source: TrafficSeriesSource::Normalized(Arc::new(series)),
            window,
            height: px(40.0),
        }
    }

    /// Creates a compact sparkline from a pre-normalized series, avoiding per-frame normalization.
    ///
    /// Subsequent calls to [`Self::window`] do not re-normalize the provided series.
    pub fn from_normalized(series: impl Into<Arc<NormalizedTrafficSeries>>) -> Self {
        Self::with_source(TrafficSeriesSource::Normalized(series.into()))
    }

    fn with_source(source: TrafficSeriesSource) -> Self {
        Self {
            source,
            window: ChartWindow::OneMinute,
            height: px(40.0),
        }
    }

    /// Sets the sample window capacity (defaults to [`ChartWindow::OneMinute`]).
    pub fn window(mut self, window: ChartWindow) -> Self {
        self.window = window;
        self
    }

    /// Overrides the sparkline height (defaults to `40px`).
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = height;
        self
    }
}

impl RenderOnce for MiniSparkline {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let series = self.source.into_painted(self.window.sample_count());

        let down_color = tokens.primary;
        let up_color = tokens.tertiary;

        div().w_full().h(self.height).child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _cx| {
                    paint_traffic_canvas(
                        bounds,
                        series.as_ref(),
                        TrafficCanvasStyle {
                            down_color,
                            up_color,
                            baseline_color: None,
                            down_stroke_width: px(1.8),
                            up_stroke_width: px(1.4),
                            fill_alpha: 0.16,
                            serene_resting_horizon: false,
                        },
                        window,
                    );
                },
            )
            .size_full(),
        )
    }
}

struct TrafficCanvasStyle {
    down_color: Hsla,
    up_color: Hsla,
    baseline_color: Option<Hsla>,
    down_stroke_width: Pixels,
    up_stroke_width: Pixels,
    fill_alpha: f32,
    serene_resting_horizon: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct TrafficAnimFrame {
    displayed_peak_bps: u64,
    all_zero: bool,
    /// Number of visible slots in the viewport (always `>= down.len().saturating_sub(1)`).
    viewport_slots: usize,
    /// Horizontal slide offset in slot units (`0.0` = settled, `0.0..1.0` = sliding `N+1` points left).
    x_slide: f32,
    up: Vec<f32>,
    down: Vec<f32>,
}

#[derive(Default)]
struct TrafficChartAnimState {
    last_down_bps: Vec<f64>,
    last_up_bps: Vec<f64>,
    prev_head_down_bps: f64,
    prev_head_up_bps: f64,
    target_peak_bps: f64,
    displayed_peak_bps: f64,
    slide_progress: f32,
    slide_started_at: Option<Instant>,
    last_tick_at: Option<Instant>,
    settled: bool,
}

impl TrafficChartAnimState {
    fn sync_and_step(
        &mut self,
        series: &NormalizedTrafficSeries,
        now: Instant,
        snap: bool,
    ) -> (TrafficAnimFrame, bool) {
        let target_peak = series.peak_bps.max(MIN_SCALE_PEAK_BPS) as f64;
        let next_down: Vec<f64> = series
            .down
            .iter()
            .map(|&v| f64::from(v.clamp(0.0, 1.0)) * target_peak)
            .collect();
        let next_up: Vec<f64> = series
            .up
            .iter()
            .map(|&v| f64::from(v.clamp(0.0, 1.0)) * target_peak)
            .collect();

        if self.last_down_bps.is_empty() || next_down.is_empty() {
            self.last_down_bps = next_down;
            self.last_up_bps = next_up;
            self.prev_head_down_bps = 0.0;
            self.prev_head_up_bps = 0.0;
            self.target_peak_bps = target_peak;
            self.displayed_peak_bps = target_peak;
            self.slide_progress = 1.0;
            self.slide_started_at = None;
            self.last_tick_at = None;
            self.settled = true;
            return (self.build_frame(), false);
        }

        let eps = (target_peak.max(self.target_peak_bps) * 1e-4).max(2.0);
        let unchanged = self.last_down_bps.len() == next_down.len()
            && self.last_up_bps.len() == next_up.len()
            && (self.target_peak_bps - target_peak).abs() <= eps
            && series_approx_eq(&self.last_down_bps, &next_down, eps)
            && series_approx_eq(&self.last_up_bps, &next_up, eps);

        if unchanged && self.settled {
            return (self.build_frame(), false);
        }

        if !unchanged {
            if snap {
                self.last_down_bps = next_down;
                self.last_up_bps = next_up;
                self.prev_head_down_bps = 0.0;
                self.prev_head_up_bps = 0.0;
                self.target_peak_bps = target_peak;
                self.displayed_peak_bps = target_peak;
                self.slide_progress = 1.0;
                self.slide_started_at = None;
                self.last_tick_at = None;
                self.settled = true;
                return (self.build_frame(), false);
            }

            let is_single_step_shift = next_down.len() == self.last_down_bps.len()
                && next_down.len() >= 2
                && next_up.len() == self.last_up_bps.len()
                && series_approx_eq(
                    &self.last_down_bps[1..],
                    &next_down[..next_down.len() - 1],
                    eps,
                )
                && series_approx_eq(&self.last_up_bps[1..], &next_up[..next_up.len() - 1], eps);

            if is_single_step_shift {
                self.prev_head_down_bps = self.last_down_bps[0];
                self.prev_head_up_bps = self.last_up_bps[0];
                self.slide_progress = 0.0;
                self.slide_started_at = Some(now);
            } else {
                self.slide_progress = 1.0;
                self.slide_started_at = None;
            }

            self.last_down_bps = next_down;
            self.last_up_bps = next_up;
            self.target_peak_bps = target_peak;
            self.settled = false;
            if self.last_tick_at.is_none() {
                self.last_tick_at = Some(now);
            }
        }

        if snap {
            self.displayed_peak_bps = self.target_peak_bps;
            self.slide_progress = 1.0;
            self.slide_started_at = None;
            self.last_tick_at = None;
            self.settled = true;
            return (self.build_frame(), false);
        }

        let dt = self.last_tick_at.map_or(0.0, |prev| {
            now.saturating_duration_since(prev)
                .as_secs_f64()
                .clamp(0.0, 0.05)
        });
        self.last_tick_at = Some(now);

        if let Some(started) = self.slide_started_at {
            let raw_t = (now.saturating_duration_since(started).as_secs_f32()
                / SLIDE_DURATION_SECS)
                .clamp(0.0, 1.0);
            if raw_t >= 1.0 {
                self.slide_progress = 1.0;
                self.slide_started_at = None;
            } else {
                // Blend steady linear glide with soft ease-out so continuous 1 Hz updates
                // stream smoothly while settling gently when traffic stops.
                let ease_out = 1.0 - (1.0 - raw_t).powi(2);
                self.slide_progress = raw_t * 0.35 + ease_out * 0.65;
            }
        }

        if dt > 0.0 && self.displayed_peak_bps != self.target_peak_bps {
            let tau = if self.target_peak_bps > self.displayed_peak_bps {
                PEAK_RISE_TAU_SECS
            } else {
                PEAK_DECAY_TAU_SECS
            };
            let alpha = 1.0 - (-dt / tau).exp();
            self.displayed_peak_bps += (self.target_peak_bps - self.displayed_peak_bps) * alpha;
        }
        let rel_diff = ((self.displayed_peak_bps - self.target_peak_bps)
            / self.target_peak_bps.max(1.0))
        .abs();
        if rel_diff <= PEAK_SETTLE_REL_EPSILON {
            self.displayed_peak_bps = self.target_peak_bps;
        }

        let running =
            self.slide_started_at.is_some() || self.displayed_peak_bps != self.target_peak_bps;
        self.settled = !running;
        if self.settled {
            self.last_tick_at = None;
        }
        (self.build_frame(), running)
    }

    fn build_frame(&self) -> TrafficAnimFrame {
        let scale = self.displayed_peak_bps.max(MIN_SCALE_PEAK_BPS as f64);
        let sliding = self.slide_started_at.is_some() && self.slide_progress < 1.0;
        let viewport_slots = self.last_down_bps.len();

        let (raw_up, raw_down, x_slide) = if sliding && viewport_slots >= 2 {
            let mut up = Vec::with_capacity(viewport_slots + 1);
            let mut down = Vec::with_capacity(viewport_slots + 1);
            up.push((self.prev_head_up_bps / scale).clamp(0.0, 1.0) as f32);
            down.push((self.prev_head_down_bps / scale).clamp(0.0, 1.0) as f32);
            up.extend(
                self.last_up_bps
                    .iter()
                    .map(|&v| (v / scale).clamp(0.0, 1.0) as f32),
            );
            down.extend(
                self.last_down_bps
                    .iter()
                    .map(|&v| (v / scale).clamp(0.0, 1.0) as f32),
            );
            (up, down, self.slide_progress)
        } else {
            let up: Vec<f32> = self
                .last_up_bps
                .iter()
                .map(|&v| (v / scale).clamp(0.0, 1.0) as f32)
                .collect();
            let down: Vec<f32> = self
                .last_down_bps
                .iter()
                .map(|&v| (v / scale).clamp(0.0, 1.0) as f32)
                .collect();
            (up, down, 0.0)
        };

        let all_zero = raw_down.iter().all(|&v| v <= f32::EPSILON)
            && raw_up.iter().all(|&v| v <= f32::EPSILON);

        TrafficAnimFrame {
            displayed_peak_bps: (scale.round() as u64).max(MIN_SCALE_PEAK_BPS),
            all_zero,
            viewport_slots,
            x_slide,
            up: if all_zero {
                raw_up
            } else {
                smooth_series_values(&raw_up)
            },
            down: if all_zero {
                raw_down
            } else {
                smooth_series_values(&raw_down)
            },
        }
    }
}

fn series_approx_eq(a: &[f64], b: &[f64], eps: f64) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() <= eps)
}

/// Applies a gentle 3-tap shape-preserving smoothing kernel (`[0.18, 0.64, 0.18]`) so brief
/// single-second bursts render as fluid organic hills instead of jagged needles, while
/// preserving flat zero baselines, plateaus, and `[0.0, 1.0]` bounds.
fn smooth_series_values(values: &[f32]) -> Vec<f32> {
    let n = values.len();
    if n < 3 {
        return values.iter().map(|v| v.clamp(0.0, 1.0)).collect();
    }
    let mut out = Vec::with_capacity(n);
    out.push((0.78 * values[0] + 0.22 * values[1]).clamp(0.0, 1.0));
    for i in 1..n - 1 {
        let smoothed = 0.18 * values[i - 1] + 0.64 * values[i] + 0.18 * values[i + 1];
        out.push(smoothed.clamp(0.0, 1.0));
    }
    out.push((0.22 * values[n - 2] + 0.78 * values[n - 1]).clamp(0.0, 1.0));
    out
}

static RESTING_HORIZON_DOWN: LazyLock<Vec<f32>> =
    LazyLock::new(|| resting_horizon_series(32, 0.35, 0.22, 0.045));
static RESTING_HORIZON_UP: LazyLock<Vec<f32>> =
    LazyLock::new(|| resting_horizon_series(32, 2.15, 0.16, 0.035));

fn resting_horizon_series(count: usize, phase_offset: f32, base: f32, amp: f32) -> Vec<f32> {
    let n = count.max(24);
    let denom = (n - 1) as f32;
    (0..n)
        .map(|i| {
            let t = i as f32 / denom;
            let wave = (t * std::f32::consts::TAU * 1.6 + phase_offset).sin() * amp
                + (t * std::f32::consts::TAU * 0.7 - phase_offset * 0.5).cos() * (amp * 0.45);
            (base + wave).clamp(0.06, 0.36)
        })
        .collect()
}

fn paint_traffic_canvas(
    bounds: Bounds<Pixels>,
    series: &NormalizedTrafficSeries,
    style: TrafficCanvasStyle,
    window: &mut Window,
) {
    let all_zero = series.down.iter().all(|&v| v <= f32::EPSILON)
        && series.up.iter().all(|&v| v <= f32::EPSILON);
    let frame = TrafficAnimFrame {
        displayed_peak_bps: series.peak_bps.max(MIN_SCALE_PEAK_BPS),
        all_zero,
        viewport_slots: series.down.len(),
        x_slide: 0.0,
        up: if all_zero {
            series.up.clone()
        } else {
            smooth_series_values(&series.up)
        },
        down: if all_zero {
            series.down.clone()
        } else {
            smooth_series_values(&series.down)
        },
    };
    paint_traffic_frame(bounds, &frame, style, window);
}

fn paint_traffic_frame(
    bounds: Bounds<Pixels>,
    frame: &TrafficAnimFrame,
    style: TrafficCanvasStyle,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !width.is_finite() || !height.is_finite() || width <= 1.0 || height <= 1.0 {
        return;
    }

    let pad_y = CHART_VERTICAL_PADDING_PX.min(height * 0.2);
    let plot_height = (height - pad_y * 2.0).max(1.0);
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y) + pad_y;
    let bottom = f32::from(bounds.origin.y) + height - pad_y;

    // Subtle Editorial Sanctuary horizon baseline (no noisy grid cage).
    if let Some(baseline_color) = style.baseline_color {
        let mut baseline = PathBuilder::stroke(px(1.0));
        baseline.move_to(point(px(left), px(bottom)));
        baseline.line_to(point(px(left + width), px(bottom)));
        if let Ok(path) = baseline.build() {
            window.paint_path(path, baseline_color);
        }
    }

    let plot = PlotRect {
        left,
        width,
        top,
        bottom,
        plot_height,
    };

    if style.serene_resting_horizon && frame.all_zero {
        paint_smooth_series(
            &RESTING_HORIZON_UP,
            RESTING_HORIZON_UP.len(),
            0.0,
            plot,
            style.up_color.opacity(0.65),
            style.fill_alpha * 0.55,
            style.up_stroke_width,
            window,
        );
        paint_smooth_series(
            &RESTING_HORIZON_DOWN,
            RESTING_HORIZON_DOWN.len(),
            0.0,
            plot,
            style.down_color.opacity(0.42),
            style.fill_alpha * 0.65,
            style.down_stroke_width,
            window,
        );
        return;
    }

    if frame.down.is_empty() || frame.up.is_empty() {
        return;
    }

    // Paint secondary upload horizon behind primary download curve for clear figure-ground depth.
    paint_smooth_series(
        &frame.up,
        frame.viewport_slots,
        frame.x_slide,
        plot,
        style.up_color,
        style.fill_alpha * 0.65,
        style.up_stroke_width,
        window,
    );
    paint_smooth_series(
        &frame.down,
        frame.viewport_slots,
        frame.x_slide,
        plot,
        style.down_color,
        style.fill_alpha,
        style.down_stroke_width,
        window,
    );
}

#[derive(Clone, Copy)]
struct PlotRect {
    left: f32,
    width: f32,
    top: f32,
    bottom: f32,
    plot_height: f32,
}

/// Computes Fritsch-Carlson monotone cubic Hermite Bezier control points for `coords`.
///
/// Guarantees `C1` continuity, horizontal tangents at every local peak, valley, and baseline
/// touchdown, and zero overshoot/undershoot outside `[min(y_i, y_{i+1}), max(y_i, y_{i+1})]`.
fn monotone_cubic_controls(
    coords: &[(f32, f32)],
    top: f32,
    bottom: f32,
) -> Vec<(Point<Pixels>, Point<Pixels>)> {
    let n = coords.len();
    if n < 2 {
        return Vec::new();
    }

    let mut secants = Vec::with_capacity(n - 1);
    for i in 0..n - 1 {
        let dx = coords[i + 1].0 - coords[i].0;
        let dy = coords[i + 1].1 - coords[i].1;
        secants.push(if dx.abs() > 1e-6 { dy / dx } else { 0.0 });
    }

    let mut tangents = vec![0.0_f32; n];
    tangents[0] = secants[0];
    tangents[n - 1] = secants[n - 2];

    for i in 1..n - 1 {
        let d_prev = secants[i - 1];
        let d_next = secants[i];
        if d_prev * d_next <= 0.0 {
            tangents[i] = 0.0;
        } else {
            let dx_prev = coords[i].0 - coords[i - 1].0;
            let dx_next = coords[i + 1].0 - coords[i].0;
            let w1 = 2.0 * dx_next + dx_prev;
            let w2 = dx_next + 2.0 * dx_prev;
            tangents[i] = (w1 + w2) / (w1 / d_prev + w2 / d_next);
        }
    }

    for i in 0..n - 1 {
        let d = secants[i];
        if d.abs() <= 1e-6 {
            tangents[i] = 0.0;
            tangents[i + 1] = 0.0;
        } else {
            let alpha = tangents[i] / d;
            let beta = tangents[i + 1] / d;
            let sum_sq = alpha * alpha + beta * beta;
            if sum_sq > 9.0 {
                let tau = 3.0 / sum_sq.sqrt();
                tangents[i] = tau * alpha * d;
                tangents[i + 1] = tau * beta * d;
            }
        }
    }

    let mut controls = Vec::with_capacity(n - 1);
    for i in 0..n - 1 {
        let p1 = coords[i];
        let p2 = coords[i + 1];
        let dx_third = (p2.0 - p1.0) / 3.0;
        let c1y = (p1.1 + tangents[i] * dx_third).clamp(top, bottom);
        let c2y = (p2.1 - tangents[i + 1] * dx_third).clamp(top, bottom);
        controls.push((
            point(px(p1.0 + dx_third), px(c1y)),
            point(px(p2.0 - dx_third), px(c2y)),
        ));
    }
    controls
}

#[allow(clippy::too_many_arguments)]
fn paint_smooth_series(
    values: &[f32],
    viewport_slots: usize,
    x_slide: f32,
    plot: PlotRect,
    color: Hsla,
    fill_alpha: f32,
    stroke_width: Pixels,
    window: &mut Window,
) {
    if values.is_empty() {
        return;
    }

    if values.len() == 1 {
        let y = plot.bottom - values[0].clamp(0.0, 1.0) * plot.plot_height;
        let p0 = point(px(plot.left), px(y));
        let p1 = point(px(plot.left + plot.width), px(y));

        if fill_alpha > 0.0 {
            let mut fill = PathBuilder::fill();
            fill.move_to(point(p0.x, px(plot.bottom)));
            fill.line_to(p0);
            fill.line_to(p1);
            fill.line_to(point(p1.x, px(plot.bottom)));
            fill.close();
            if let Ok(path) = fill.build() {
                window.paint_path(
                    path,
                    linear_gradient(
                        180.0,
                        linear_color_stop(color.opacity(fill_alpha), 0.0),
                        linear_color_stop(color.opacity(0.0), 1.0),
                    ),
                );
            }
        }

        let mut stroke = PathBuilder::stroke(stroke_width);
        stroke.move_to(p0);
        stroke.line_to(p1);
        if let Ok(path) = stroke.build() {
            window.paint_path(path, color);
        }
        return;
    }

    let count = values.len();
    let slots = viewport_slots.max(2);
    let dx = plot.width / (slots - 1) as f32;
    let coords: Vec<(f32, f32)> = values
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            let x = plot.left + (index as f32 - x_slide) * dx;
            let y = plot.bottom - value.clamp(0.0, 1.0) * plot.plot_height;
            (x, y)
        })
        .collect();
    let controls = monotone_cubic_controls(&coords, plot.top, plot.bottom);

    if fill_alpha > 0.0 {
        let mut fill = PathBuilder::fill();
        fill.move_to(point(px(coords[0].0), px(plot.bottom)));
        fill.line_to(point(px(coords[0].0), px(coords[0].1)));
        for i in 0..count - 1 {
            let p2 = coords[i + 1];
            let (c1, c2) = controls[i];
            fill.cubic_bezier_to(point(px(p2.0), px(p2.1)), c1, c2);
        }
        fill.line_to(point(px(coords[count - 1].0), px(plot.bottom)));
        fill.close();
        if let Ok(path) = fill.build() {
            window.paint_path(
                path,
                linear_gradient(
                    180.0,
                    linear_color_stop(color.opacity(fill_alpha), 0.0),
                    linear_color_stop(color.opacity(0.0), 1.0),
                ),
            );
        }
    }

    let mut stroke = PathBuilder::stroke(stroke_width);
    stroke.move_to(point(px(coords[0].0), px(coords[0].1)));
    for i in 0..count - 1 {
        let p2 = coords[i + 1];
        let (c1, c2) = controls[i];
        stroke.cubic_bezier_to(point(px(p2.0), px(p2.1)), c1, c2);
    }
    if let Ok(path) = stroke.build() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_window_metadata_matches_spec() {
        assert_eq!(ChartWindow::default(), ChartWindow::OneMinute);
        assert_eq!(ChartWindow::OneMinute.sample_count(), 60);
        assert_eq!(ChartWindow::OneMinute.label(), "1m");
        assert_eq!(ChartWindow::FiveMinutes.sample_count(), 300);
        assert_eq!(ChartWindow::FiveMinutes.label(), "5m");
    }

    #[test]
    fn normalize_series_handles_empty_and_zero_traffic() {
        let empty = normalize_series(&[], 60);
        assert_eq!(empty.peak_bps, 1024);
        assert_eq!(empty.sample_count, 0);
        assert_eq!(empty.up.len(), 60);
        assert_eq!(empty.down.len(), 60);
        assert!(empty.up.iter().all(|&v| v == 0.0));
        assert!(empty.down.iter().all(|&v| v == 0.0));

        let idle = vec![TrafficDataPoint::default(); 5];
        let normalized_idle = normalize_series(&idle, 10);
        assert_eq!(normalized_idle.peak_bps, 1024);
        assert_eq!(normalized_idle.sample_count, 5);
        assert_eq!(normalized_idle.up, vec![0.0; 10]);
        assert_eq!(normalized_idle.down, vec![0.0; 10]);

        let zero_cap = normalize_series(&idle, 0);
        assert_eq!(zero_cap.peak_bps, 1024);
        assert!(zero_cap.up.is_empty());
        assert!(zero_cap.down.is_empty());
    }

    #[test]
    fn normalize_series_right_aligns_partial_windows() {
        let samples = vec![
            TrafficDataPoint {
                up_bps: 512,
                down_bps: 1024,
            },
            TrafficDataPoint {
                up_bps: 2048,
                down_bps: 1024,
            },
        ];

        let normalized = normalize_series(&samples, 5);
        assert_eq!(normalized.peak_bps, 2048);
        assert_eq!(normalized.sample_count, 2);
        assert_eq!(normalized.up, vec![0.0, 0.0, 0.0, 0.25, 1.0]);
        assert_eq!(normalized.down, vec![0.0, 0.0, 0.0, 0.5, 0.5]);
    }

    #[test]
    fn normalize_series_truncates_older_samples_and_scales_high_throughput() {
        let samples = vec![
            TrafficDataPoint {
                up_bps: 10_000_000_000,
                down_bps: 10_000_000_000,
            },
            TrafficDataPoint {
                up_bps: 2_500_000,
                down_bps: 5_000_000,
            },
            TrafficDataPoint {
                up_bps: 1_250_000,
                down_bps: 10_000_000,
            },
        ];

        // Only the last 2 samples remain in view, so the 10 GB/s outlier is excluded.
        let normalized = normalize_series(&samples, 2);
        assert_eq!(normalized.peak_bps, 10_000_000);
        assert_eq!(normalized.sample_count, 2);
        assert!((normalized.up[0] - 0.25).abs() < 1e-6);
        assert!((normalized.up[1] - 0.125).abs() < 1e-6);
        assert!((normalized.down[0] - 0.5).abs() < 1e-6);
        assert!((normalized.down[1] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn normalize_series_from_iter_matches_slice_normalization() {
        use std::collections::VecDeque;

        let empty: VecDeque<TrafficDataPoint> = VecDeque::new();
        assert_eq!(
            normalize_series_from_iter(empty.iter().copied(), 60),
            normalize_series(&[], 60)
        );
        assert_eq!(
            normalize_series_from_iter(empty.iter().copied(), 0),
            normalize_series(&[], 0)
        );

        let samples = vec![
            TrafficDataPoint {
                up_bps: 10_000_000,
                down_bps: 20_000_000,
            },
            TrafficDataPoint {
                up_bps: 512,
                down_bps: 2_048,
            },
            TrafficDataPoint {
                up_bps: 1_024,
                down_bps: 4_096,
            },
        ];
        let mut ring = VecDeque::with_capacity(4);
        ring.push_back(TrafficDataPoint {
            up_bps: 999,
            down_bps: 999,
        });
        ring.pop_front();
        ring.extend(samples.iter().copied());

        for cap in [0, 1, 2, 3, 5, 60] {
            assert_eq!(
                normalize_series_from_iter(ring.iter().copied(), cap),
                normalize_series(&samples, cap),
                "mismatch for capacity {cap}"
            );
        }
    }

    #[test]
    fn shared_and_prenormalized_sources_avoid_extra_normalization() {
        let samples = vec![
            TrafficDataPoint {
                up_bps: 1_024,
                down_bps: 2_048,
            },
            TrafficDataPoint {
                up_bps: 2_048,
                down_bps: 4_096,
            },
        ];
        let expected = normalize_series(&samples, ChartWindow::OneMinute.sample_count());

        let shared_slice: Arc<[TrafficDataPoint]> = Arc::from(samples.as_slice());
        let painted_slice = TrafficSeriesSource::SharedSlice(shared_slice)
            .into_painted(ChartWindow::OneMinute.sample_count());
        assert_eq!(painted_slice.as_ref(), &expected);

        let shared_vec = Arc::new(samples.clone());
        let painted_vec = TrafficSeriesSource::SharedVec(shared_vec)
            .into_painted(ChartWindow::OneMinute.sample_count());
        assert_eq!(painted_vec.as_ref(), &expected);

        let shared_normalized = Arc::new(expected.clone());
        let painted_norm = TrafficSeriesSource::Normalized(Arc::clone(&shared_normalized))
            .into_painted(ChartWindow::FiveMinutes.sample_count());
        match painted_norm {
            PaintedSeries::Shared(arc) => assert!(Arc::ptr_eq(&arc, &shared_normalized)),
            PaintedSeries::Owned(_) => panic!("pre-normalized source should remain shared"),
        }
    }

    #[test]
    fn smooth_series_softens_isolated_spikes_while_preserving_baselines_and_plateaus() {
        let flat_zero = vec![0.0_f32; 8];
        assert_eq!(smooth_series_values(&flat_zero), flat_zero);

        let plateau = vec![0.8_f32; 8];
        let smoothed_plateau = smooth_series_values(&plateau);
        for v in smoothed_plateau {
            assert!((v - 0.8).abs() < 1e-5, "plateau must stay flat, got {v}");
        }

        let spike = vec![0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];
        let smoothed_spike = smooth_series_values(&spike);
        assert_eq!(smoothed_spike[0], 0.0);
        assert_eq!(smoothed_spike[1], 0.0);
        assert!(
            smoothed_spike[2] > 0.1 && smoothed_spike[2] < 0.3,
            "left shoulder should rise gently, got {}",
            smoothed_spike[2]
        );
        assert!(
            smoothed_spike[3] > 0.5 && smoothed_spike[3] < 0.75,
            "isolated needle peak should round gently, got {}",
            smoothed_spike[3]
        );
        assert!(
            (smoothed_spike[2] - smoothed_spike[4]).abs() < 1e-6,
            "isolated spike shoulders must be symmetric"
        );
        assert!(smoothed_spike.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn monotone_cubic_controls_avoid_overshoot_and_flatten_extrema_and_baselines() {
        let top = 8.0_f32;
        let bottom = 108.0_f32;
        // Flat baseline -> spike -> flat baseline.
        let coords = vec![
            (0.0, bottom),
            (20.0, bottom),
            (40.0, 48.0),
            (60.0, top),
            (80.0, 48.0),
            (100.0, bottom),
            (120.0, bottom),
        ];
        let controls = monotone_cubic_controls(&coords, top, bottom);
        assert_eq!(controls.len(), coords.len() - 1);

        // Flat baseline segments must stay strictly on the baseline with zero dip below.
        for &(c1, c2) in &[controls[0], controls[5]] {
            assert!((f32::from(c1.y) - bottom).abs() < 1e-4);
            assert!((f32::from(c2.y) - bottom).abs() < 1e-4);
        }

        // Peak at index 3 must have horizontal tangents on both incoming and outgoing segments.
        assert!((f32::from(controls[2].1.y) - top).abs() < 1e-4);
        assert!((f32::from(controls[3].0.y) - top).abs() < 1e-4);

        // Every cubic segment must remain strictly within [min(y1, y2), max(y1, y2)] (no overshoot).
        for (i, &(c1, c2)) in controls.iter().enumerate() {
            let y1 = coords[i].1;
            let y2 = coords[i + 1].1;
            let lo = y1.min(y2) - 1e-3;
            let hi = y1.max(y2) + 1e-3;
            for step in 0..=16 {
                let t = step as f32 / 16.0;
                let u = 1.0 - t;
                let y = u * u * u * y1
                    + 3.0 * u * u * t * f32::from(c1.y)
                    + 3.0 * u * t * t * f32::from(c2.y)
                    + t * t * t * y2;
                assert!(
                    y >= lo && y <= hi && y >= top - 1e-3 && y <= bottom + 1e-3,
                    "cubic segment {i} overshot at t={t}: y={y} outside [{lo}, {hi}]"
                );
            }
        }
    }

    #[test]
    fn anim_state_smooths_y_scale_and_slides_live_shifts_then_settles_to_idle() {
        use std::time::Duration;

        let t0 = Instant::now();
        let mut state = TrafficChartAnimState::default();

        let s0 = normalize_series(
            &[
                TrafficDataPoint {
                    up_bps: 100,
                    down_bps: 1_000,
                },
                TrafficDataPoint {
                    up_bps: 200,
                    down_bps: 2_000,
                },
                TrafficDataPoint {
                    up_bps: 300,
                    down_bps: 4_000,
                },
            ],
            5,
        );
        let (f0, running0) = state.sync_and_step(&s0, t0, false);
        assert!(!running0, "initial mount should settle immediately");
        assert_eq!(f0.displayed_peak_bps, 4_000);
        assert_eq!(f0.x_slide, 0.0);

        // Repeated identical frame stays strictly 0fps idle.
        let (_, running_idle) = state.sync_and_step(&s0, t0 + Duration::from_millis(16), false);
        assert!(!running_idle);

        // Incoming 1-step shift with a higher peak triggers smooth slide + smooth Y-scale rise.
        let s1 = normalize_series(
            &[
                TrafficDataPoint {
                    up_bps: 100,
                    down_bps: 1_000,
                },
                TrafficDataPoint {
                    up_bps: 200,
                    down_bps: 2_000,
                },
                TrafficDataPoint {
                    up_bps: 300,
                    down_bps: 4_000,
                },
                TrafficDataPoint {
                    up_bps: 1_000,
                    down_bps: 20_000,
                },
            ],
            5,
        );
        let t1 = t0 + Duration::from_secs(1);
        let (f1_start, running_start) = state.sync_and_step(&s1, t1, false);
        assert!(running_start, "1-step shift + peak change must animate");
        assert_eq!(
            f1_start.down.len(),
            6,
            "sliding frame should carry N+1 points for seamless edge glide"
        );
        assert_eq!(f1_start.displayed_peak_bps, 4_000);

        // Advance midway: Y-scale rises smoothly without jumping straight to 20_000 and slide advances.
        let mut last_peak = f1_start.displayed_peak_bps;
        let mut mid_slide = 0.0_f32;
        for step in 1..=8 {
            let (frame, running) =
                state.sync_and_step(&s1, t1 + Duration::from_millis(step * 40), false);
            assert!(running);
            assert!(
                frame.displayed_peak_bps >= last_peak && frame.displayed_peak_bps <= 20_000,
                "Y-scale should rise monotonically: {} -> {}",
                last_peak,
                frame.displayed_peak_bps
            );
            last_peak = frame.displayed_peak_bps;
            mid_slide = frame.x_slide;
        }
        assert!(
            mid_slide > 0.1 && mid_slide < 1.0,
            "slide should progress smoothly between 0 and 1, got {mid_slide}"
        );
        assert!(
            last_peak > 4_000 && last_peak < 20_000,
            "Y-scale should still be smoothly easing mid-transition, got {last_peak}"
        );

        // Advance well past slide & scale settle durations: must converge and stop animating (0fps).
        let mut settled_running = true;
        let mut final_peak = 0;
        for step in 1..=80 {
            let (frame, running) =
                state.sync_and_step(&s1, t1 + Duration::from_millis(320 + step * 35), false);
            settled_running = running;
            final_peak = frame.displayed_peak_bps;
            if !running {
                break;
            }
        }
        assert!(
            !settled_running,
            "chart must settle to 0fps idle after transition"
        );
        assert_eq!(final_peak, 20_000);

        // When reduced_motion / hidden snap is enabled, peak changes snap immediately with 0fps.
        let s2 = normalize_series(
            &[TrafficDataPoint {
                up_bps: 100,
                down_bps: 2_000,
            }],
            5,
        );
        let (snapped, snap_running) = state.sync_and_step(&s2, t1 + Duration::from_secs(5), true);
        assert!(!snap_running);
        assert_eq!(snapped.displayed_peak_bps, 2_000);
        assert_eq!(snapped.x_slide, 0.0);
    }
}
