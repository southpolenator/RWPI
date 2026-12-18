//! GPU view: per GPU, its busiest engine over time, a tile per engine with its
//! own chart (as the CPU view shows logical processors), the memory it holds,
//! sensors where the driver reports them, and its description.

use crate::i18n as tr;
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, MouseMoveEvent, Pixels, Point,
    Stateful, Window,
};
use rwpi_data::collectors::power::power_source;
use rwpi_data::model::gpu::{
    format_temperature, GpuAllocation, GpuHistory, GpuInfo, GpuUse, GpuUsePoint,
};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::npu::{format_frequency, memory_scale};

use super::cpu::{
    detail, legend_entry, line_swatch, marker, separated, stat, tile_tooltip, tooltip_box,
    CHART_HEIGHT, CHART_PER_PX, HEADER_HEIGHT, TILE_CHART_HEIGHT, TILE_WIDTH,
};
use crate::{
    components::{
        chart::{
            line_overlay, stacked_area, time_axis, ChartBounds, LinePoint, StackedPoint,
            GRID_DIVISIONS,
        },
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    provider::{apps::AppPart, worker::Demand, DataProvider, GpuData, Schedule},
    settings::Settings,
    theme,
};

/// Width of the y-axis labels ("512 MB").
const Y_LABEL_WIDTH: f32 = 56.;

const UTILIZATION_COLOR: u32 = theme::SERIES[0];
const DEDICATED_COLOR: u32 = theme::SERIES[3];
const SHARED_COLOR: u32 = theme::SERIES[2];
const PINNED_COLOR: u32 = theme::SERIES[4];
const ONLY_COLOR: u32 = theme::SERIES[0];
/// Utilization is drawn in hundredths of a percent.
const SCALE: f32 = 100.;
const UTILIZATION_MAX: u64 = 100 * SCALE as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Chart {
    /// A GPU's busiest engine, by GPU id.
    Utilization(u64),
    /// One engine: GPU id and engine index.
    Engine(u64, usize),
    Memory(u64),
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Vram {
    pinned: u64,
    only: u64,
}

impl Vram {
    fn totals(allocations: &[GpuAllocation]) -> HashMap<u64, Self> {
        let mut totals = HashMap::<u64, Self>::new();
        for a in allocations {
            let v = totals.entry(a.adapter).or_default();
            if a.pinned_vram {
                v.pinned += a.size;
            }
            if a.vram_only {
                v.only += a.size;
            }
        }
        totals
    }
}

/// Allocation traces run less often than the chart. Keep just their totals
/// and leave gaps when no recent trace covers a chart point.
#[derive(Default)]
struct VramHistory {
    samples: BTreeMap<Instant, (Duration, HashMap<u64, Vram>)>,
}

impl VramHistory {
    fn at(&self, id: u64, at: Instant) -> Option<Vram> {
        let (taken, (valid_for, totals)) = self.samples.range(..=at).next_back()?;
        if at.duration_since(*taken) > *valid_for {
            return None;
        }
        totals.get(&id).copied()
    }
}

pub struct GpuView {
    data: Entity<GpuData>,
    active: bool,
    trace: Option<(Schedule, Demand)>,
    vram: VramHistory,
    scroll: ScrollState,
    /// Where each chart was painted.
    bounds: HashMap<Chart, ChartBounds>,
    /// The chart under the mouse, and the mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

impl GpuView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).gpu.clone();
        cx.observe(&data, |view, _, cx| {
            if view.active {
                view.update_trace(cx);
                cx.notify();
            }
        })
        .detach();
        let apps = DataProvider::global(cx).apps.clone();
        cx.observe(&apps, |view, apps, cx| {
            let data = apps.read(cx);
            let Some(part) = data.gpu_memory().filter(|_| data.elevated()) else {
                return;
            };
            let samples = &mut view.vram.samples;
            if samples.contains_key(&part.taken) {
                return;
            }
            let span = view.data.read(cx).history().span();
            samples.retain(|at, _| part.taken.saturating_duration_since(*at) <= span);
            let valid_for = match cx
                .global::<Settings>()
                .applications_schedule(power_source())
            {
                Schedule::Every(interval) => interval * 2,
                Schedule::Manual => Duration::from_secs(5),
            };
            samples.insert(part.taken, (valid_for, Vram::totals(&part.value)));
        })
        .detach();
        Self {
            data,
            active: false,
            trace: None,
            vram: VramHistory::default(),
            scroll: ScrollState::default(),
            bounds: HashMap::new(),
            hover: None,
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.update_trace(cx);
        cx.notify();
    }

    fn update_trace(&mut self, cx: &gpui::App) {
        let apps = DataProvider::global(cx).apps.read(cx);
        if !self.active
            || !apps.elevated()
            || !self.data.read(cx).gpus().iter().any(|g| !g.integrated)
        {
            self.trace = None;
            return;
        }
        let schedule = cx
            .global::<Settings>()
            .applications_schedule(power_source());
        match &mut self.trace {
            Some((old, demand)) if *old != schedule => {
                demand.set_schedule(schedule);
                *old = schedule;
            }
            Some(_) => {}
            None => {
                let demand = apps.demand(AppPart::GpuMemory, schedule);
                if schedule == Schedule::Manual {
                    demand.refresh();
                }
                self.trace = Some((schedule, demand));
            }
        }
    }

    fn chart_bounds(&mut self, chart: Chart) -> ChartBounds {
        self.bounds.entry(chart).or_default().clone()
    }

    fn hovered(&self, history: &GpuHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds.get(&chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    fn hovered_point<'a>(&self, chart: Chart, history: &'a GpuHistory) -> Option<&'a GpuUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(element: Stateful<Div>, chart: Chart, cx: &mut Context<GpuView>) -> Stateful<Div> {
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
            if !*hovered && view.hover.is_some_and(|(c, _)| c == chart) {
                view.hover = None;
                cx.notify();
            }
        }))
}

