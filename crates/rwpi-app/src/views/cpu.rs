//! CPU view: utilization and speed over time, each logical processor (grouped by
//! socket), and each processor's layout and caches.

use crate::i18n as tr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    anchored, deferred, div, point, prelude::*, px, rgb, Anchor, AnyElement, Context, Div,
    ElementId, Entity, FontWeight, MouseMoveEvent, Pixels, Point, SharedString, Window,
};
use rwpi_data::collectors::{cpu::cpu_info, power};
use rwpi_data::model::cpu::{
    format_count, format_mhz, format_uptime, speed_scale, CpuHistory, CpuInfo, CpuSample,
    CpuUsePoint, Load, MaxSpeed,
};
use rwpi_data::model::memory::format_bytes;

use crate::{
    components::{
        chart::{
            line_overlay, reference_lines, stacked_area, time_axis, ChartBounds, LinePoint,
            Reference, StackedPoint, GRID_DIVISIONS,
        },
        grow_only::{grow_only, Align},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    provider::{worker::Demand, CpuData, DataProvider, Schedule},
    settings::{Settings, UpdateSpeed},
    theme,
};

/// Time per pixel of the charts: the fastest update speed, so the scale stays the
/// same whatever speed is set.
pub(super) const CHART_PER_PX: Duration = UpdateSpeed::FASTEST;
pub(super) const CHART_HEIGHT: f32 = 140.;
/// Height of a chart's header line: title, and the legend if it fits beside it.
pub(super) const HEADER_HEIGHT: f32 = 20.;
/// Width of the y-axis labels ("100%").
const Y_LABEL_WIDTH: f32 = 36.;
/// A logical processor's tile, and the height of its chart.
pub(super) const TILE_WIDTH: f32 = 176.;
pub(super) const TILE_CHART_HEIGHT: f32 = 44.;
/// Space between a tile's chart and its hover tooltip, below it.
const TILE_TOOLTIP_GAP: f32 = 6.;
/// Charts take integers: loads are drawn in hundredths of a percent.
const SCALE: f32 = 100.;
const CHART_MAX: u64 = 100 * SCALE as u64;
/// Width of an entry in the processor details.
pub(super) const DETAIL_WIDTH: f32 = 340.;

const USER_COLOR: u32 = theme::SERIES[0];
const KERNEL_COLOR: u32 = theme::SERIES[1];
const SPEED_COLOR: u32 = theme::SERIES[2];

pub struct CpuView {
    /// `None` if the layout could not be read; the rest of the view still works.
    info: Option<CpuInfo>,
    data: Entity<CpuData>,
    /// Full samples, while the view is shown; the charts' loads are sampled anyway.
    samples: Option<Demand>,
    scroll: ScrollState,
    /// Where the utilization chart was painted, to map the mouse to a sample.
    chart_bounds: ChartBounds,
    /// Where each logical processor's chart was painted.
    tile_bounds: Vec<ChartBounds>,
    /// The chart under the mouse, and the mouse. The sample under it is looked up
    /// on every render: new samples shift the chart under a still mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

/// One of the view's charts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chart {
    Total,
    /// A logical processor's, by its position in the sample.
    Processor(usize),
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<CpuHistory>,
    sample: Arc<CpuSample>,
    /// Sampling interval of the charts.
    interval: Duration,
    speeds: Speeds,
}

/// The speeds the utilization chart is drawn against. Speed is shown as a share
/// of `scale` on the chart's one percentage axis, with base and maximum marked,
/// rather than on a second axis.
#[derive(Clone, Copy)]
struct Speeds {
    base: Option<f64>,
    max: Option<MaxSpeed>,
    /// The speed at the top of the chart.
    scale: Option<f64>,
}

impl Speeds {
    fn new(info: Option<&CpuInfo>, sample: &CpuSample, fastest_seen: Option<f64>) -> Self {
        let max = MaxSpeed::new(info.and_then(|i| i.max_mhz), fastest_seen);
        Self {
            base: sample.base_mhz,
            max,
            scale: speed_scale(sample.base_mhz, max, fastest_seen),
        }
    }

    /// `mhz` as a share of the chart's height.
    fn fraction(&self, mhz: f64) -> Option<f32> {
        self.scale.map(|scale| (mhz / scale) as f32)
    }

    fn references(&self) -> Vec<Reference> {
        let max = self.max.map(|max| {
            let label = match max {
                MaxSpeed::Rated(mhz) => tr::max(format_mhz(mhz)),
                MaxSpeed::Seen(mhz) => tr::highest_seen(format_mhz(mhz)),
            };
            (max.mhz(), label)
        });
        let base = self.base.map(|mhz| (mhz, tr::base(format_mhz(mhz))));
        [max, base]
            .into_iter()
            .flatten()
            .filter_map(|(mhz, label)| {
                Some(Reference {
                    value: self.fraction(mhz)?,
                    label,
                })
            })
            .collect()
    }
}

impl CpuView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let info = cpu_info()
            .inspect_err(|e| tracing::warn!("processor information unavailable: {e:#}"))
            .ok();
        let data = DataProvider::global(cx).cpu.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Settings>(|view, cx| {
            if let Some(samples) = &view.samples {
                samples.set_schedule(Schedule::Every(
                    cx.global::<Settings>().cpu_update.interval(),
                ));
            }
        })
        .detach();
        Self {
            info,
            data,
            samples: None,
            scroll: ScrollState::default(),
            chart_bounds: ChartBounds::default(),
            tile_bounds: Vec::new(),
            hover: None,
        }
    }

    /// Full samples only while the view is shown; on showing it, one at once, so
    /// the figures are not left at the last sample from before it was hidden.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.samples.is_some() {
            return;
        }
        self.samples = active.then(|| {
            let every = Schedule::Every(cx.global::<Settings>().cpu_update.interval());
            self.data.read(cx).demand_samples(every)
        });
    }

    fn bounds(&self, chart: Chart) -> Option<&ChartBounds> {
        match chart {
            Chart::Total => Some(&self.chart_bounds),
            Chart::Processor(i) => self.tile_bounds.get(i),
        }
    }

    /// The hovered chart and the sample under the mouse; `None` off the charts or
    /// in a gap.
    fn hovered(&self, history: &CpuHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds(chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    /// The sample hovered in `chart`.
    fn hovered_point<'a>(&self, chart: Chart, history: &'a CpuHistory) -> Option<&'a CpuUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(
    element: gpui::Stateful<Div>,
    chart: Chart,
    cx: &mut Context<CpuView>,
) -> gpui::Stateful<Div> {
    element
        .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
            let history = view.data.read(cx).history();
            let before = view.hovered(&history);
            view.hover = Some((chart, event.position));
            if view.hovered(&history) != before {
                cx.notify();
            }
        }))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            // Leaving one chart may be reported after entering the next.
            if !*hovered && view.hover.is_some_and(|(c, _)| c == chart) {
                view.hover = None;
                cx.notify();
            }
        }))
}

