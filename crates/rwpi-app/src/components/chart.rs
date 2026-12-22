//! Time-series charts drawn on a canvas. Time runs right to left from the newest
//! sample at a fixed time per pixel, so a wider chart shows more history.

use crate::i18n as tr;
use std::{cell::Cell, rc::Rc, time::Duration};

use gpui::{
    canvas, fill, point, px, rems, rgb, size, App, Bounds, Canvas, ContentMask, PathBuilder,
    Pixels, Point, TextAlign, TextRun, Window,
};

use crate::theme;

/// One sample of a stacked chart: how long before the newest sample it was taken,
/// and its band values from the bottom up.
pub struct StackedPoint<const N: usize> {
    pub age: Duration,
    pub values: [u64; N],
}

/// Where a chart was last painted, to map the mouse to a time.
#[derive(Clone, Default)]
pub struct ChartBounds(Rc<Cell<Option<Bounds<Pixels>>>>);

impl ChartBounds {
    /// How long before the right edge (the newest sample) `position` is, at
    /// `per_px` per pixel; `None` outside the chart or before it was painted.
    pub fn age_at(&self, position: Point<Pixels>, per_px: Duration) -> Option<Duration> {
        let bounds = self.0.get()?;
        if !bounds.contains(&position) {
            return None;
        }
        Some(per_px.mul_f32(f32::from(bounds.right() - position.x).max(0.)))
    }

    pub fn width(&self) -> Option<Pixels> {
        self.0.get().map(|b| b.size.width)
    }

    /// Where the chart was painted, in window coordinates.
    pub fn bounds(&self) -> Option<Bounds<Pixels>> {
        self.0.get()
    }
}

/// Horizontal grid lines divide the height into this many parts (lines at 0, ¼, …, 1).
pub const GRID_DIVISIONS: u32 = 4;

/// Stacked area chart with the newest sample at the right edge, `per_px` of time
/// per pixel and `max` at the top. A band without a colour is left unfilled; an
/// outline around each run shows where samples exist. Each run is drawn on its own,
/// so time between runs stays empty. The caller sizes the element.
pub fn stacked_area<const N: usize>(
    runs: Vec<Vec<StackedPoint<N>>>,
    colors: [Option<u32>; N],
    max: u64,
    per_px: Duration,
    painted: ChartBounds,
) -> Canvas<()> {
    stacked(runs, colors, max, move |_| per_px, painted)
}

/// Use the same time scale for painting and hit testing a resizable detail chart.
pub fn span_per_px(span: Duration, width: Pixels) -> Duration {
    span.div_f32(f32::from(width).max(1.))
}

/// Fit a chosen duration to a resizable detail panel.
pub fn stacked_span<const N: usize>(
    runs: Rc<[Vec<StackedPoint<N>>]>,
    colors: [Option<u32>; N],
    max: u64,
    span: Duration,
    painted: ChartBounds,
) -> Canvas<()> {
    stacked(
        runs,
        colors,
        max,
        move |width| span_per_px(span, width),
        painted,
    )
}

fn stacked<const N: usize>(
    runs: impl AsRef<[Vec<StackedPoint<N>>]> + 'static,
    colors: [Option<u32>; N],
    max: u64,
    scale: impl Fn(Pixels) -> Duration + 'static,
    painted: ChartBounds,
) -> Canvas<()> {
    canvas(
        move |bounds, _, _| painted.0.set(Some(bounds)),
        move |bounds, (), window, _| {
            grid(bounds, window);
            let per_px = scale(bounds.size.width);
            let shown = per_px.mul_f32(f32::from(bounds.size.width));
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for run in runs.as_ref() {
                    // From the last sample left of the edge, so the run reaches it.
                    let Some(first) = run.iter().position(|p| p.age <= shown) else {
                        continue;
                    };
                    let run = &run[first.saturating_sub(1)..];
                    if run.len() >= 2 {
                        paint_run(run, &colors, max, per_px, bounds, window);
                    }
                }
            });
        },
    )
}

/// One sample of a line: how long before the newest sample it was taken, and its
/// value as a share of the chart's height (0 bottom, 1 top).
pub struct LinePoint {
    pub age: Duration,
    pub value: f32,
}