fn from_right(p: &GpuUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<GpuHistory>,
    gpus: Arc<Vec<GpuInfo>>,
    interval: Duration,
}

impl Frame {
    /// The latest use of `gpu`.
    fn latest(&self, gpu: &GpuInfo) -> Option<GpuUse> {
        self.history.points().last()?.usage.gpu(gpu.id).cloned()
    }
}

impl crate::views::MinSize for GpuView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for GpuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = Frame {
            history: data.history(),
            gpus: data.gpus(),
            interval: data.interval(),
        };
        let content = if frame.gpus.is_empty() {
            muted(tr::this_computer_has_no_gpu()).into_any_element()
        } else if frame.history.points().is_empty() {
            muted(tr::collecting_gpu_data()).into_any_element()
        } else {
            let several = frame.gpus.len() > 1;
            let mut panels = Vec::new();
            for gpu in frame.gpus.iter() {
                let names = tr::engine_names(gpu);
                panels.push(utilization_panel(self, &frame, gpu, &names, several, cx));
                panels.push(engines_panel(self, &frame, gpu, &names, several, cx));
                panels.push(memory_panel(self, &frame, gpu, several, cx));
            }
            panels.push(details_panel(&frame));
            div()
                .flex()
                .flex_col()
                .gap_4()
                .children(panels)
                .into_any_element()
        };
        scroll_y(
            "gpu-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// Stacked points of the history's runs, ending no more than `span` before the
/// newest sample (`None`: all), with `values` picking them; a point without
/// values (the GPU was not there) breaks the run.
fn runs<const N: usize>(
    history: &GpuHistory,
    span: Option<Duration>,
    values: impl Fn(&GpuUsePoint) -> Option<[u64; N]>,
) -> Vec<Vec<StackedPoint<N>>> {
    let Some(latest) = history.points().last().map(|p| p.at) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        let mut points = Vec::new();
        for p in run {
            let age = latest.saturating_duration_since(p.at);
            if span.is_some_and(|span| age > span) {
                continue;
            }
            match values(p) {
                Some(values) => points.push(StackedPoint { age, values }),
                None if !points.is_empty() => runs.push(std::mem::take(&mut points)),
                None => {}
            }
        }
        if !points.is_empty() {
            runs.push(points);
        }
    }
    runs
}

/// Labels of a chart's grid lines, from 0 at the bottom to `top` at the top.
fn y_labels(top: impl Fn(f64) -> String) -> Div {
    let label_height = 16.;
    div()
        .flex_none()
        .relative()
        .w(px(Y_LABEL_WIDTH))
        .h(px(CHART_HEIGHT))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .children((0..=GRID_DIVISIONS).map(|i| {
            let fraction = f64::from(i) / f64::from(GRID_DIVISIONS);
            div()
                .absolute()
                .right_0()
                .top(px(CHART_HEIGHT * (1. - fraction as f32) - label_height / 2.))
                .line_height(px(label_height))
                .whitespace_nowrap()
                .child(top(fraction))
        }))
}

