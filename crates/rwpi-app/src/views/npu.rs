//! NPU view: each NPU's utilization over time with its clock speed, the memory
//! its work holds, and its description.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, MouseMoveEvent, Pixels, Point, Stateful, Window,
};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::npu::{
    format_frequency, memory_scale, NpuHistory, NpuInfo, NpuUse, NpuUsePoint,
};

use super::cpu::{
    detail, legend_entry, line_swatch, marker, separated, stat, tooltip_box, CHART_HEIGHT,
    CHART_PER_PX, HEADER_HEIGHT,
};
use crate::{
    components::{
        chart::{
            line_overlay, stacked_area, time_axis, ChartBounds, LinePoint, StackedPoint,
            GRID_DIVISIONS,
        },
        scrollbar::{scroll_y, ScrollState},
        widgets::{heading, muted, panel, swatch},
    },
    provider::{DataProvider, NpuData},
    theme,
};

/// Width of the y-axis labels ("512 MB").
const Y_LABEL_WIDTH: f32 = 56.;

const UTILIZATION_COLOR: u32 = theme::SERIES[6];
/// As the CPU view's speed line.
const SPEED_COLOR: u32 = theme::SERIES[2];
const DEDICATED_COLOR: u32 = theme::SERIES[3];
const SHARED_COLOR: u32 = theme::SERIES[0];
/// Utilization is drawn in hundredths of a percent.
const SCALE: f32 = 100.;
const UTILIZATION_MAX: u64 = 100 * SCALE as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Chart {
    /// An NPU's, by id.
    Utilization(u64),
    Memory(u64),
}