/// A dashed horizontal line at `value` (share of the height), labelled at its
/// left end.
pub struct Reference {
    pub value: f32,
    pub label: String,
}

/// Dashed reference lines with their labels, for the background of a chart of
/// the same size: the caller places it under the chart, whose bands then cover
/// lines and labels alike.
pub fn reference_lines(references: Vec<Reference>) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let y = |value: f32| bounds.bottom() - bounds.size.height * value.clamp(0., 1.);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for reference in &references {
                    let at = y(reference.value).min(bounds.bottom() - px(1.));
                    let mut line = PathBuilder::stroke(px(1.)).dash_array(&[px(4.), px(3.)]);
                    line.move_to(point(bounds.left(), at));
                    line.line_to(point(bounds.right(), at));
                    if let Ok(path) = line.build() {
                        window.paint_path(path, rgb(theme::text_muted()));
                    }
                    paint_reference_label(&reference.label, at, bounds, window, cx);
                }
            });
        },
    )
}

/// A line to draw over a chart of the same size and scale: `runs` as a 2 px line
/// in `color`, ringed with `surface`, the colour behind the chart, so it stays
/// visible over filled bands. Each run is drawn on its own, as in
/// [`stacked_area`]. The caller places it over the chart.
pub fn line_overlay(
    runs: Vec<Vec<LinePoint>>,
    color: u32,
    surface: u32,
    per_px: Duration,
) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let shown = per_px.mul_f32(f32::from(bounds.size.width));
            let per_px = per_px.as_secs_f32().max(f32::EPSILON);
            let y = |value: f32| bounds.bottom() - bounds.size.height * value.clamp(0., 1.);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for run in &runs {
                    let Some(first) = run.iter().position(|p| p.age <= shown) else {
                        continue;
                    };
                    let run = &run[first.saturating_sub(1)..];
                    if run.len() < 2 {
                        continue;
                    }
                    for (width, color) in [(4., surface), (2., color)] {
                        let mut line = PathBuilder::stroke(px(width));
                        for (i, p) in run.iter().enumerate() {
                            let at = point(
                                bounds.right() - px(p.age.as_secs_f32() / per_px),
                                y(p.value),
                            );
                            if i == 0 {
                                line.move_to(at);
                            } else {
                                line.line_to(at);
                            }
                        }
                        if let Ok(path) = line.build() {
                            window.paint_path(path, rgb(color));
                        }
                    }
                }
            });
        },
    )
}

/// `text` at the left edge just above the line at `y` (below it when there is no
/// room above).
fn paint_reference_label(
    text: &str,
    y: Pixels,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let line = shape_small(text, window);
    let height = px(16.);
    let top = if y - height >= bounds.top() {
        y - height
    } else {
        y + px(1.)
    };
    if let Err(err) = line.paint(
        point(bounds.left() + px(4.), top),
        height,
        TextAlign::Left,
        None,
        window,
        cx,
    ) {
        tracing::warn!("painting a chart label failed: {err:#}");
    }
}

/// `text` shaped in small muted type.
fn shape_small(text: &str, window: &mut Window) -> gpui::ShapedLine {
    let run = TextRun {
        len: text.len(),
        font: window.text_style().font(),
        color: rgb(theme::text_muted()).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let font_size = rems(0.75).to_pixels(window.rem_size());
    window
        .text_system()
        .shape_line(text.to_owned().into(), font_size, &[run], None)
}

/// The chart's time axis: how long ago its left edge is, and "now" at the right.
/// Drawn at paint time, when the chart's width is known; give it the chart's width.
pub fn time_axis(per_px: Duration) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let shown = per_px.mul_f32(f32::from(bounds.size.width));
            paint_label(&format_ago(shown), TextAlign::Left, bounds, window, cx);
            paint_label(tr::now(), TextAlign::Right, bounds, window, cx);
        },
    )
}

