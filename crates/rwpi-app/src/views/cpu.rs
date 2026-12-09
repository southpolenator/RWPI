//! CPU view: utilization over time, each logical processor, speed and the
//! processor's layout and caches.

use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, FontWeight, MouseMoveEvent, Pixels, Point,
    SharedString, Task, Window,
};
use rwpi_collectors::{
    cpu::{cpu_info, CpuCollector},
    power,
};
use rwpi_core::cpu::{
    format_count, format_mhz, format_uptime, CpuHistory, CpuInfo, CpuSample, CpuUsage, CpuUsePoint,
    Load,
};
use rwpi_core::memory::format_bytes;

use crate::{
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint, GRID_DIVISIONS},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    sampler::{self, SamplerControl, Schedule},
    settings::{Settings, UpdateSpeed},
    theme,
};

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);
/// Time per pixel of the charts: the fastest update speed, so the scale stays the
/// same whatever speed is set.
const CHART_PER_PX: Duration = UpdateSpeed::FASTEST;
const CHART_HEIGHT: f32 = 140.;
/// Height of a chart's header line: title, and the legend if it fits beside it.
const HEADER_HEIGHT: f32 = 20.;
/// Width of the y-axis labels ("100%").
const Y_LABEL_WIDTH: f32 = 36.;
/// A logical processor's tile, and the height of its chart.
const TILE_WIDTH: f32 = 176.;
const TILE_CHART_HEIGHT: f32 = 44.;
/// Charts take integers: loads are drawn in hundredths of a percent.
const SCALE: f32 = 100.;
const CHART_MAX: u64 = 100 * SCALE as u64;
/// Width of an entry in the processor details.
const DETAIL_WIDTH: f32 = 340.;

const USER_COLOR: u32 = theme::SERIES[0];
const KERNEL_COLOR: u32 = theme::SERIES[1];

pub struct CpuView {
    /// `None` if the layout could not be read; the rest of the view still works.
    info: Option<CpuInfo>,
    latest: Option<CpuSample>,
    history: CpuHistory,
    scroll: ScrollState,
    /// Where the utilization chart was painted, to map the mouse to a sample.
    chart_bounds: ChartBounds,
    /// The mouse, while over the utilization chart. The sample under it is looked
    /// up on every render: new samples shift the chart under a still mouse.
    chart_mouse: Option<Point<Pixels>>,
    /// Current sampling interval, from Settings.
    interval: Duration,
    /// Whether the view is shown: the sampler then takes full samples, otherwise
    /// only the loads the charts need.
    shown: Arc<AtomicBool>,
    control: SamplerControl,
    _poll: Task<()>,
}

/// One sample: the charts' loads always, the full sample while the view is shown.
/// Timed where it is taken: the UI picks it up up to 200 ms later.
struct Sample {
    taken: Instant,
    usage: CpuUsage,
    sample: Option<CpuSample>,
}

impl CpuView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let info = cpu_info()
            .inspect_err(|e| tracing::warn!("processor information unavailable: {e:#}"))
            .ok();
        let interval = cx.global::<Settings>().cpu_update.interval();
        // The sampler runs as long as the app does, so the charts have the app's
        // whole history; while the view is hidden it reads only the loads (no
        // speeds or process counts). Hidden until `set_active`.
        let shown = Arc::new(AtomicBool::new(false));
        let sampler_shown = shown.clone();
        let (rx, control) = sampler::spawn(
            "cpu-sampler",
            Schedule::Every(interval),
            true,
            CpuCollector::new,
            move |collector| {
                let (usage, sample) = if sampler_shown.load(Ordering::Relaxed) {
                    let sample = collector.sample()?;
                    (CpuUsage::from(&sample), Some(sample))
                } else {
                    (collector.usage()?, None)
                };
                Ok(Sample {
                    taken: Instant::now(),
                    usage,
                    sample,
                })
            },
        );
        let poll = sampler::forward_latest(cx, rx, |view: &mut Self, s: Sample| {
            view.history
                .push(CpuUsePoint::new(s.usage, s.taken, view.interval));
            if let Some(sample) = s.sample {
                view.latest = Some(sample);
            }
        });
        cx.observe_global::<Settings>(|view, cx| {
            let interval = cx.global::<Settings>().cpu_update.interval();
            if interval != view.interval {
                view.interval = interval;
                view.control.set_schedule(Schedule::Every(interval));
            }
        })
        .detach();
        Self {
            info,
            latest: None,
            history: CpuHistory::new(HISTORY_KEEP),
            scroll: ScrollState::default(),
            chart_bounds: ChartBounds::default(),
            chart_mouse: None,
            interval,
            shown,
            control,
            _poll: poll,
        }
    }

    /// Full samples only while the view is shown; on showing it, one at once, so
    /// the figures are not left at the last sample from before it was hidden.
    pub fn set_active(&self, active: bool) {
        let was = self.shown.swap(active, Ordering::Relaxed);
        if active && !was {
            self.control.refresh();
        }
    }

    /// The chart sample nearest to `position`; `None` off the chart or in a gap.
    fn sample_at(&self, position: Point<Pixels>) -> Option<Instant> {
        let age = self.chart_bounds.age_at(position, CHART_PER_PX)?;
        let target = self.history.points().last()?.at.checked_sub(age)?;
        self.history.nearest(target).map(|p| p.at)
    }
}