/// A chart's hover tooltip with `entries`, beside the marker `from_right` pixels
/// from the right edge of a chart `width` wide.
fn chart_tooltip(
    p: &GpuUsePoint,
    entries: Vec<Div>,
    from_right: f32,
    width: Option<Pixels>,
) -> Div {
    let tooltip = tooltip_box(p.at, None, entries).absolute().top_1();
    match width.map(f32::from) {
        Some(width) if from_right > width / 2. => tooltip.left(px(width - from_right)).ml_2(),
        _ => tooltip.right(px(from_right)).mr_2(),
    }
}

/// A panel's header line: its title, and the legend if it fits beside it (it
/// repeats figures shown below, so in a narrow window it is dropped, not
/// wrapped).
fn header(title: String, legend: Vec<Div>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap_x_6()
        .h(px(HEADER_HEIGHT))
        .line_height(px(HEADER_HEIGHT))
        .overflow_hidden()
        .child(div().flex_1().child(heading(title)))
        .child(
            div()
                .flex()
                .flex_none()
                .items_baseline()
                .gap_x_6()
                .children(legend),
        )
}

/// A chart with its y labels and time axis.
fn chart_with_axes(labels: Div, chart: Stateful<Div>) -> Div {
    div().flex().gap_2().child(labels).child(
        div()
            .flex_1()
            .min_w(px(0.))
            .flex()
            .flex_col()
            .gap_1()
            .child(chart)
            .child(time_axis(CHART_PER_PX).w_full().h(px(16.))),
    )
}

/// A panel's title: with several GPUs, which one it is about.
fn title(what: &str, gpu: &GpuInfo, several: bool) -> String {
    if several {
        format!("{what} · {}", gpu.name)
    } else {
        what.to_string()
    }
}

fn percent(value: f32) -> String {
    format!("{value:.0}%")
}

/// The busiest engine of a point: "3D 12%".
fn busiest_entry(u: &GpuUse, names: &[String]) -> Div {
    let value = match u.busiest_engine() {
        Some((i, load)) if load > 0. => format!(
            "{} · {}",
            percent(load),
            names.get(i).map_or("?", String::as_str)
        ),
        _ => percent(0.),
    };
    legend_entry(tr::busiest_engine(), Some(swatch(UTILIZATION_COLOR)), value)
}

/// The sensors a driver reports, as key figures; none for most integrated GPUs.
fn sensor_stats(u: &GpuUse) -> Vec<Div> {
    let s = u.sensors;
    [
        s.temperature
            .map(|c| stat(tr::temperature(), format_temperature(c))),
        s.power
            .map(|p| stat(tr::power(), tr::power_limit_percent(p))),
        s.fan_rpm.map(|rpm| stat(tr::fan(), tr::fan_rpm(rpm))),
        s.memory_frequency
            .map(|hz| stat(tr::memory_clock(), format_frequency(hz))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The key figures, and the busiest engine's utilization over the last minutes,
/// as Task Manager's headline GPU figure.
fn utilization_panel(
    view: &mut GpuView,
    frame: &Frame,
    gpu: &GpuInfo,
    names: &[String],
    several: bool,
    cx: &mut Context<GpuView>,
) -> Div {
    let latest = frame.latest(gpu).unwrap_or_default();
    let busiest = latest.busiest_engine();
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat(tr::utilization(), percent(latest.busiest())))
        .children(busiest.filter(|(_, load)| *load > 0.).map(|(i, _)| {
            stat(
                tr::busiest_engine(),
                names.get(i).cloned().unwrap_or_default(),
            )
        }))
        .child(stat(
            tr::memory_in_use(),
            format_bytes(latest.dedicated + latest.shared),
        ))
        .children(sensor_stats(&latest));
    let Some(newest) = frame.history.points().last() else {
        return panel()
            .child(heading(title(tr::utilization(), gpu, several)))
            .child(stats);
    };
    let chart_id = Chart::Utilization(gpu.id);
    let bounds = view.chart_bounds(chart_id);
    let id = gpu.id;
    let utilization = runs(&frame.history, None, |p| {
        let u = p.usage.gpu(id)?;
        Some([(u.busiest() * SCALE).round() as u64])
    });
    let hovered = view.hovered_point(chart_id, &frame.history);
    let chart = div()
        .id(("gpu-utilization", gpu.id as usize))
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, chart_id, cx)
        .child(
            stacked_area(
                utilization,
                [Some(UTILIZATION_COLOR)],
                UTILIZATION_MAX,
                CHART_PER_PX,
                bounds.clone(),
            )
            .size_full(),
        )
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, newest.at);
            let u = p.usage.gpu(id).cloned().unwrap_or_default();
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                vec![busiest_entry(&u, names)],
                from_right,
                bounds.width(),
            ))
        });
    panel()
        .child(header(
            title(tr::utilization(), gpu, several),
            vec![busiest_entry(&latest, names)],
        ))
        .child(stats)
        .child(chart_with_axes(
            y_labels(|f| percent((f * 100.) as f32)),
            chart,
        ))
        .child(muted(tr::gpu_usage_note()))
}