/// A vertical line marking the hovered sample, `from_right` pixels from the
/// chart's right edge.
pub(super) fn marker(from_right: f32) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .right(px(from_right))
        .w(px(1.))
        .bg(rgb(theme::text()))
}

/// How far `p` is drawn from the right edge of a chart ending at `latest`.
fn from_right(p: &CpuUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The frame of a hover tooltip: the time of the sample taken `at` over `entries`.
pub(super) fn tooltip_box(at: Instant, title: Option<String>, entries: Vec<Div>) -> Div {
    let time = power::local_time().earlier_by(Instant::now().saturating_duration_since(at));
    let heading = match title {
        Some(title) => format!("{title} · {}", time.with_millis()),
        None => time.with_millis(),
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::panel()))
        .child(
            div()
                .text_xs()
                .whitespace_nowrap()
                .text_color(rgb(theme::text_muted()))
                .child(heading),
        )
        .children(entries)
}

impl crate::views::MinSize for CpuView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for CpuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = data.sample().map(|sample| Frame {
            history: data.history(),
            speeds: Speeds::new(self.info.as_ref(), &sample, data.fastest_mhz()),
            sample,
            interval: data.interval(),
        });
        let content = match &frame {
            Some(frame) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(utilization_panel(self, frame, cx))
                .child(processors_panel(self, frame, cx))
                .children(
                    self.info
                        .as_ref()
                        .map(|info| details_panel(info, &frame.sample, frame.speeds)),
                )
                .into_any_element(),
            None => div()
                .text_color(rgb(theme::text_muted()))
                .child(tr::collecting_processor_data())
                .into_any_element(),
        };
        scroll_y(
            "cpu-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

fn percent(value: f32) -> String {
    format!("{value:.0}%")
}

/// Kinds of grow-only boxes around live figures, part of their ids, so a key
/// figure and a legend entry with the same label keep apart.
const STAT_VALUE: usize = 0;
const LEGEND_VALUE: usize = 1;

/// A key figure: small label over a large value. The value's width only grows, so
/// the figures after it stay in place as it changes.
pub(super) fn stat(label: &'static str, value: String) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_0p5()
        .child(muted(label))
        .child(grow_only(
            ElementId::named_usize(label, STAT_VALUE),
            Align::Start,
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .whitespace_nowrap()
                .child(value),
        ))
}

/// The current key figures.
fn stats(s: &CpuSample) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat(tr::utilization(), percent(s.total.usage)))
        .children(s.mhz.map(|mhz| stat(tr::speed(), format_mhz(mhz))))
        .child(stat(tr::processes(), format_count(s.processes.into())))
        .child(stat(tr::threads(), format_count(s.threads.into())))
        .child(stat(tr::handles(), format_count(s.handles.into())))
        .child(stat(tr::up_time(), format_uptime(s.uptime)))
}