pub struct NpuView {
    data: Entity<NpuData>,
    scroll: ScrollState,
    /// Where each chart was painted.
    bounds: HashMap<Chart, ChartBounds>,
    /// The chart under the mouse, and the mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

impl NpuView {
    /// The NPUs' use is sampled as long as the app runs, for the charts and the
    /// toolbar's tab; the view demands nothing of its own.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).npu.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        Self {
            data,
            scroll: ScrollState::default(),
            bounds: HashMap::new(),
            hover: None,
        }
    }

    fn chart_bounds(&mut self, chart: Chart) -> ChartBounds {
        self.bounds.entry(chart).or_default().clone()
    }

    fn hovered(&self, history: &NpuHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds.get(&chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    fn hovered_point<'a>(&self, chart: Chart, history: &'a NpuHistory) -> Option<&'a NpuUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(element: Stateful<Div>, chart: Chart, cx: &mut Context<NpuView>) -> Stateful<Div> {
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

fn from_right(p: &NpuUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<NpuHistory>,
    npus: Arc<Vec<NpuInfo>>,
}

impl Frame {
    /// The latest use of `npu`.
    fn latest(&self, npu: &NpuInfo) -> Option<NpuUse> {
        self.history.points().last()?.usage.npu(npu.id).copied()
    }
}

impl crate::views::MinSize for NpuView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for NpuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = Frame {
            history: data.history(),
            npus: data.npus(),
        };
        let content = if frame.npus.is_empty() {
            muted("This computer has no NPU that Windows reports.").into_any_element()
        } else if frame.history.points().is_empty() {
            muted("Collecting NPU data…").into_any_element()
        } else {
            let several = frame.npus.len() > 1;
            let mut panels = Vec::new();
            for npu in frame.npus.iter() {
                panels.push(utilization_panel(self, &frame, npu, several, cx));
                panels.push(memory_panel(self, &frame, npu, several, cx));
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
            "npu-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// Stacked points of the history's runs with `values` picking them; a point
/// without values (the NPU was not there) breaks the run.
fn runs<const N: usize>(
    history: &NpuHistory,
    values: impl Fn(&NpuUsePoint) -> Option<[u64; N]>,
) -> Vec<Vec<StackedPoint<N>>> {
    let Some(latest) = history.points().last().map(|p| p.at) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        let mut points = Vec::new();
        for p in run {
            let age = latest.saturating_duration_since(p.at);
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

/// The clock speed line of `npu`, as a share of its highest speed.
fn speed_runs(history: &NpuHistory, npu: &NpuInfo) -> Vec<Vec<LinePoint>> {
    let (Some(max), Some(latest)) = (npu.max_frequency, history.points().last().map(|p| p.at))
    else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        let mut line = Vec::new();
        for p in run {
            match p.usage.npu(npu.id).and_then(|u| u.frequency) {
                Some(hz) => line.push(LinePoint {
                    age: latest.saturating_duration_since(p.at),
                    value: (hz as f64 / max as f64) as f32,
                }),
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
    p: &NpuUsePoint,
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

/// A panel's title: with several NPUs, which one it is about.
fn title(what: &str, npu: &NpuInfo, several: bool) -> String {
    if several {
        format!("{what} · {}", npu.name)
    } else {
        what.to_string()
    }
}

fn percent(value: f32) -> String {
    format!("{value:.0}%")
}

/// Utilization and clock speed of a point.
fn utilization_entries(u: &NpuUse) -> Vec<Div> {
    let mut entries = vec![legend_entry(
        "Utilization",
        Some(swatch(UTILIZATION_COLOR)),
        percent(u.utilization),
    )];
    entries.extend(u.frequency.map(|hz| {
        legend_entry(
            "Speed",
            Some(line_swatch(SPEED_COLOR)),
            format_frequency(hz),
        )
    }));
    entries
}

/// The key figures, and utilization over the last minutes with the clock speed
/// as a line (a share of the highest speed, on the same 0–100 % scale).
fn utilization_panel(
    view: &mut NpuView,
    frame: &Frame,
    npu: &NpuInfo,
    several: bool,
    cx: &mut Context<NpuView>,
) -> Div {
    let latest = frame.latest(npu).unwrap_or_default();
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat("Utilization", percent(latest.utilization)))
        .children(
            latest
                .frequency
                .map(|hz| stat("Speed", format_frequency(hz))),
        )
        .children(
            npu.max_frequency
                .map(|hz| stat("Maximum speed", format_frequency(hz))),
        )
        .child(stat("Memory in use", format_bytes(latest.memory())));
    let Some(newest) = frame.history.points().last() else {
        return panel()
            .child(heading(title("Utilization", npu, several)))
            .child(stats);
    };
    let chart_id = Chart::Utilization(npu.id);
    let bounds = view.chart_bounds(chart_id);
    let id = npu.id;
    let utilization = runs(&frame.history, |p| {
        let u = p.usage.npu(id)?;
        Some([(u.utilization * SCALE).round() as u64])
    });
    let hovered = view.hovered_point(chart_id, &frame.history);
    let chart = div()
        .id(("npu-utilization", npu.id as usize))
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
        .child(
            line_overlay(
                speed_runs(&frame.history, npu),
                SPEED_COLOR,
                theme::panel(),
                CHART_PER_PX,
            )
            .absolute()
            .inset_0(),
        )
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, newest.at);
            let u = p.usage.npu(id).copied().unwrap_or_default();
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                utilization_entries(&u),
                from_right,
                bounds.width(),
            ))
        });
    panel()
        .child(header(
            title("Utilization", npu, several),
            utilization_entries(&latest),
        ))
        .child(stats)
        .child(chart_with_axes(
            y_labels(|f| percent((f * 100.) as f32)),
            chart,
        ))
        .when(npu.max_frequency.is_some(), |d| {
            d.child(muted(
                "The speed line is drawn as a share of the maximum speed, on the same \
                 scale as utilization.",
            ))
        })
}

/// Dedicated and shared memory of a point, as stacked (shared on top).
fn memory_entries(u: &NpuUse, dedicated: bool) -> Vec<Div> {
    let mut entries = vec![legend_entry(
        "Shared",
        Some(swatch(SHARED_COLOR)),
        format_bytes(u.shared),
    )];
    if dedicated {
        entries.push(legend_entry(
            "Dedicated",
            Some(swatch(DEDICATED_COLOR)),
            format_bytes(u.dedicated),
        ));
    }
    entries
}

/// Memory the NPU's work holds over the last minutes: its own (dedicated), if it
/// has any, under system memory it shares.
fn memory_panel(
    view: &mut NpuView,
    frame: &Frame,
    npu: &NpuInfo,
    several: bool,
    cx: &mut Context<NpuView>,
) -> Div {
    let latest = frame.latest(npu).unwrap_or_default();
    let has_dedicated = npu.dedicated_memory > 0;
    let mut stats = div().flex().flex_wrap().gap_x_10().gap_y_3();
    stats = stats.child(stat(
        "Shared memory",
        if npu.shared_memory > 0 {
            format!(
                "{} of {}",
                format_bytes(latest.shared),
                format_bytes(npu.shared_memory)
            )
        } else {
            format_bytes(latest.shared)
        },
    ));
    if has_dedicated {
        stats = stats.child(stat(
            "Dedicated memory",
            format!(
                "{} of {}",
                format_bytes(latest.dedicated),
                format_bytes(npu.dedicated_memory)
            ),
        ));
    }
    let Some(newest) = frame.history.points().last() else {
        return panel()
            .child(heading(title("Memory", npu, several)))
            .child(stats);
    };
    let chart_id = Chart::Memory(npu.id);
    let bounds = view.chart_bounds(chart_id);
    let id = npu.id;
    let memory = runs(&frame.history, |p| {
        let u = p.usage.npu(id)?;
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
    let hovered = view.hovered_point(chart_id, &frame.history);
    let chart = div()
        .id(("npu-memory", npu.id as usize))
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
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, newest.at);
            let u = p.usage.npu(id).copied().unwrap_or_default();
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                memory_entries(&u, has_dedicated),
                from_right,
                bounds.width(),
            ))
        });
    panel()
        .child(header(
            title("Memory", npu, several),
            memory_entries(&latest, has_dedicated),
        ))
        .child(stats)
        .child(chart_with_axes(
            y_labels(|f| format_bytes((max as f64 * f) as u64)),
            chart,
        ))
}

/// Each NPU's description.
fn details_panel(frame: &Frame) -> Div {
    panel()
        .child(heading(if frame.npus.len() > 1 {
            "NPU details"
        } else {
            "NPU"
        }))
        .children(frame.npus.iter().enumerate().map(|(i, npu)| {
            let mut items = vec![detail("Engines", npu.engines.to_string())];
            if let Some(hz) = npu.max_frequency {
                items.push(detail("Maximum speed", format_frequency(hz)));
            }
            items.push(detail(
                "Dedicated memory",
                if npu.dedicated_memory > 0 {
                    format_bytes(npu.dedicated_memory)
                } else {
                    "None (uses system memory)".into()
                },
            ));
            if npu.shared_memory > 0 {
                items.push(detail(
                    "Shared system memory",
                    format_bytes(npu.shared_memory),
                ));
            }
            if let Some(version) = &npu.driver_version {
                items.push(detail("Driver version", version.clone()));
            }
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(div().text_sm().child(npu.name.clone()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(items),
                )
        }))
        .child(muted(
            "Utilization is the share of time the NPU's engines ran work, averaged over \
             its engines, as Task Manager shows it. Shared memory is system RAM the \
             NPU's work holds; \"Shared system memory\" is how much of it Windows lets \
             the NPU use. See Applications › NPU for what each application uses.",
        ))
}
