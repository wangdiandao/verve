//! GPU-accelerated Canvas Wavy Activity Horizon traffic chart and smooth mini sparkline.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::panic::Location;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Weak};
use std::time::Instant;

use gpui::{
    App, Bounds, ElementId, Hsla, IntoElement, ParentElement, Path, PathBuilder, Pixels, Point,
    RenderOnce, Styled, Window, canvas, div, linear_color_stop, linear_gradient, point, px,
};
use gpui_material::Text;
use gpui_material::theme::ColorRole;
use serde::{Deserialize, Serialize};

use crate::format::format_throughput_bps_shared;
use crate::theme::with_theme_tokens;

const MIN_SCALE_PEAK_BPS: u64 = 1024;
const CHART_VERTICAL_PADDING_PX: f32 = 8.0;
const DEFAULT_SAMPLE_PERIOD_SECS: f64 = 1.0;
const MIN_SAMPLE_PERIOD_SECS: f64 = 0.5;
const MAX_SAMPLE_PERIOD_SECS: f64 = 2.0;
const MIN_MEASURED_INTERVAL_SECS: f64 = 0.4;
const MAX_MEASURED_INTERVAL_SECS: f64 = 2.5;
const SAMPLE_PERIOD_EMA_ALPHA: f64 = 0.2;
/// Small steady-state phase cushion (in slot units, ~180ms at 1 Hz) so normal sample-arrival
/// jitter never stalls the scrolling horizon before the next sample arrives.
const SCROLL_JITTER_CUSHION_SLOTS: f64 = 0.18;
const SCROLL_PHASE_GAIN: f64 = 0.75;
const SCROLL_MIN_RATE_FACTOR: f64 = 0.82;
const SCROLL_MAX_RATE_FACTOR: f64 = 2.25;
const SCROLL_SETTLE_EPSILON: f64 = 1e-4;
const MAX_PREV_HEADS: usize = 4;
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

    fn shared_arc(&self) -> Option<&Arc<NormalizedTrafficSeries>> {
        match self {
            Self::Owned(_) => None,
            Self::Shared(series) => Some(series),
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
        let borderless = self.borderless;
        let (
            is_dark,
            down_color,
            up_color,
            baseline_color,
            surface_container_low,
            surface_container_high,
        ) = with_theme_tokens(cx, |tokens| {
            let down = tokens.primary;
            let up = if borderless {
                tokens.secondary.opacity(0.55)
            } else {
                tokens.tertiary
            };
            let baseline = (!borderless).then(|| {
                tokens
                    .outline_variant
                    .opacity(if tokens.is_dark { 0.32 } else { 0.42 })
            });
            (
                tokens.is_dark,
                down,
                up,
                baseline,
                tokens.surface_container_low,
                tokens.surface_container_high,
            )
        });
        let series = self.source.into_painted(self.window.sample_count());
        let reduced_motion = cx.reduce_motion();
        let can_animate = !reduced_motion && window.is_visible() && window.is_window_active();
        let snap = !can_animate;

        let anim_state =
            window.use_keyed_state((self.id.clone(), "traffic-chart-anim"), cx, |_, _| {
                TrafficChartAnimState::default()
            });

        // Fast path: when already settled for identical input series, read cached smoothed frame
        // without mutating entity state, computing smoothing kernels, or allocating buffers.
        let fast_hit = {
            let state = anim_state.read(cx);
            if state.is_settled_for(series.as_ref(), series.shared_arc()) {
                state
                    .cached_frame
                    .as_ref()
                    .map(|frame| (Arc::clone(frame), Rc::clone(&state.paint_cache)))
            } else {
                None
            }
        };

        let (frame, paint_cache, running) = if let Some((frame, paint_cache)) = fast_hit {
            (frame, paint_cache, false)
        } else {
            let now = cx.background_executor().now();
            anim_state.update(cx, |state, _| {
                let (frame, running) =
                    state.sync_and_step_arc(series.as_ref(), series.shared_arc(), now, snap);
                (frame, Rc::clone(&state.paint_cache), running)
            })
        };
        if running && can_animate {
            window.request_animation_frame();
        }

        // Concept C borderless Wavy Activity Horizon suppresses the floating peak badge pill
        // and rests inside a serene `rounded(22px)` `surface_container_low` vessel.
        let peak_caption = (!borderless && self.show_peak_label)
            .then(|| format_throughput_bps_shared(frame.displayed_peak_bps));

        let fill_alpha = if borderless {
            if is_dark { 0.16 } else { 0.13 }
        } else if is_dark {
            0.24
        } else {
            0.20
        };

        let chart_canvas = canvas(
            |_, _, _| (),
            move |bounds, _, window, _cx| {
                paint_traffic_frame_cached(
                    bounds,
                    &frame,
                    TrafficCanvasStyle {
                        down_color,
                        up_color,
                        baseline_color,
                        down_stroke_width: px(2.4),
                        up_stroke_width: px(1.8),
                        fill_alpha,
                        serene_resting_horizon: borderless,
                    },
                    &mut paint_cache.borrow_mut(),
                    window,
                );
            },
        )
        .size_full();

        let mut root = div()
            .relative()
            .w_full()
            .h(self.height)
            .rounded(if borderless { px(22.0) } else { px(20.0) })
            .bg(surface_container_low)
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
                    .bg(surface_container_high.opacity(0.88))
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
        let (down_color, up_color) =
            with_theme_tokens(cx, |tokens| (tokens.primary, tokens.tertiary));
        let series = self.source.into_painted(self.window.sample_count());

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
    frame_id: u64,
    displayed_peak_bps: u64,
    all_zero: bool,
    /// Number of visible slots in the viewport.
    viewport_slots: usize,
    /// Horizontal slide offset in slot units (`0.0` = settled, `> 0.0` = continuous left scroll).
    x_slide: f32,
    up: Arc<[f32]>,
    down: Arc<[f32]>,
}

#[derive(Default)]
struct SplineScratch {
    coords: Vec<(f32, f32)>,
    secants: Vec<f32>,
    tangents: Vec<f32>,
    controls: Vec<(Point<Pixels>, Point<Pixels>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ChartPathCacheKey {
    origin_x_bits: u32,
    origin_y_bits: u32,
    width_bits: u32,
    height_bits: u32,
    frame_id: u64,
    serene_resting_horizon: bool,
    has_baseline: bool,
    has_fill: bool,
    down_stroke_bits: u32,
    up_stroke_bits: u32,
}

#[derive(Default)]
struct ChartPaintCache {
    scratch: SplineScratch,
    key: Option<ChartPathCacheKey>,
    baseline: Option<Path>,
    up_fill: Option<Path>,
    up_stroke: Option<Path>,
    down_fill: Option<Path>,
    down_stroke: Option<Path>,
    #[cfg(test)]
    path_rebuilds: usize,
}

struct TrafficChartAnimState {
    last_down_bps: Vec<f64>,
    last_up_bps: Vec<f64>,
    scratch_down_bps: Vec<f64>,
    scratch_up_bps: Vec<f64>,
    scratch_raw_up: Vec<f32>,
    scratch_raw_down: Vec<f32>,
    /// Shifted-out leading `(down_bps, up_bps)` points retained while scrolling left so phase
    /// transitions across sample arrivals and off-screen trimming stay strictly continuous.
    prev_heads: VecDeque<(f64, f64)>,
    target_peak_bps: f64,
    displayed_peak_bps: f64,
    /// Pending horizontal scroll distance in slot units (`0.0` = settled).
    remaining_slots: f64,
    /// EMA-estimated arrival interval between consecutive single-step samples (seconds).
    sample_period_secs: f64,
    last_sample_at: Option<Instant>,
    last_tick_at: Option<Instant>,
    settled: bool,
    /// Incremented whenever the underlying sample arrays change.
    data_gen: u64,
    /// Monotonic identifier for each newly produced [`TrafficAnimFrame`].
    next_frame_id: u64,
    /// Cached smoothed series for `(smoothed_data_gen, smoothed_head_count, smoothed_scale_bits)`.
    smoothed_data_gen: u64,
    smoothed_head_count: usize,
    smoothed_scale_bits: u64,
    smoothed_all_zero: bool,
    smoothed_up: Arc<[f32]>,
    smoothed_down: Arc<[f32]>,
    /// Weak reference to the last shared [`NormalizedTrafficSeries`] for ABA-safe O(1) fast path.
    last_series_weak: Weak<NormalizedTrafficSeries>,
    cached_frame: Option<Arc<TrafficAnimFrame>>,
    paint_cache: Rc<RefCell<ChartPaintCache>>,
}

impl Default for TrafficChartAnimState {
    fn default() -> Self {
        Self {
            last_down_bps: Vec::new(),
            last_up_bps: Vec::new(),
            scratch_down_bps: Vec::new(),
            scratch_up_bps: Vec::new(),
            scratch_raw_up: Vec::new(),
            scratch_raw_down: Vec::new(),
            prev_heads: VecDeque::new(),
            target_peak_bps: 0.0,
            displayed_peak_bps: 0.0,
            remaining_slots: 0.0,
            sample_period_secs: DEFAULT_SAMPLE_PERIOD_SECS,
            last_sample_at: None,
            last_tick_at: None,
            settled: false,
            data_gen: 0,
            next_frame_id: 0,
            smoothed_data_gen: 0,
            smoothed_head_count: 0,
            smoothed_scale_bits: 0,
            smoothed_all_zero: false,
            smoothed_up: Arc::from([]),
            smoothed_down: Arc::from([]),
            last_series_weak: Weak::new(),
            cached_frame: None,
            paint_cache: Rc::new(RefCell::new(ChartPaintCache::default())),
        }
    }
}

#[inline]
fn sanitize_unit(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn series_matches_normalized(last_bps: &[f64], normalized: &[f32], peak: f64, eps: f64) -> bool {
    last_bps.len() == normalized.len()
        && last_bps
            .iter()
            .zip(normalized.iter())
            .all(|(&prev, &norm)| (prev - f64::from(sanitize_unit(norm)) * peak).abs() <= eps)
}

impl TrafficChartAnimState {
    /// Returns `true` when already settled on the exact same input series, allowing callers to
    /// reuse [`Self::cached_frame`] from a pure `read(cx)` fast path with zero allocations.
    fn is_settled_for(
        &self,
        series: &NormalizedTrafficSeries,
        shared_arc: Option<&Arc<NormalizedTrafficSeries>>,
    ) -> bool {
        if !self.settled || self.cached_frame.is_none() {
            return false;
        }
        if let Some(arc) = shared_arc
            && self.last_series_weak.strong_count() > 0
            && std::ptr::eq(self.last_series_weak.as_ptr(), Arc::as_ptr(arc))
        {
            return true;
        }
        self.matches_series(series)
    }

    fn matches_series(&self, series: &NormalizedTrafficSeries) -> bool {
        if self.last_down_bps.is_empty() && series.down.is_empty() {
            return true;
        }
        if self.last_down_bps.len() != series.down.len()
            || self.last_up_bps.len() != series.up.len()
        {
            return false;
        }
        let target_peak = series.peak_bps.max(MIN_SCALE_PEAK_BPS) as f64;
        let eps = (target_peak.max(self.target_peak_bps) * 1e-4).max(2.0);
        (self.target_peak_bps - target_peak).abs() <= eps
            && series_matches_normalized(&self.last_down_bps, &series.down, target_peak, eps)
            && series_matches_normalized(&self.last_up_bps, &series.up, target_peak, eps)
    }

    #[cfg(test)]
    fn sync_and_step(
        &mut self,
        series: &NormalizedTrafficSeries,
        now: Instant,
        snap: bool,
    ) -> (TrafficAnimFrame, bool) {
        let (frame, running) = self.sync_and_step_arc(series, None, now, snap);
        ((*frame).clone(), running)
    }

    fn sync_and_step_arc(
        &mut self,
        series: &NormalizedTrafficSeries,
        shared_arc: Option<&Arc<NormalizedTrafficSeries>>,
        now: Instant,
        snap: bool,
    ) -> (Arc<TrafficAnimFrame>, bool) {
        let target_peak = series.peak_bps.max(MIN_SCALE_PEAK_BPS) as f64;

        // First mount or empty series: initialize directly into reusable buffers without extra
        // temporary Vec allocations.
        if self.last_down_bps.is_empty() || series.down.is_empty() {
            fill_scaled_bps(&mut self.last_down_bps, &series.down, target_peak);
            fill_scaled_bps(&mut self.last_up_bps, &series.up, target_peak);
            self.prev_heads.clear();
            self.target_peak_bps = target_peak;
            self.displayed_peak_bps = target_peak;
            self.remaining_slots = 0.0;
            self.sample_period_secs = DEFAULT_SAMPLE_PERIOD_SECS;
            self.last_sample_at = None;
            self.last_tick_at = None;
            self.settled = true;
            self.data_gen = self.data_gen.wrapping_add(1).max(1);
            self.record_shared_series(shared_arc);
            let frame = self.build_and_cache_frame();
            return (frame, false);
        }

        let unchanged = self.matches_series(series);
        if unchanged && self.settled {
            self.record_shared_series(shared_arc);
            if let Some(frame) = &self.cached_frame {
                return (Arc::clone(frame), false);
            }
            let frame = self.build_and_cache_frame();
            return (frame, false);
        }

        if !unchanged {
            let eps = (target_peak.max(self.target_peak_bps) * 1e-4).max(2.0);
            if snap {
                fill_scaled_bps(&mut self.last_down_bps, &series.down, target_peak);
                fill_scaled_bps(&mut self.last_up_bps, &series.up, target_peak);
                self.prev_heads.clear();
                self.target_peak_bps = target_peak;
                self.displayed_peak_bps = target_peak;
                self.remaining_slots = 0.0;
                self.last_sample_at = None;
                self.last_tick_at = None;
                self.settled = true;
                self.data_gen = self.data_gen.wrapping_add(1).max(1);
                self.record_shared_series(shared_arc);
                let frame = self.build_and_cache_frame();
                return (frame, false);
            }

            fill_scaled_bps(&mut self.scratch_down_bps, &series.down, target_peak);
            fill_scaled_bps(&mut self.scratch_up_bps, &series.up, target_peak);

            let is_single_step_shift = self.scratch_down_bps.len() == self.last_down_bps.len()
                && self.scratch_down_bps.len() >= 2
                && self.scratch_up_bps.len() == self.last_up_bps.len()
                && series_approx_eq(
                    &self.last_down_bps[1..],
                    &self.scratch_down_bps[..self.scratch_down_bps.len() - 1],
                    eps,
                )
                && series_approx_eq(
                    &self.last_up_bps[1..],
                    &self.scratch_up_bps[..self.scratch_up_bps.len() - 1],
                    eps,
                );

            if is_single_step_shift {
                if let Some(prev_at) = self.last_sample_at {
                    let interval = now.saturating_duration_since(prev_at).as_secs_f64();
                    if (MIN_MEASURED_INTERVAL_SECS..=MAX_MEASURED_INTERVAL_SECS).contains(&interval)
                    {
                        self.sample_period_secs = (self.sample_period_secs
                            * (1.0 - SAMPLE_PERIOD_EMA_ALPHA)
                            + interval * SAMPLE_PERIOD_EMA_ALPHA)
                            .clamp(MIN_SAMPLE_PERIOD_SECS, MAX_SAMPLE_PERIOD_SECS);
                    } else if interval > MAX_MEASURED_INTERVAL_SECS {
                        self.sample_period_secs = DEFAULT_SAMPLE_PERIOD_SECS;
                    }
                }
                self.last_sample_at = Some(now);
                self.prev_heads
                    .push_back((self.last_down_bps[0], self.last_up_bps[0]));
                self.remaining_slots += 1.0;
                while self.prev_heads.len() > MAX_PREV_HEADS {
                    self.prev_heads.pop_front();
                }
                self.remaining_slots = self.remaining_slots.min(self.prev_heads.len() as f64);
            } else {
                self.prev_heads.clear();
                self.remaining_slots = 0.0;
                self.last_sample_at = None;
            }

            std::mem::swap(&mut self.last_down_bps, &mut self.scratch_down_bps);
            std::mem::swap(&mut self.last_up_bps, &mut self.scratch_up_bps);
            self.target_peak_bps = target_peak;
            self.settled = false;
            self.data_gen = self.data_gen.wrapping_add(1).max(1);
            if self.last_tick_at.is_none() {
                self.last_tick_at = Some(now);
            }
        }
        self.record_shared_series(shared_arc);

        if snap {
            self.displayed_peak_bps = self.target_peak_bps;
            self.prev_heads.clear();
            self.remaining_slots = 0.0;
            self.last_sample_at = None;
            self.last_tick_at = None;
            self.settled = true;
            let frame = self.build_and_cache_frame();
            return (frame, false);
        }

        let dt = self.last_tick_at.map_or(0.0, |prev| {
            now.saturating_duration_since(prev)
                .as_secs_f64()
                .clamp(0.0, 0.05)
        });
        self.last_tick_at = Some(now);

        if dt > 0.0 && self.remaining_slots > 0.0 {
            // Phase-locked constant-velocity conveyor scroll: target a tiny jitter cushion
            // (`SCROLL_JITTER_CUSHION_SLOTS`) ahead of zero so nominal 1 Hz ticks glide
            // continuously without per-second braking or pauses, while gently nudging velocity
            // to absorb early/late arrivals and settling cleanly to 0fps when updates stop.
            let period = self
                .sample_period_secs
                .clamp(MIN_SAMPLE_PERIOD_SECS, MAX_SAMPLE_PERIOD_SECS);
            let elapsed = self
                .last_sample_at
                .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
            let ideal_remaining = ((1.0 + SCROLL_JITTER_CUSHION_SLOTS) - elapsed / period).max(0.0);
            let phase_error = self.remaining_slots - ideal_remaining;
            let rate_factor = (1.0 + SCROLL_PHASE_GAIN * phase_error)
                .clamp(SCROLL_MIN_RATE_FACTOR, SCROLL_MAX_RATE_FACTOR);
            let step = (dt / period) * rate_factor;
            self.remaining_slots = (self.remaining_slots - step).max(0.0);

            // Drop head points once they are >= 2 slots past the left edge so their removal
            // never perturbs the 3-tap smoothing neighborhood of any visible point.
            while self.prev_heads.len() > 2
                && self.remaining_slots <= (self.prev_heads.len() - 2) as f64
            {
                self.prev_heads.pop_front();
            }

            if self.remaining_slots <= SCROLL_SETTLE_EPSILON {
                self.remaining_slots = 0.0;
                self.prev_heads.clear();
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

        let running = self.remaining_slots > 0.0 || self.displayed_peak_bps != self.target_peak_bps;
        self.settled = !running;
        if self.settled {
            self.last_tick_at = None;
        }
        let frame = self.build_and_cache_frame();
        (frame, running)
    }

    fn record_shared_series(&mut self, shared_arc: Option<&Arc<NormalizedTrafficSeries>>) {
        match shared_arc {
            Some(arc) => self.last_series_weak = Arc::downgrade(arc),
            None => self.last_series_weak = Weak::new(),
        }
    }

    fn build_and_cache_frame(&mut self) -> Arc<TrafficAnimFrame> {
        let scale = self.displayed_peak_bps.max(MIN_SCALE_PEAK_BPS as f64);
        let scale_bits = scale.to_bits();
        let viewport_slots = self.last_down_bps.len();
        let head_count = if self.remaining_slots > 0.0 && viewport_slots >= 2 {
            self.prev_heads.len()
        } else {
            0
        };
        let x_slide = if head_count > 0 {
            ((head_count as f64) - self.remaining_slots).max(0.0) as f32
        } else {
            0.0
        };

        // Smoothed sample arrays depend only on `(data_gen, head_count, scale)`, not on `x_slide`.
        // Reusing them during steady-scale 60fps slides eliminates per-frame smoothing & Vec allocs.
        if self.smoothed_data_gen != self.data_gen
            || self.smoothed_head_count != head_count
            || self.smoothed_scale_bits != scale_bits
        {
            self.scratch_raw_up.clear();
            self.scratch_raw_down.clear();
            if head_count > 0 {
                self.scratch_raw_up.reserve(viewport_slots + head_count);
                self.scratch_raw_down.reserve(viewport_slots + head_count);
                for &(down_bps, up_bps) in &self.prev_heads {
                    self.scratch_raw_down
                        .push((down_bps / scale).clamp(0.0, 1.0) as f32);
                    self.scratch_raw_up
                        .push((up_bps / scale).clamp(0.0, 1.0) as f32);
                }
            }
            self.scratch_raw_up.extend(
                self.last_up_bps
                    .iter()
                    .map(|&v| (v / scale).clamp(0.0, 1.0) as f32),
            );
            self.scratch_raw_down.extend(
                self.last_down_bps
                    .iter()
                    .map(|&v| (v / scale).clamp(0.0, 1.0) as f32),
            );

            let all_zero = self.scratch_raw_down.iter().all(|&v| v <= f32::EPSILON)
                && self.scratch_raw_up.iter().all(|&v| v <= f32::EPSILON);

            self.smoothed_up = if all_zero {
                Arc::from(self.scratch_raw_up.as_slice())
            } else {
                Arc::from(smooth_series_values(&self.scratch_raw_up))
            };
            self.smoothed_down = if all_zero {
                Arc::from(self.scratch_raw_down.as_slice())
            } else {
                Arc::from(smooth_series_values(&self.scratch_raw_down))
            };
            self.smoothed_all_zero = all_zero;
            self.smoothed_data_gen = self.data_gen;
            self.smoothed_head_count = head_count;
            self.smoothed_scale_bits = scale_bits;
        }

        let displayed_peak_bps = (scale.round() as u64).max(MIN_SCALE_PEAK_BPS);
        if let Some(prev) = &self.cached_frame
            && prev.displayed_peak_bps == displayed_peak_bps
            && prev.all_zero == self.smoothed_all_zero
            && prev.viewport_slots == viewport_slots
            && prev.x_slide.to_bits() == x_slide.to_bits()
            && Arc::ptr_eq(&prev.up, &self.smoothed_up)
            && Arc::ptr_eq(&prev.down, &self.smoothed_down)
        {
            return Arc::clone(prev);
        }

        self.next_frame_id = self.next_frame_id.wrapping_add(1).max(1);
        let frame = Arc::new(TrafficAnimFrame {
            frame_id: self.next_frame_id,
            displayed_peak_bps,
            all_zero: self.smoothed_all_zero,
            viewport_slots,
            x_slide,
            up: Arc::clone(&self.smoothed_up),
            down: Arc::clone(&self.smoothed_down),
        });
        self.cached_frame = Some(Arc::clone(&frame));
        frame
    }
}

fn fill_scaled_bps(out: &mut Vec<f64>, normalized: &[f32], peak: f64) {
    out.clear();
    out.reserve(normalized.len());
    out.extend(
        normalized
            .iter()
            .map(|&v| f64::from(sanitize_unit(v)) * peak),
    );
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

thread_local! {
    static SPARKLINE_SCRATCH: RefCell<SplineScratch> = RefCell::new(SplineScratch::default());
}

fn paint_traffic_canvas(
    bounds: Bounds<Pixels>,
    series: &NormalizedTrafficSeries,
    style: TrafficCanvasStyle,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !width.is_finite() || !height.is_finite() || width <= 1.0 || height <= 1.0 {
        return;
    }

    let plot = compute_plot_rect(bounds, width, height);
    if let Some(baseline_color) = style.baseline_color
        && let Some(path) = build_baseline_path(plot)
    {
        window.paint_path(path, baseline_color);
    }

    if series.down.is_empty() || series.up.is_empty() {
        return;
    }

    let all_zero = series.down.iter().all(|&v| v <= f32::EPSILON)
        && series.up.iter().all(|&v| v <= f32::EPSILON);
    let (smoothed_up, smoothed_down);
    let (up_slice, down_slice): (&[f32], &[f32]) = if all_zero {
        (&series.up, &series.down)
    } else {
        smoothed_up = smooth_series_values(&series.up);
        smoothed_down = smooth_series_values(&series.down);
        (&smoothed_up, &smoothed_down)
    };

    SPARKLINE_SCRATCH.with(|cell| {
        let mut scratch = cell.borrow_mut();
        let (up_fill, up_stroke) = build_smooth_series_paths(
            up_slice,
            series.down.len(),
            0.0,
            plot,
            style.fill_alpha > 0.0,
            style.up_stroke_width,
            &mut scratch,
        );
        paint_series_paths(
            up_fill.as_ref(),
            up_stroke.as_ref(),
            style.up_color,
            style.fill_alpha * 0.65,
            window,
        );

        let (down_fill, down_stroke) = build_smooth_series_paths(
            down_slice,
            series.down.len(),
            0.0,
            plot,
            style.fill_alpha > 0.0,
            style.down_stroke_width,
            &mut scratch,
        );
        paint_series_paths(
            down_fill.as_ref(),
            down_stroke.as_ref(),
            style.down_color,
            style.fill_alpha,
            window,
        );
    });
}

fn compute_plot_rect(bounds: Bounds<Pixels>, width: f32, height: f32) -> PlotRect {
    let pad_y = CHART_VERTICAL_PADDING_PX.min(height * 0.2);
    let plot_height = (height - pad_y * 2.0).max(1.0);
    let left = f32::from(bounds.origin.x);
    let top = f32::from(bounds.origin.y) + pad_y;
    let bottom = f32::from(bounds.origin.y) + height - pad_y;
    PlotRect {
        left,
        width,
        top,
        bottom,
        plot_height,
    }
}

fn build_baseline_path(plot: PlotRect) -> Option<Path> {
    let mut baseline = PathBuilder::stroke(px(1.0));
    baseline.move_to(point(px(plot.left), px(plot.bottom)));
    baseline.line_to(point(px(plot.left + plot.width), px(plot.bottom)));
    baseline.build().ok()
}

fn paint_series_paths(
    fill_path: Option<&Path>,
    stroke_path: Option<&Path>,
    color: Hsla,
    fill_alpha: f32,
    window: &mut Window,
) {
    if fill_alpha > 0.0
        && let Some(path) = fill_path
    {
        window.paint_path(
            path.clone(),
            linear_gradient(
                180.0,
                linear_color_stop(color.opacity(fill_alpha), 0.0),
                linear_color_stop(color.opacity(0.0), 1.0),
            ),
        );
    }
    if let Some(path) = stroke_path {
        window.paint_path(path.clone(), color);
    }
}

fn paint_traffic_frame_cached(
    bounds: Bounds<Pixels>,
    frame: &TrafficAnimFrame,
    style: TrafficCanvasStyle,
    cache: &mut ChartPaintCache,
    window: &mut Window,
) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !width.is_finite() || !height.is_finite() || width <= 1.0 || height <= 1.0 {
        return;
    }

    let resting_horizon = style.serene_resting_horizon && frame.all_zero;
    let key = ChartPathCacheKey {
        origin_x_bits: f32::from(bounds.origin.x).to_bits(),
        origin_y_bits: f32::from(bounds.origin.y).to_bits(),
        width_bits: width.to_bits(),
        height_bits: height.to_bits(),
        frame_id: if resting_horizon { 0 } else { frame.frame_id },
        serene_resting_horizon: resting_horizon,
        has_baseline: style.baseline_color.is_some(),
        has_fill: style.fill_alpha > 0.0,
        down_stroke_bits: f32::from(style.down_stroke_width).to_bits(),
        up_stroke_bits: f32::from(style.up_stroke_width).to_bits(),
    };

    if cache.key != Some(key) {
        let plot = compute_plot_rect(bounds, width, height);
        cache.baseline = if key.has_baseline {
            build_baseline_path(plot)
        } else {
            None
        };

        if resting_horizon {
            let (up_fill, up_stroke) = build_smooth_series_paths(
                &RESTING_HORIZON_UP,
                RESTING_HORIZON_UP.len(),
                0.0,
                plot,
                key.has_fill,
                style.up_stroke_width,
                &mut cache.scratch,
            );
            let (down_fill, down_stroke) = build_smooth_series_paths(
                &RESTING_HORIZON_DOWN,
                RESTING_HORIZON_DOWN.len(),
                0.0,
                plot,
                key.has_fill,
                style.down_stroke_width,
                &mut cache.scratch,
            );
            cache.up_fill = up_fill;
            cache.up_stroke = up_stroke;
            cache.down_fill = down_fill;
            cache.down_stroke = down_stroke;
        } else if frame.down.is_empty() || frame.up.is_empty() {
            cache.up_fill = None;
            cache.up_stroke = None;
            cache.down_fill = None;
            cache.down_stroke = None;
        } else {
            let (up_fill, up_stroke) = build_smooth_series_paths(
                &frame.up,
                frame.viewport_slots,
                frame.x_slide,
                plot,
                key.has_fill,
                style.up_stroke_width,
                &mut cache.scratch,
            );
            let (down_fill, down_stroke) = build_smooth_series_paths(
                &frame.down,
                frame.viewport_slots,
                frame.x_slide,
                plot,
                key.has_fill,
                style.down_stroke_width,
                &mut cache.scratch,
            );
            cache.up_fill = up_fill;
            cache.up_stroke = up_stroke;
            cache.down_fill = down_fill;
            cache.down_stroke = down_stroke;
        }
        cache.key = Some(key);
        #[cfg(test)]
        {
            cache.path_rebuilds += 1;
        }
    }

    // Subtle Editorial Sanctuary horizon baseline (no noisy grid cage).
    if let (Some(baseline_color), Some(path)) = (style.baseline_color, cache.baseline.as_ref()) {
        window.paint_path(path.clone(), baseline_color);
    }

    if resting_horizon {
        paint_series_paths(
            cache.up_fill.as_ref(),
            cache.up_stroke.as_ref(),
            style.up_color.opacity(0.65),
            style.fill_alpha * 0.55,
            window,
        );
        paint_series_paths(
            cache.down_fill.as_ref(),
            cache.down_stroke.as_ref(),
            style.down_color.opacity(0.42),
            style.fill_alpha * 0.65,
            window,
        );
        return;
    }

    // Paint secondary upload horizon behind primary download curve for clear figure-ground depth.
    paint_series_paths(
        cache.up_fill.as_ref(),
        cache.up_stroke.as_ref(),
        style.up_color,
        style.fill_alpha * 0.65,
        window,
    );
    paint_series_paths(
        cache.down_fill.as_ref(),
        cache.down_stroke.as_ref(),
        style.down_color,
        style.fill_alpha,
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

/// Computes Fritsch-Carlson monotone cubic Hermite Bezier control points for `coords` into
/// reusable `scratch` buffers (`secants`, `tangents`, `controls`), avoiding per-frame allocations.
///
/// Guarantees `C1` continuity, horizontal tangents at every local peak, valley, and baseline
/// touchdown, and zero overshoot/undershoot outside `[min(y_i, y_{i+1}), max(y_i, y_{i+1})]`.
fn fill_monotone_cubic_controls(
    coords: &[(f32, f32)],
    top: f32,
    bottom: f32,
    secants: &mut Vec<f32>,
    tangents: &mut Vec<f32>,
    controls: &mut Vec<(Point<Pixels>, Point<Pixels>)>,
) {
    secants.clear();
    tangents.clear();
    controls.clear();

    let n = coords.len();
    if n < 2 {
        return;
    }

    secants.reserve(n - 1);
    for i in 0..n - 1 {
        let dx = coords[i + 1].0 - coords[i].0;
        let dy = coords[i + 1].1 - coords[i].1;
        secants.push(if dx.abs() > 1e-6 { dy / dx } else { 0.0 });
    }

    tangents.resize(n, 0.0_f32);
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

    controls.reserve(n - 1);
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
}

#[cfg(test)]
fn monotone_cubic_controls(
    coords: &[(f32, f32)],
    top: f32,
    bottom: f32,
) -> Vec<(Point<Pixels>, Point<Pixels>)> {
    let mut scratch = SplineScratch::default();
    fill_monotone_cubic_controls(
        coords,
        top,
        bottom,
        &mut scratch.secants,
        &mut scratch.tangents,
        &mut scratch.controls,
    );
    scratch.controls
}

fn build_smooth_series_paths(
    values: &[f32],
    viewport_slots: usize,
    x_slide: f32,
    plot: PlotRect,
    build_fill: bool,
    stroke_width: Pixels,
    scratch: &mut SplineScratch,
) -> (Option<Path>, Option<Path>) {
    if values.is_empty() {
        return (None, None);
    }

    if values.len() == 1 {
        let y = plot.bottom - sanitize_unit(values[0]) * plot.plot_height;
        let p0 = point(px(plot.left), px(y));
        let p1 = point(px(plot.left + plot.width), px(y));

        let fill_path = if build_fill {
            let mut fill = PathBuilder::fill();
            fill.move_to(point(p0.x, px(plot.bottom)));
            fill.line_to(p0);
            fill.line_to(p1);
            fill.line_to(point(p1.x, px(plot.bottom)));
            fill.close();
            fill.build().ok()
        } else {
            None
        };

        let mut stroke = PathBuilder::stroke(stroke_width);
        stroke.move_to(p0);
        stroke.line_to(p1);
        return (fill_path, stroke.build().ok());
    }

    let count = values.len();
    let slots = viewport_slots.max(2);
    let dx = plot.width / (slots - 1) as f32;
    scratch.coords.clear();
    scratch.coords.reserve(count);
    for (index, &value) in values.iter().enumerate() {
        let x = plot.left + (index as f32 - x_slide) * dx;
        let y = plot.bottom - sanitize_unit(value) * plot.plot_height;
        scratch.coords.push((x, y));
    }
    fill_monotone_cubic_controls(
        &scratch.coords,
        plot.top,
        plot.bottom,
        &mut scratch.secants,
        &mut scratch.tangents,
        &mut scratch.controls,
    );

    let fill_path = if build_fill {
        let mut fill = PathBuilder::fill();
        fill.move_to(point(px(scratch.coords[0].0), px(plot.bottom)));
        fill.line_to(point(px(scratch.coords[0].0), px(scratch.coords[0].1)));
        for i in 0..count - 1 {
            let p2 = scratch.coords[i + 1];
            let (c1, c2) = scratch.controls[i];
            fill.cubic_bezier_to(point(px(p2.0), px(p2.1)), c1, c2);
        }
        fill.line_to(point(px(scratch.coords[count - 1].0), px(plot.bottom)));
        fill.close();
        fill.build().ok()
    } else {
        None
    };

    let mut stroke = PathBuilder::stroke(stroke_width);
    stroke.move_to(point(px(scratch.coords[0].0), px(scratch.coords[0].1)));
    for i in 0..count - 1 {
        let p2 = scratch.coords[i + 1];
        let (c1, c2) = scratch.controls[i];
        stroke.cubic_bezier_to(point(px(p2.0), px(p2.1)), c1, c2);
    }
    (fill_path, stroke.build().ok())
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

    #[test]
    fn anim_state_reuses_cached_frames_smoothed_buffers_and_sanitizes_non_finite() {
        use std::time::Duration;

        let t0 = Instant::now();
        let mut state = TrafficChartAnimState::default();
        let s0 = Arc::new(normalize_series(
            &[
                TrafficDataPoint {
                    up_bps: 1_000,
                    down_bps: 10_000,
                },
                TrafficDataPoint {
                    up_bps: 2_000,
                    down_bps: 10_000,
                },
                TrafficDataPoint {
                    up_bps: 1_500,
                    down_bps: 10_000,
                },
            ],
            5,
        ));
        let (f0, running0) = state.sync_and_step_arc(&s0, Some(&s0), t0, false);
        assert!(!running0);
        assert!(state.is_settled_for(&s0, Some(&s0)));
        // Repeated identical series reuses the exact cached Arc<TrafficAnimFrame>.
        let (f0_again, running_again) =
            state.sync_and_step_arc(&s0, Some(&s0), t0 + Duration::from_millis(16), false);
        assert!(!running_again);
        assert!(Arc::ptr_eq(&f0, &f0_again));

        // 1-step shift with identical peak reuses smoothed Arc<[f32]> buffers across slide frames.
        let s1 = Arc::new(normalize_series(
            &[
                TrafficDataPoint {
                    up_bps: 1_000,
                    down_bps: 10_000,
                },
                TrafficDataPoint {
                    up_bps: 2_000,
                    down_bps: 10_000,
                },
                TrafficDataPoint {
                    up_bps: 1_500,
                    down_bps: 10_000,
                },
                TrafficDataPoint {
                    up_bps: 2_500,
                    down_bps: 8_000,
                },
            ],
            5,
        ));
        let t1 = t0 + Duration::from_secs(1);
        let (slide_a, run_a) = state.sync_and_step_arc(&s1, Some(&s1), t1, false);
        assert!(run_a);
        let (slide_b, run_b) =
            state.sync_and_step_arc(&s1, Some(&s1), t1 + Duration::from_millis(32), false);
        assert!(run_b);
        assert!(
            Arc::ptr_eq(&slide_a.down, &slide_b.down) && Arc::ptr_eq(&slide_a.up, &slide_b.up),
            "steady-peak slide frames must reuse cached smoothed Arc<[f32]> buffers"
        );

        // Non-finite samples sanitize cleanly to 0.0 and settle without looping.
        let dirty = NormalizedTrafficSeries {
            peak_bps: 4_096,
            sample_count: 3,
            up: vec![f32::NAN, 0.25, f32::INFINITY],
            down: vec![f32::NEG_INFINITY, 0.5, f32::NAN],
        };
        let (clean, dirty_running) =
            state.sync_and_step_arc(&dirty, None, t1 + Duration::from_secs(2), true);
        assert!(!dirty_running);
        assert!(clean.up.iter().all(|v| v.is_finite()));
        assert!(clean.down.iter().all(|v| v.is_finite()));
        assert!(
            state.is_settled_for(&dirty, None),
            "non-finite samples must not defeat settled idle detection"
        );
    }

    #[test]
    fn continuous_scroll_maintains_constant_velocity_across_jittered_1hz_ticks() {
        use std::time::Duration;

        let t0 = Instant::now();
        let mut state = TrafficChartAnimState::default();
        let capacity = 20_usize;

        // Seed history with a distinctive peak near the right edge so we can track its
        // exact on-screen slot coordinate `(peak_idx_in_frame - frame.x_slide)` across
        // consecutive 1 Hz updates with realistic +/-80ms arrival jitter.
        let mut history = vec![
            TrafficDataPoint {
                up_bps: 500,
                down_bps: 1_000,
            };
            capacity
        ];
        let mut peak_slot_in_last = capacity - 2;
        history[peak_slot_in_last] = TrafficDataPoint {
            up_bps: 5_000,
            down_bps: 50_000,
        };

        let s0 = normalize_series(&history, capacity);
        let (_, running0) = state.sync_and_step(&s0, t0, false);
        assert!(!running0);

        // Arrival schedule over 6 ticks: nominal, 80ms late, 80ms early, nominal, 90ms late, 70ms early.
        let tick_intervals_ms = [1000_u64, 1080, 920, 1000, 1090, 930];
        let mut arrival_times_ms = Vec::with_capacity(tick_intervals_ms.len());
        let mut acc = 0_u64;
        for &interval in &tick_intervals_ms {
            acc += interval;
            arrival_times_ms.push(acc);
        }

        let mut current_series = s0;
        let mut next_tick_idx = 0_usize;
        let mut prev_peak_x: Option<f32> = None;
        let mut min_velocity = f32::INFINITY;
        let mut max_velocity = 0.0_f32;
        let mut sample_frames = 0_usize;
        let frame_step_ms = 20_u64; // 50 Hz simulation
        let end_ms = acc + 400;

        let mut now_ms = arrival_times_ms[0];
        while now_ms <= end_ms {
            while next_tick_idx < arrival_times_ms.len()
                && now_ms >= arrival_times_ms[next_tick_idx]
            {
                history.push(TrafficDataPoint {
                    up_bps: 500,
                    down_bps: 1_000 + (next_tick_idx as u64 + 1) * 50,
                });
                peak_slot_in_last -= 1;
                current_series = normalize_series(&history, capacity);
                next_tick_idx += 1;
            }

            let now = t0 + Duration::from_millis(now_ms);
            let (frame, running) = state.sync_and_step(&current_series, now, false);
            assert!(
                running,
                "continuous 1 Hz stream must never stall mid-stream (t={now_ms}ms)"
            );
            assert!(
                state.prev_heads.len() <= MAX_PREV_HEADS,
                "head history must remain bounded"
            );

            let head_count = frame.down.len() - frame.viewport_slots;
            let peak_x = (head_count + peak_slot_in_last) as f32 - frame.x_slide;
            if let Some(prev_x) = prev_peak_x {
                let delta = prev_x - peak_x;
                let velocity = delta / (frame_step_ms as f32 / 1000.0);
                assert!(
                    delta > 0.0,
                    "tracked peak must move strictly left without stalling or reversing at t={now_ms}ms: {prev_x} -> {peak_x}"
                );
                min_velocity = min_velocity.min(velocity);
                max_velocity = max_velocity.max(velocity);
                sample_frames += 1;
            }
            prev_peak_x = Some(peak_x);
            now_ms += frame_step_ms;
        }

        assert!(sample_frames > 250);
        assert!(
            min_velocity >= 0.80 && max_velocity <= 1.25,
            "continuous scroll velocity should stay close to 1.0 slot/s across jitter (got [{min_velocity:.3}, {max_velocity:.3}])"
        );

        // Once updates stop, the remaining backlog must drain smoothly and settle to 0fps idle.
        let mut settled = false;
        for _ in 0..80 {
            now_ms += frame_step_ms;
            let (_, running) =
                state.sync_and_step(&current_series, t0 + Duration::from_millis(now_ms), false);
            if !running {
                settled = true;
                break;
            }
        }
        assert!(
            settled,
            "continuous scroll must settle to 0fps once stream stops"
        );
        assert!(state.prev_heads.is_empty());
        assert_eq!(state.remaining_slots, 0.0);
    }

    #[gpui::test]
    fn chart_paint_cache_reuses_paths_for_identical_frame_and_bounds(
        cx: &mut gpui::TestAppContext,
    ) {
        use gpui::{AppContext, Context, Render};

        cx.update(|cx| {
            let light = crate::theme::build_material_theme(
                crate::theme::AppearanceMode::Light,
                Some(crate::theme::DEFAULT_SEED_ARGB),
                false,
            );
            crate::theme::init_ui_kit(light, cx);
            cx.set_reduce_motion(true);
        });

        let series = normalize_series(
            &[
                TrafficDataPoint {
                    up_bps: 2_048,
                    down_bps: 16_384,
                },
                TrafficDataPoint {
                    up_bps: 4_096,
                    down_bps: 32_768,
                },
            ],
            5,
        );
        let mut anim = TrafficChartAnimState::default();
        let (frame, _) = anim.sync_and_step_arc(&series, None, Instant::now(), true);
        let cache = Rc::new(RefCell::new(ChartPaintCache::default()));

        struct PaintCacheHarness {
            frame: Arc<TrafficAnimFrame>,
            cache: Rc<RefCell<ChartPaintCache>>,
            width_px: f32,
        }

        impl Render for PaintCacheHarness {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                let frame = Arc::clone(&self.frame);
                let cache = Rc::clone(&self.cache);
                div().w(px(self.width_px)).h(px(100.0)).child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            paint_traffic_frame_cached(
                                bounds,
                                &frame,
                                TrafficCanvasStyle {
                                    down_color: gpui::black(),
                                    up_color: gpui::black(),
                                    baseline_color: None,
                                    down_stroke_width: px(2.4),
                                    up_stroke_width: px(1.8),
                                    fill_alpha: 0.2,
                                    serene_resting_horizon: false,
                                },
                                &mut cache.borrow_mut(),
                                window,
                            );
                        },
                    )
                    .size_full(),
                )
            }
        }

        let cache_probe = Rc::clone(&cache);
        let window = cx.add_window(|_, _| PaintCacheHarness {
            frame,
            cache,
            width_px: 400.0,
        });

        // Frame 1 builds paths once.
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("first draw must succeed");
        assert_eq!(cache_probe.borrow().path_rebuilds, 1);

        // Frame 2 with identical bounds & frame reuses cached Arc-backed Paths (0 rebuilds).
        cx.update_window(window.into(), |_, window, cx| {
            window.refresh();
            let _ = window.draw(cx);
        })
        .expect("second draw must succeed");
        assert_eq!(cache_probe.borrow().path_rebuilds, 1);

        // Resizing bounds invalidates the cache and rebuilds once.
        window
            .update(cx, |view, window, _| {
                view.width_px = 480.0;
                window.refresh();
            })
            .expect("resize update must succeed");
        cx.update_window(window.into(), |_, window, cx| {
            let _ = window.draw(cx);
        })
        .expect("resized draw must succeed");
        assert_eq!(cache_probe.borrow().path_rebuilds, 2);
    }
}