/// Bands of the utilization charts, bottom up: label, colour and value.
fn bands(load: Load) -> [(&'static str, u32, f32); 2] {
    [
        (tr::kernel(), KERNEL_COLOR, load.kernel),
        (tr::user(), USER_COLOR, load.user()),
    ]
}

/// Chart values of a load, bottom up.
fn chart_values(load: Load) -> [u64; 2] {
    bands(load).map(|(_, _, value)| (value * SCALE).round() as u64)
}

const COLORS: [Option<u32>; 2] = [Some(KERNEL_COLOR), Some(USER_COLOR)];

/// A series' swatch, label and value, aligned on the text's baseline.
pub(super) fn legend_entry(label: &'static str, key: Option<Div>, value: String) -> Div {
    div()
        .flex()
        .items_baseline()
        .gap_2()
        .whitespace_nowrap()
        .text_xs()
        .children(key.map(|key| key.self_center()))
        .child(div().text_color(rgb(theme::text_muted())).child(label))
        .child(legend_value(label, value))
}

/// A legend entry's value, right-aligned in a box whose width only grows, so the
/// legend does not move left and right with every reading. Keyed by its label.
pub(super) fn legend_value(label: &'static str, value: String) -> impl IntoElement {
    grow_only(
        ElementId::named_usize(label, LEGEND_VALUE),
        Align::End,
        div().font_weight(FontWeight::SEMIBOLD).child(value),
    )
}

/// The key of a line series: a short stroke of its colour.
pub(super) fn line_swatch(color: u32) -> Div {
    div().w(px(12.)).h(px(2.)).flex_none().bg(rgb(color))
}

/// The legend entries of a chart point: user and kernel as in the chart, then the
/// speed; with `total`, the total load first.
fn point_entries(load: Load, mhz: Option<f64>, total: bool) -> Vec<Div> {
    let [kernel, user] = bands(load);
    let mut entries = Vec::new();
    if total {
        entries.push(legend_entry(tr::total(), None, percent(load.usage)));
    }
    entries.push(legend_entry(user.0, Some(swatch(user.1)), percent(user.2)));
    entries.push(legend_entry(
        kernel.0,
        Some(swatch(kernel.1)),
        percent(kernel.2),
    ));
    entries.extend(
        mhz.map(|mhz| legend_entry(tr::speed(), Some(line_swatch(SPEED_COLOR)), format_mhz(mhz))),
    );
    entries
}

/// A speed line's runs: the history's points with a speed, ending no more than
/// `span` before the newest sample (`None`: all of them), as shares of the chart's
/// height; `mhz` picks the speed.
fn speed_runs(
    history: &CpuHistory,
    speeds: Speeds,
    span: Option<Duration>,
    mhz: impl Fn(&CpuUsePoint) -> Option<f64>,
) -> Vec<Vec<LinePoint>> {
    let Some(latest) = history.points().last().map(|p| p.at) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        // A point without a speed breaks the line as a gap does.
        let mut line = Vec::new();
        for p in run {
            let age = latest.saturating_duration_since(p.at);
            if span.is_some_and(|span| age > span) {
                continue;
            }
            match mhz(p).and_then(|mhz| speeds.fraction(mhz)) {
                Some(value) => line.push(LinePoint { age, value }),
                None if !line.is_empty() => runs.push(std::mem::take(&mut line)),
                None => {}
            }
        }
        if !line.is_empty() {
            runs.push(line);
        }
    }
    runs
}