/// One tile per engine with its utilization over the last minutes (0–100 %), as
/// the CPU view shows logical processors. Hovering shows the value then.
fn engines_panel(
    view: &mut GpuView,
    frame: &Frame,
    gpu: &GpuInfo,
    names: &[String],
    several: bool,
    cx: &mut Context<GpuView>,
) -> Div {
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + frame.interval;
    let latest = frame.history.points().last().map(|p| p.at);
    let current = frame.latest(gpu).unwrap_or_default();
    let id = gpu.id;
    let tiles: Vec<Div> = gpu
        .engines
        .iter()
        .enumerate()
        .map(|(i, engine)| {
            let name = names.get(i).cloned().unwrap_or_default();
            let chart_id = Chart::Engine(id, i);
            let bounds = view.chart_bounds(chart_id);
            let chart_runs = runs(&frame.history, Some(span), |p| {
                let load = *p.usage.gpu(id)?.engines.get(i)?;
                Some([(load * SCALE).round() as u64])
            });
            let hovered = view.hovered_point(chart_id, &frame.history).zip(latest);
            let chart = div()
                .id(("gpu-engine-chart", (id as usize) << 8 | i))
                .relative()
                .w_full()
                .h(px(TILE_CHART_HEIGHT))
                .child(
                    stacked_area(
                        chart_runs,
                        [Some(UTILIZATION_COLOR)],
                        UTILIZATION_MAX,
                        CHART_PER_PX,
                        bounds.clone(),
                    )
                    .size_full(),
                );
            let chart =
                track_hover(chart, chart_id, cx).when_some(hovered, |chart, (point, latest)| {
                    let from_right = from_right(point, latest);
                    let load = point
                        .usage
                        .gpu(id)
                        .and_then(|u| u.engines.get(i).copied())
                        .unwrap_or(0.);
                    let entries = vec![legend_entry(
                        tr::utilization(),
                        Some(swatch(UTILIZATION_COLOR)),
                        percent(load),
                    )];
                    chart.child(marker(from_right)).children(tile_tooltip(
                        tooltip_box(point.at, Some(name.clone()), entries),
                        &bounds,
                        from_right,
                    ))
                });
            let load = current.engines.get(i).copied().unwrap_or(0.);
            engine_tile(id, i, &name, tr::engine_kind(engine.kind), load, chart)
        })
        .collect();
    panel()
        .child(heading(title(tr::engines(), gpu, several)))
        .child(div().flex().flex_wrap().gap_2().children(tiles))
}

fn engine_tile(
    gpu: u64,
    index: usize,
    name: &str,
    kind: &'static str,
    load: f32,
    chart: Stateful<Div>,
) -> Div {
    let id = (gpu as usize) << 8 | index;
    let details = tr::engine_node(name, kind, index);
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
                .id(("gpu-engine-head", id))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(name.to_string()),
                )
                .child(div().font_weight(FontWeight::SEMIBOLD).child(percent(load))),
        )
        .child(chart)
}