impl Render for CpuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.latest {
            Some(sample) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(summary_panel(self.info.as_ref(), sample))
                .child(utilization_panel(self, cx))
                .child(processors_panel(self))
                .children(self.info.as_ref().map(|info| details_panel(info, sample)))
                .into_any_element(),
            None => div()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Collecting processor data…")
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

/// A key figure: small label over a large value.
fn stat(label: &'static str, value: String) -> Div {
    div().flex().flex_col().gap_0p5().child(muted(label)).child(
        div()
            .text_xl()
            .font_weight(FontWeight::SEMIBOLD)
            .whitespace_nowrap()
            .child(value),
    )
}

/// The processor's name and the current key figures.
fn summary_panel(info: Option<&CpuInfo>, s: &CpuSample) -> Div {
    let name = info
        .and_then(|i| i.name.clone())
        .unwrap_or_else(|| "Processor".into());
    panel().child(heading(name)).child(
        div()
            .flex()
            .flex_wrap()
            .gap_x_10()
            .gap_y_3()
            .child(stat("Utilization", percent(s.total.usage)))
            .children(s.mhz.map(|mhz| stat("Speed", format_mhz(mhz))))
            .child(stat("Processes", format_count(s.processes.into())))
            .child(stat("Threads", format_count(s.threads.into())))
            .child(stat("Handles", format_count(s.handles.into())))
            .child(stat("Up time", format_uptime(s.uptime))),
    )
}

/// Bands of the utilization charts, bottom up: label, colour and value.
fn bands(load: Load) -> [(&'static str, u32, f32); 2] {
    [
        ("Kernel", KERNEL_COLOR, load.kernel),
        ("User", USER_COLOR, load.user()),
    ]
}

/// Chart values of a load, bottom up.
fn chart_values(load: Load) -> [u64; 2] {
    bands(load).map(|(_, _, value)| (value * SCALE).round() as u64)
}

const COLORS: [Option<u32>; 2] = [Some(KERNEL_COLOR), Some(USER_COLOR)];

/// A band's swatch, label and value, aligned on the text's baseline.
fn band_entry(label: &'static str, color: Option<u32>, value: f32) -> Div {
    div()
        .flex()
        .items_baseline()
        .gap_2()
        .whitespace_nowrap()
        .text_xs()
        .children(color.map(|c| swatch(c).self_center()))
        .child(div().text_color(rgb(theme::TEXT_MUTED)).child(label))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(percent(value)),
        )
}

/// The legend entries of a load: user and kernel as in the chart, then the total.
fn load_entries(load: Load) -> Vec<Div> {
    let [kernel, user] = bands(load);
    vec![
        band_entry("Total", None, load.usage),
        band_entry(user.0, Some(user.1), user.2),
        band_entry(kernel.0, Some(kernel.1), kernel.2),
    ]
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

/// Total utilization over the last minutes, kernel and user stacked. Hovering
/// shows the values of the nearest sample.
fn utilization_panel(view: &CpuView, cx: &mut Context<CpuView>) -> Div {
    let points = view.history.points();
    let Some(latest) = points.last() else {
        return panel().child(heading("Utilization"));
    };

    // One label per grid line, centred on it.
    let label_height = 16.;
    let y_labels = div()
        .flex_none()
        .relative()
        .w(px(Y_LABEL_WIDTH))
        .h(px(CHART_HEIGHT))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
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

    let hovered = view
        .chart_mouse
        .and_then(|mouse| view.sample_at(mouse))
        .and_then(|at| points.iter().find(|p| p.at == at));
    let runs = chart_runs(&view.history, None, |p| p.total);
    let chart = div()
        .id("cpu-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT))
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
            // Re-render only when a different sample comes under the mouse.
            let before = view.chart_mouse.and_then(|mouse| view.sample_at(mouse));
            view.chart_mouse = Some(event.position);
            if view.sample_at(event.position) != before {
                cx.notify();
            }
        }))
        .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
            if !*hovered && view.chart_mouse.take().is_some() {
                cx.notify();
            }
        }))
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
        .when_some(hovered, |chart, p| {
            let age = latest.at.saturating_duration_since(p.at);
            let from_right = age.as_secs_f32() / CHART_PER_PX.as_secs_f32();
            chart
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(from_right))
                        .w(px(1.))
                        .bg(rgb(theme::TEXT)),
                )
                .child(chart_tooltip(p, from_right, view.chart_bounds.width()))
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
                .child(div().flex_1().child(heading("Utilization")))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(load_entries(latest.total)),
                ),
        )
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
    let time = power::local_time().earlier_by(Instant::now().saturating_duration_since(p.at));
    let tooltip = div()
        .absolute()
        .top_1()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(theme::PANEL))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(time.with_millis()),
        )
        .children(load_entries(p.total));
    match chart_width.map(f32::from) {
        Some(width) if from_right > width / 2. => tooltip.left(px(width - from_right)).ml_2(),
        _ => tooltip.right(px(from_right)).mr_2(),
    }
}