/// Stacked points of the history's runs, ending no more than `span` before the
/// newest sample (`None`: all of them), with `load` picking the values.
fn chart_runs(
    history: &CpuHistory,
    span: Option<Duration>,
    load: impl Fn(&CpuUsePoint) -> Load,
) -> Vec<Vec<StackedPoint<2>>> {
    let Some(latest) = history.points().last().map(|p| p.at) else {
        return Vec::new();
    };
    history
        .runs()
        .map(|run| {
            run.iter()
                .map(|p| (latest.saturating_duration_since(p.at), p))
                .filter(|(age, _)| span.is_none_or(|span| *age <= span))
                .map(|(age, p)| StackedPoint {
                    age,
                    values: chart_values(load(p)),
                })
                .collect::<Vec<_>>()
        })
        .filter(|run| !run.is_empty())
        .collect()
}

/// The key figures, and total utilization over the last minutes, kernel and user
/// stacked, with the average speed as a line against the base and maximum speed.
/// Hovering shows the values of the nearest sample.
fn utilization_panel(view: &CpuView, frame: &Frame, cx: &mut Context<CpuView>) -> Div {
    let points = frame.history.points();
    let Some(latest) = points.last() else {
        return panel()
            .child(heading(tr::utilization()))
            .child(stats(&frame.sample));
    };

    // One label per grid line, centred on it.
    let label_height = 16.;
    let y_labels = div()
        .flex_none()
        .relative()
        .w(px(Y_LABEL_WIDTH))
        .h(px(CHART_HEIGHT))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .children((0..=GRID_DIVISIONS).map(|i| {
            let fraction = i as f32 / GRID_DIVISIONS as f32;
            div()
                .absolute()
                .right_0()
                .top(px(CHART_HEIGHT * (1. - fraction) - label_height / 2.))
                .line_height(px(label_height))
                .whitespace_nowrap()
                .child(percent(fraction * 100.))
        }));

    let hovered = view.hovered_point(Chart::Total, &frame.history);
    let runs = chart_runs(&frame.history, None, |p| p.total);
    let chart = div()
        .id("cpu-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, Chart::Total, cx)
        // Base and max speed in the background, the speed line on top.
        .child(
            reference_lines(frame.speeds.references())
                .absolute()
                .inset_0(),
        )
        .child(
            stacked_area(
                runs,
                COLORS,
                CHART_MAX,
                CHART_PER_PX,
                view.chart_bounds.clone(),
            )
            .size_full(),
        )
        .child(
            line_overlay(
                speed_runs(&frame.history, frame.speeds, None, |p| p.mhz),
                SPEED_COLOR,
                theme::panel(),
                CHART_PER_PX,
            )
            .absolute()
            .inset_0(),
        )
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, latest.at);
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                from_right,
                view.chart_bounds.width(),
            ))
        });

    panel()
        // The legend repeats figures shown elsewhere, so in a narrow window it is
        // dropped rather than wrapped: it wraps to a second line, which is clipped.
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_6()
                .h(px(HEADER_HEIGHT))
                .line_height(px(HEADER_HEIGHT))
                .overflow_hidden()
                .child(div().flex_1().child(heading(tr::utilization())))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(point_entries(latest.total, latest.mhz, false)),
                ),
        )
        .child(stats(&frame.sample))
        .child(
            div().flex().gap_2().child(y_labels).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(chart)
                    .child(time_axis(CHART_PER_PX).w_full().h(px(16.))),
            ),
        )
}

/// Values of the hovered sample, beside its marker `from_right` pixels from the
/// chart's right edge: on the left, unless the chart is known to have more room on
/// the right.
fn chart_tooltip(p: &CpuUsePoint, from_right: f32, chart_width: Option<Pixels>) -> Div {
    let tooltip = tooltip_box(p.at, None, point_entries(p.total, p.mhz, true))
        .absolute()
        .top_1();
    match chart_width.map(f32::from) {
        Some(width) if from_right > width / 2. => tooltip.left(px(width - from_right)).ml_2(),
        _ => tooltip.right(px(from_right)).mr_2(),
    }
}