/// Dedicated and shared memory of a point, as stacked (shared on top).
fn memory_entries(u: &GpuUse, dedicated: bool, vram: Option<Vram>) -> Vec<Div> {
    let mut entries = vec![legend_entry(
        tr::shared(),
        Some(swatch(SHARED_COLOR)),
        format_bytes(u.shared),
    )];
    if dedicated {
        entries.push(legend_entry(
            tr::dedicated(),
            Some(swatch(DEDICATED_COLOR)),
            format_bytes(u.dedicated),
        ));
        if let Some(v) = vram {
            entries.push(legend_entry(
                tr::vram_only(),
                Some(line_swatch(ONLY_COLOR)),
                format_bytes(v.only),
            ));
            entries.push(legend_entry(
                tr::pinned_vram(),
                Some(line_swatch(PINNED_COLOR)),
                format_bytes(v.pinned),
            ));
        }
    }
    entries
}

/// Memory the GPU holds over the last minutes: its own (dedicated), under system
/// memory it shares.
fn memory_panel(
    view: &mut GpuView,
    frame: &Frame,
    gpu: &GpuInfo,
    several: bool,
    cx: &mut Context<GpuView>,
) -> Div {
    let latest = frame.latest(gpu).unwrap_or_default();
    // An integrated GPU's own memory is set aside by the firmware and holds
    // nothing worth charting; only a discrete card's is its working memory.
    let has_dedicated = !gpu.integrated && gpu.dedicated_memory > 0;
    let vram = frame
        .history
        .points()
        .last()
        .filter(|_| has_dedicated && view.trace.is_some())
        .and_then(|p| view.vram.at(gpu.id, p.at));
    let of = |used: u64, size: u64| {
        if size > 0 {
            tr::part_of_total(format_bytes(used), format_bytes(size))
        } else {
            format_bytes(used)
        }
    };
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .when(has_dedicated, |d| {
            d.child(stat(
                tr::dedicated_memory(),
                of(latest.dedicated, gpu.dedicated_memory),
            ))
        })
        .child(stat(
            tr::shared_memory(),
            of(latest.shared, gpu.shared_memory),
        ))
        .when_some(vram, |d, v| {
            d.child(
                div()
                    .id(("vram-only", gpu.id as usize))
                    .tooltip(tooltip::text(tr::vram_only_tip()))
                    .child(stat(tr::vram_only(), format_bytes(v.only))),
            )
            .child(
                div()
                    .id(("pinned-vram", gpu.id as usize))
                    .tooltip(tooltip::text(tr::pinned_vram_tip()))
                    .child(stat(tr::pinned_vram(), format_bytes(v.pinned))),
            )
        });
    let Some(newest) = frame.history.points().last() else {
        return panel()
            .child(heading(title(tr::memory(), gpu, several)))
            .child(stats);
    };
    let chart_id = Chart::Memory(gpu.id);
    let bounds = view.chart_bounds(chart_id);
    let id = gpu.id;
    let memory = runs(&frame.history, None, |p| {
        let u = p.usage.gpu(id)?;
        Some([u.dedicated, u.shared])
    });
    let shown = bounds.width().map(|w| CHART_PER_PX.mul_f32(f32::from(w)));
    let highest = memory
        .iter()
        .flatten()
        .filter(|p| shown.is_none_or(|shown| p.age <= shown))
        .map(|p| p.values.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    let max = memory_scale(highest);
    // Both lines are subsets of dedicated memory and may overlap each other.
    // Neither contributes a band to the sum.
    let mut overlays = Vec::new();
    if has_dedicated && !view.vram.samples.is_empty() {
        let traces = runs(&frame.history, shown, |p| {
            p.usage.gpu(id)?;
            let v = view.vram.at(id, p.at)?;
            Some([v.only, v.pinned])
        });
        for (index, color) in [ONLY_COLOR, PINNED_COLOR].into_iter().enumerate() {
            let lines = traces
                .iter()
                .map(|run| {
                    run.iter()
                        .map(|p| LinePoint {
                            age: p.age,
                            value: p.values[index] as f32 / max as f32,
                        })
                        .collect()
                })
                .collect();
            overlays.push(
                line_overlay(lines, color, theme::panel(), CHART_PER_PX)
                    .absolute()
                    .inset_0(),
            );
        }
    }
    let hovered = view.hovered_point(chart_id, &frame.history);
    let chart = div()
        .id(("gpu-memory", gpu.id as usize))
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, chart_id, cx)
        .child(
            stacked_area(
                memory,
                [Some(DEDICATED_COLOR), Some(SHARED_COLOR)],
                max,
                CHART_PER_PX,
                bounds.clone(),
            )
            .size_full(),
        )
        .children(overlays)
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, newest.at);
            let u = p.usage.gpu(id).cloned().unwrap_or_default();
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                memory_entries(&u, has_dedicated, view.vram.at(id, p.at)),
                from_right,
                bounds.width(),
            ))
        });
    panel()
        .child(header(
            title(tr::memory(), gpu, several),
            memory_entries(&latest, has_dedicated, vram),
        ))
        .child(stats)
        .child(chart_with_axes(
            y_labels(|f| format_bytes((max as f64 * f) as u64)),
            chart,
        ))
}