/// One small chart per logical processor, numbered as in Task Manager.
fn processors_panel(view: &CpuView) -> Div {
    let Some(sample) = &view.latest else {
        return panel().child(heading("Logical processors"));
    };
    let classes = view
        .info
        .as_ref()
        .map(CpuInfo::core_classes)
        .unwrap_or_default();
    // Enough history to fill a tile's chart, which is narrower than the tile.
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + view.interval;
    let tiles = sample.processors.iter().enumerate().map(|(i, p)| {
        let core = view.info.as_ref().and_then(|info| info.core_of(p.id));
        let class = core.and_then(|(_, core)| {
            classes
                .iter()
                .find(|c| c.efficiency_class == core.efficiency_class)
        });
        let runs = chart_runs(&view.history, Some(span), |point| {
            point.processors.get(i).copied().unwrap_or_default()
        });
        let mut details = vec![format!(
            "Logical processor {i} (group {}, number {})",
            p.id.group, p.id.number
        )];
        if let Some((index, _)) = core {
            details.push(match class {
                Some(class) => format!("Core {index}, {} core", class.label),
                None => format!("Core {index}"),
            });
        }
        details.push(format!(
            "User {}, kernel {}",
            percent(p.load.user()),
            percent(p.load.kernel)
        ));
        processor_tile(i, p.load, p.mhz, class.map(|c| c.short), runs)
            .tooltip(tooltip::text(details.join("\n")))
    });
    panel()
        .child(heading("Logical processors"))
        .child(div().flex().flex_wrap().gap_2().children(tiles))
}

fn processor_tile(
    index: usize,
    load: Load,
    mhz: Option<f64>,
    class: Option<&'static str>,
    runs: Vec<Vec<StackedPoint<2>>>,
) -> gpui::Stateful<Div> {
    let badge = class.map(|short| {
        div()
            .px_1()
            .rounded_sm()
            .bg(rgb(theme::TRACK))
            .text_color(rgb(theme::TEXT))
            .child(short)
    });
    div()
        .id(("cpu-tile", index))
        .w(px(TILE_WIDTH))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(rgb(theme::CHROME))
        .border_1()
        .border_color(rgb(theme::BORDER))
        .child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .child(
                    div()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(format!("CPU {index}")),
                )
                .children(badge)
                .child(div().flex_1())
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(percent(load.usage)),
                ),
        )
        .child(
            stacked_area(
                runs,
                COLORS,
                CHART_MAX,
                CHART_PER_PX,
                ChartBounds::default(),
            )
            .w_full()
            .h(px(TILE_CHART_HEIGHT)),
        )
        .children(mhz.map(|mhz| muted(format_mhz(mhz))))
}

/// A label and value, sized to sit in columns.
fn detail(label: impl Into<SharedString>, value: impl Into<SharedString>) -> Div {
    div()
        .w(px(DETAIL_WIDTH))
        .flex()
        .justify_between()
        .gap_4()
        .text_sm()
        .child(div().text_color(rgb(theme::TEXT_MUTED)).child(label.into()))
        .child(value.into())
}

/// What the processor consists of: speed, sockets, cores, caches.
fn details_panel(info: &CpuInfo, sample: &CpuSample) -> Div {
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
        items.push(detail("Base speed", format_mhz(base)));
    }
    items.push(detail("Sockets", info.sockets.to_string()));
    items.push(detail("Cores", cores_value));
    items.push(detail(
        "Logical processors",
        info.logical_processors().to_string(),
    ));
    items.push(detail(
        "Simultaneous multithreading",
        if info.has_smt() { "Yes" } else { "No" },
    ));
    items.push(detail("NUMA nodes", info.numa_nodes.to_string()));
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
        items.push(detail(format!("{} cache", group.name()), value));
    }
    panel().child(heading("Processor")).child(
        div()
            .flex()
            .flex_wrap()
            .gap_x_10()
            .gap_y_2()
            .children(items),
    )
}