/// One small chart per logical processor, in Task Manager's order, grouped by
/// socket when there are several. Hovering a chart shows that processor's values
/// at the nearest sample.
fn processors_panel(view: &mut CpuView, frame: &Frame, cx: &mut Context<CpuView>) -> Div {
    let sample = &frame.sample;
    view.tile_bounds
        .resize_with(sample.processors.len(), ChartBounds::default);
    let info = view.info.as_ref();
    let classes = info.map(CpuInfo::core_classes).unwrap_or_default();
    // Enough history to fill a tile's chart, which is narrower than the tile.
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + frame.interval;
    let latest = frame.history.points().last().map(|p| p.at);
    let sockets = info.map_or(0, |info| info.sockets.len());
    let mut groups: Vec<Vec<Div>> = (0..sockets.max(1)).map(|_| Vec::new()).collect();
    for (i, p) in sample.processors.iter().enumerate() {
        let core = info.and_then(|info| info.core_of(p.id));
        let class = core.and_then(|(_, core)| {
            classes
                .iter()
                .find(|c| c.efficiency_class == core.efficiency_class)
        });
        let runs = chart_runs(&frame.history, Some(span), |point| {
            point.processors.get(i).map(|p| p.load).unwrap_or_default()
        });
        let label = match core {
            Some((index, core)) if core.logical.len() > 1 => {
                let thread = core.logical.iter().position(|id| *id == p.id).unwrap_or(0);
                tr::core_thread(index, thread)
            }
            Some((index, _)) => tr::core_index(index),
            None => format!("CPU {i}"),
        };
        let mut details = vec![tr::processor_group(i, p.id.group, p.id.number)];
        if let Some((index, _)) = core {
            details.push(match class {
                Some(class) => tr::core_kind(index, class.label),
                None => tr::core_index(index),
            });
        }
        details.push(tr::user_kernel(
            percent(p.load.user()),
            percent(p.load.kernel),
        ));

        let bounds = view.tile_bounds[i].clone();
        let hovered = view
            .hovered_point(Chart::Processor(i), &frame.history)
            .zip(latest);
        let chart = div()
            .id(("cpu-tile-chart", i))
            .relative()
            .w_full()
            .h(px(TILE_CHART_HEIGHT))
            .child(stacked_area(runs, COLORS, CHART_MAX, CHART_PER_PX, bounds.clone()).size_full())
            // On the utilization chart's speed scale, so tiles compare with it and
            // with each other; base and max are marked only there.
            .child(
                line_overlay(
                    speed_runs(&frame.history, frame.speeds, Some(span), |point| {
                        point.processors.get(i)?.mhz.map(f64::from)
                    }),
                    SPEED_COLOR,
                    theme::chrome(),
                    CHART_PER_PX,
                )
                .absolute()
                .inset_0(),
            );
        let chart = track_hover(chart, Chart::Processor(i), cx).when_some(
            hovered,
            |chart, (point, latest)| {
                let from_right = from_right(point, latest);
                let processor = point.processors.get(i).copied().unwrap_or_default();
                let entries = point_entries(processor.load, processor.mhz.map(f64::from), true);
                chart.child(marker(from_right)).children(tile_tooltip(
                    tooltip_box(point.at, Some(label.clone()), entries),
                    &bounds,
                    from_right,
                ))
            },
        );
        let tile = processor_tile(
            i,
            label,
            p.load,
            p.mhz,
            class.map(|c| c.tag),
            chart,
            details.join("\n"),
        );
        // `groups` has one group per socket, and at least one.
        let last = groups.len() - 1;
        let socket = info.and_then(|info| info.socket_of(p.id)).unwrap_or(0);
        groups[socket.min(last)].push(tile);
    }
    let several = groups.len() > 1;
    panel()
        .child(heading(tr::logical_processors_cores()))
        .children(groups.into_iter().enumerate().map(|(socket, tiles)| {
            let name = info
                .and_then(|info| info.sockets.get(socket))
                .and_then(|s| s.name.clone());
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(several, |group| {
                    group.child(socket_label(socket, name.as_deref()))
                })
                .when(socket > 0, separated)
                .child(div().flex().flex_wrap().gap_2().children(tiles))
        }))
}

/// A tile chart's hover tooltip, centred under the marker `from_right` pixels from
/// the chart's right edge. Deferred, so it draws over the neighbouring tiles, and
/// kept inside the window; `None` until the chart has been painted.
pub(super) fn tile_tooltip(
    content: Div,
    bounds: &ChartBounds,
    from_right: f32,
) -> Option<AnyElement> {
    let painted = bounds.bounds()?;
    let at = point(
        painted.right() - px(from_right),
        painted.bottom() + px(TILE_TOOLTIP_GAP),
    );
    Some(
        deferred(
            anchored()
                .position(at)
                .anchor(Anchor::TopCenter)
                .snap_to_window_with_margin(px(8.))
                .child(content),
        )
        .with_priority(1)
        .into_any_element(),
    )
}