/// Each GPU's description.
fn details_panel(frame: &Frame) -> Div {
    panel()
        .child(heading(if frame.gpus.len() > 1 {
            tr::gpu_details()
        } else {
            "GPU"
        }))
        .children(frame.gpus.iter().enumerate().map(|(i, gpu)| {
            let mut items = vec![
                detail(
                    tr::device_type(),
                    if gpu.integrated {
                        tr::integrated_shares_the_systems_ram()
                    } else {
                        tr::discrete()
                    },
                ),
                detail(tr::engines(), gpu.engines.len().to_string()),
            ];
            if gpu.dedicated_memory > 0 {
                items.push(detail(
                    if gpu.integrated {
                        tr::reserved_by_the_firmware()
                    } else {
                        tr::dedicated_memory()
                    },
                    format_bytes(gpu.dedicated_memory),
                ));
            }
            if gpu.shared_memory > 0 {
                items.push(detail(
                    tr::shared_system_memory(),
                    format_bytes(gpu.shared_memory),
                ));
            }
            if let Some(version) = &gpu.driver_version {
                items.push(detail(tr::driver_version(), version.clone()));
            }
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(div().text_sm().child(gpu.name.clone()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(items),
                )
        }))
        .child(muted(tr::gpu_memory_note()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chart_counts_an_allocation_once_per_adapter_and_measure() {
        let allocation = |adapter, size, pinned_vram, vram_only| GpuAllocation {
            adapter,
            size,
            creator: 7,
            users: vec![7, 8],
            resident: true,
            pinned_vram,
            vram_only,
        };
        let totals = Vram::totals(&[
            allocation(1, 100, true, true),
            allocation(1, 20, false, true),
            allocation(2, 40, true, false),
            allocation(3, 10, false, false),
        ]);
        assert_eq!(
            totals[&1],
            Vram {
                pinned: 100,
                only: 120
            }
        );
        assert_eq!(
            totals[&2],
            Vram {
                pinned: 40,
                only: 0
            }
        );
        assert_eq!(totals[&3], Vram::default());
    }

    #[test]
    fn live_traces_leave_earlier_gpu_history_and_inactive_periods_blank() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut history = VramHistory::default();
        for (s, pinned) in [(60, 10), (65, 20), (120, 30)] {
            let totals = HashMap::from([(7, Vram { pinned, only: 75 })]);
            history
                .samples
                .insert(at(s), (Duration::from_secs(10), totals));
        }
        let pinned = |s| history.at(7, at(s)).map(|v| v.pinned);
        assert_eq!(pinned(59), None);
        assert_eq!(pinned(60), Some(10));
        assert_eq!(pinned(67), Some(20));
        assert_eq!(pinned(119), None);
        assert_eq!(pinned(120), Some(30));
        assert_eq!(history.at(8, at(120)), None);
    }

    #[test]
    fn chart_leaves_gaps_for_future_stale_and_missing_traces() {
        let mut history = VramHistory::default();
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let valid = Duration::from_secs(10);
        let value = Vram {
            pinned: 40,
            only: 100,
        };
        history
            .samples
            .insert(at(1), (valid, HashMap::from([(1, value)])));
        history
            .samples
            .insert(at(15), (valid, HashMap::from([(1, Vram::default())])));
        history.samples.insert(at(16), (valid, HashMap::new()));
        assert_eq!(history.at(1, start), None);
        assert_eq!(history.at(1, at(1)), Some(value));
        assert_eq!(history.at(1, at(11)), Some(value));
        assert_eq!(history.at(1, at(12)), None);
        assert_eq!(history.at(1, at(15)), Some(Vram::default()));
        assert_eq!(history.at(1, at(16)), None);
    }
}