/// "45 s ago", "14 min ago", "2 h ago".
fn format_ago(d: Duration) -> String {
    let s = d.as_secs();
    if s < 120 {
        tr::seconds_ago(s)
    } else if s < 2 * 3600 {
        tr::minutes_ago(s / 60)
    } else {
        tr::hours_ago(s / 3600)
    }
}

/// Small muted text at the left or right end of `bounds`, vertically centred.
fn paint_label(
    text: &str,
    align: TextAlign,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let line = shape_small(text, window);
    let x = match align {
        TextAlign::Right => bounds.right() - line.width(),
        _ => bounds.left(),
    };
    // A line as tall as the bounds centres the text vertically.
    if let Err(err) = line.paint(
        point(x, bounds.top()),
        bounds.size.height,
        TextAlign::Left,
        None,
        window,
        cx,
    ) {
        tracing::warn!("painting a chart label failed: {err:#}");
    }
}

/// Lines at the bottom, the top and every division between; the bottom one is
/// moved up a pixel to stay inside the bounds.
fn grid(bounds: Bounds<Pixels>, window: &mut Window) {
    for i in 0..=GRID_DIVISIONS {
        let y = (bounds.bottom() - bounds.size.height * (i as f32 / GRID_DIVISIONS as f32))
            .min(bounds.bottom() - px(1.));
        window.paint_quad(fill(
            Bounds::new(point(bounds.left(), y), size(bounds.size.width, px(1.))),
            rgb(theme::border()),
        ));
    }
}

fn paint_run<const N: usize>(
    run: &[StackedPoint<N>],
    colors: &[Option<u32>; N],
    max: u64,
    per_px: Duration,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) {
    let per_px = per_px.as_secs_f32().max(f32::EPSILON);
    let max = max.max(1) as f32;
    let x = |p: &StackedPoint<N>| bounds.right() - px(p.age.as_secs_f32() / per_px);
    let y = |v: u64| bounds.bottom() - bounds.size.height * (v as f32 / max).min(1.);

    let mut lower = vec![0u64; run.len()];
    for (band, color) in colors.iter().enumerate() {
        let upper: Vec<u64> = run
            .iter()
            .zip(&lower)
            .map(|(p, low)| low + p.values[band])
            .collect();
        // Along the top of the band, then back along its bottom.
        let mut path = PathBuilder::fill();
        path.move_to(point(x(&run[0]), y(upper[0])));
        for (p, &v) in run.iter().zip(&upper).skip(1) {
            path.line_to(point(x(p), y(v)));
        }
        for (p, &v) in run.iter().zip(&lower).rev() {
            path.line_to(point(x(p), y(v)));
        }
        path.close();
        if let (Some(color), Ok(path)) = (color, path.build()) {
            window.paint_path(path, rgb(*color));
        }
        lower = upper;
    }

    // Up the first sample, along the top of the stack, down the last one.
    let (first, last) = (&run[0], &run[run.len() - 1]);
    let mut outline = PathBuilder::stroke(px(1.));
    outline.move_to(point(x(first), bounds.bottom()));
    for (p, &v) in run.iter().zip(&lower) {
        outline.line_to(point(x(p), y(v)));
    }
    outline.line_to(point(x(last), bounds.bottom()));
    if let Ok(path) = outline.build() {
        window.paint_path(path, rgb(theme::text_muted()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_uses_the_painted_width_of_the_history_window() {
        let chart = ChartBounds::default();
        let span = Duration::from_secs(900);
        for width in [300., 600.] {
            chart.0.set(Some(Bounds::new(
                point(px(100.), px(20.)),
                size(px(width), px(66.)),
            )));
            let scale = span_per_px(span, chart.width().unwrap());
            let at = |x| chart.age_at(point(px(x), px(50.)), scale);
            assert_eq!(at(100. + width * 0.75), Some(span / 4));
            assert_eq!(at(99.), None);
        }
    }

    #[test]
    fn formats_how_long_ago() {
        let s = Duration::from_secs;
        assert_eq!(format_ago(s(45)), "45 s ago");
        assert_eq!(format_ago(s(119)), "119 s ago");
        assert_eq!(format_ago(s(865)), "14 min ago");
        assert_eq!(format_ago(s(3 * 3600)), "3 h ago");
    }
}