/// "Socket 1 · Intel(R) Xeon(R) …".
fn socket_label(index: usize, name: Option<&str>) -> Div {
    let text = match name {
        Some(name) => tr::socket_index_name(index, name),
        None => tr::socket_index(index),
    };
    muted(text)
}

/// A horizontal line above a group, setting it apart from the one before.
pub(super) fn separated(group: Div) -> Div {
    group.pt_3().border_t_1().border_color(rgb(theme::border()))
}

/// A logical processor's tile: label and load, `chart`, core class and speed.
/// `details` is the tooltip of the label and footer rows; the chart has its own.
fn processor_tile(
    index: usize,
    label: String,
    load: Load,
    mhz: Option<f64>,
    tag: Option<&'static str>,
    chart: gpui::Stateful<Div>,
    details: String,
) -> Div {
    let badge = tag.map(|tag| {
        div()
            .px_1()
            .rounded_sm()
            .bg(rgb(theme::track()))
            .text_color(rgb(theme::text()))
            .child(tag)
    });
    div()
        .w(px(TILE_WIDTH))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(rgb(theme::chrome()))
        .border_1()
        .border_color(rgb(theme::border()))
        .child(
            div()
                .id(("cpu-tile-head", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(label),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(percent(load.usage)),
                ),
        )
        .child(chart)
        .child(
            div()
                .id(("cpu-tile-foot", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details))
                .children(badge)
                .child(div().flex_1())
                .children(mhz.map(|mhz| {
                    div()
                        .text_color(rgb(theme::text_muted()))
                        .child(format_mhz(mhz))
                })),
        )
}

/// A label and value, sized to sit in columns.
pub(super) fn detail(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    div()
        .w(px(DETAIL_WIDTH))
        .flex()
        .gap_4()
        .text_sm()
        .child(
            div()
                .text_color(rgb(theme::text_muted()))
                .child(label.into()),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_right()
                .child(value.into()),
        )
}

/// Each physical processor: name, speeds, cores, caches.
fn details_panel(info: &CpuInfo, sample: &CpuSample, speeds: Speeds) -> Div {
    let parts = info.by_socket();
    let several = parts.len() > 1;
    panel()
        .child(heading(if several {
            tr::processors()
        } else {
            tr::processor()
        }))
        .children(parts.iter().enumerate().map(|(socket, part)| {
            let name = part.name().unwrap_or(tr::unknown_processor());
            let title = if several {
                tr::socket_name(socket, name)
            } else {
                name.to_owned()
            };
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(socket > 0, separated)
                .child(div().text_sm().child(title))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(processor_details(part, sample, speeds)),
                )
        }))
}

/// The details of one socket's processor.
fn processor_details(info: &CpuInfo, sample: &CpuSample, speeds: Speeds) -> Vec<Div> {
    let cores = info.cores.len();
    let classes = info.core_classes();
    let cores_value = if classes.is_empty() {
        cores.to_string()
    } else {
        let parts: Vec<String> = classes
            .iter()
            .map(|c| format!("{} {}", c.cores, c.label))
            .collect();
        format!("{cores} ({})", parts.join(", "))
    };
    let mut items = Vec::new();
    if let Some(base) = sample.base_mhz {
        items.push(detail(tr::base_speed(), format_mhz(base)));
    }
    if let Some(max) = speeds.max {
        items.push(match max {
            MaxSpeed::Rated(mhz) => detail(tr::max_speed(), format_mhz(mhz)),
            MaxSpeed::Seen(mhz) => detail(tr::max_speed_not_reported(), tr::seen(format_mhz(mhz))),
        });
    }
    items.push(detail(tr::cores(), cores_value));
    items.push(detail(
        tr::logical_processors(),
        info.logical_processors().to_string(),
    ));
    items.push(detail(
        tr::simultaneous_multithreading(),
        if info.has_smt() { tr::yes() } else { tr::no() },
    ));
    items.push(detail(tr::numa_nodes(), info.numa_nodes.len().to_string()));
    for group in info.cache_groups() {
        let total = format_bytes(group.total);
        let value = match group.sizes.as_slice() {
            [(1, _)] => total,
            sizes => {
                let parts: Vec<String> = sizes
                    .iter()
                    .map(|&(n, size)| format!("{n} × {}", format_bytes(size)))
                    .collect();
                format!("{total} ({})", parts.join(", "))
            }
        };
        items.push(detail(tr::cache_level(tr::cache_name(&group)), value));
    }
    items
}
