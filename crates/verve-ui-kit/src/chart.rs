//! GPU-accelerated Canvas Wavy Activity Horizon traffic chart and smooth mini sparkline.

use std::sync::{Arc, LazyLock};

use gpui::{
    App, Bounds, Hsla, IntoElement, ParentElement, PathBuilder, Pixels, Point, RenderOnce, Styled,
    Window, canvas, div, linear_color_stop, linear_gradient, point, px,
};
use gpui_material::Text;
use gpui_material::theme::ColorRole;
use serde::{Deserialize, Serialize};

use crate::format::format_throughput_bps_shared;
use crate::theme::theme_tokens;

const MIN_SCALE_PEAK_BPS: u64 = 1024;
const CHART_VERTICAL_PADDING_PX: f32 = 8.0;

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

/// Full-width Material 3 Expressive Wavy Activity Horizon chart with smooth dual cubic curves,
/// vertical tonal area gradients, and zero heavy box borders.
#[derive(IntoElement)]
pub struct TrafficChart {
    source: TrafficSeriesSource,
    window: ChartWindow,
    height: Pixels,
    show_peak_label: bool,
    borderless: bool,
}

impl TrafficChart {
    /// Creates a traffic chart from a slice or vector of throughput samples.
    pub fn new(points: impl Into<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(TrafficSeriesSource::Owned(points.into()))
    }

    /// Creates a traffic chart from a shared slice without copying the underlying samples.
    pub fn from_shared(points: Arc<[TrafficDataPoint]>) -> Self {
        Self::with_source(TrafficSeriesSource::SharedSlice(points))
    }

    /// Creates a traffic chart from a shared `Vec` without copying the underlying samples.
    pub fn from_arc_vec(points: Arc<Vec<TrafficDataPoint>>) -> Self {
        Self::with_source(TrafficSeriesSource::SharedVec(points))
    }

    /// Creates a traffic chart directly from a borrowed slice for `window` without allocating
    /// an intermediate `Vec<TrafficDataPoint>`.
    ///
    /// Because the series is normalized immediately for `window`, subsequent calls to
    /// [`Self::window`] do not re-normalize it.
    pub fn from_slice(points: &[TrafficDataPoint], window: ChartWindow) -> Self {
        let series = normalize_series(points, window.sample_count());
        Self {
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
    pub fn from_iter_window<I>(points: I, window: ChartWindow) -> Self
    where
        I: IntoIterator<Item = TrafficDataPoint>,
        I::IntoIter: ExactSizeIterator + Clone,
    {
        let series = normalize_series_from_iter(points, window.sample_count());
        Self {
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
    pub fn from_normalized(series: impl Into<Arc<NormalizedTrafficSeries>>) -> Self {
        Self::with_source(TrafficSeriesSource::Normalized(series.into()))
    }

    fn with_source(source: TrafficSeriesSource) -> Self {
        Self {
            source,
            window: ChartWindow::OneMinute,
            height: px(124.0),
            show_peak_label: true,
            borderless: false,
        }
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
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tokens = theme_tokens(cx);
        let series = self.source.into_painted(self.window.sample_count());
        // Concept C borderless Wavy Activity Horizon suppresses the floating peak badge pill
        // and rests inside a serene `rounded(22px)` `surface_container_low` vessel.
        let peak_caption = (!self.borderless && self.show_peak_label)
            .then(|| format_throughput_bps_shared(series.as_ref().peak_bps));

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
                paint_traffic_canvas(
                    bounds,
                    series.as_ref(),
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

    let all_zero = series.down.iter().all(|&v| v <= f32::EPSILON)
        && series.up.iter().all(|&v| v <= f32::EPSILON);

    if style.serene_resting_horizon && all_zero {
        paint_smooth_series(
            &RESTING_HORIZON_UP,
            plot,
            style.up_color.opacity(0.65),
            style.fill_alpha * 0.55,
            style.up_stroke_width,
            window,
        );
        paint_smooth_series(
            &RESTING_HORIZON_DOWN,
            plot,
            style.down_color.opacity(0.42),
            style.fill_alpha * 0.65,
            style.down_stroke_width,
            window,
        );
        return;
    }

    if series.down.is_empty() || series.up.is_empty() {
        return;
    }

    // Paint secondary upload horizon behind primary download curve for clear figure-ground depth.
    paint_smooth_series(
        &series.up,
        plot,
        style.up_color,
        style.fill_alpha * 0.65,
        style.up_stroke_width,
        window,
    );
    paint_smooth_series(
        &series.down,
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

/// Computes clamped Catmull-Rom cubic Bezier control points for segment `(p1 -> p2)`
/// so curves flow organically like a waveform without overshooting `[top, bottom]`.
fn smooth_segment_controls(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    p3: (f32, f32),
    top: f32,
    bottom: f32,
) -> (Point<Pixels>, Point<Pixels>) {
    let tension = 6.0_f32;
    let c1x = p1.0 + (p2.0 - p0.0) / tension;
    let c1y = (p1.1 + (p2.1 - p0.1) / tension).clamp(top, bottom);
    let c2x = p2.0 - (p3.0 - p1.0) / tension;
    let c2y = (p2.1 - (p3.1 - p1.1) / tension).clamp(top, bottom);
    (point(px(c1x), px(c1y)), point(px(c2x), px(c2y)))
}

fn paint_smooth_series(
    values: &[f32],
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
    let denom = (count - 1) as f32;
    let coords: Vec<(f32, f32)> = values
        .iter()
        .enumerate()
        .map(|(index, &value)| {
            let x = plot.left + plot.width * (index as f32 / denom);
            let y = plot.bottom - value.clamp(0.0, 1.0) * plot.plot_height;
            (x, y)
        })
        .collect();

    if fill_alpha > 0.0 {
        let mut fill = PathBuilder::fill();
        fill.move_to(point(px(plot.left), px(plot.bottom)));
        fill.line_to(point(px(coords[0].0), px(coords[0].1)));
        for i in 0..count - 1 {
            let p0 = coords[i.saturating_sub(1)];
            let p1 = coords[i];
            let p2 = coords[i + 1];
            let p3 = coords[(i + 2).min(count - 1)];
            let (c1, c2) = smooth_segment_controls(p0, p1, p2, p3, plot.top, plot.bottom);
            fill.cubic_bezier_to(point(px(p2.0), px(p2.1)), c1, c2);
        }
        fill.line_to(point(px(plot.left + plot.width), px(plot.bottom)));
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
        let p0 = coords[i.saturating_sub(1)];
        let p1 = coords[i];
        let p2 = coords[i + 1];
        let p3 = coords[(i + 2).min(count - 1)];
        let (c1, c2) = smooth_segment_controls(p0, p1, p2, p3, plot.top, plot.bottom);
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
}
