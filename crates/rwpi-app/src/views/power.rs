//! Power view: the processor's power by part over time (energy meters), each
//! battery's charge and rate, and the thermal zones.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, ElementId, Entity, MouseMoveEvent, Pixels, Point,
    Stateful, Window,
};
use rwpi_data::collectors::power;
use rwpi_data::model::power::{
    chart_scale, format_time_left, format_watt_hours, format_watts, BatteryInfo, BatterySplit,
    BatteryUse, PowerHistory, PowerUsage, PowerUsePoint, RailKind,
};

use super::cpu::{
    detail, legend_entry, marker, stat, tooltip_box, CHART_HEIGHT, CHART_PER_PX, HEADER_HEIGHT,
};
use crate::{
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint, GRID_DIVISIONS},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    provider::{apps::AppPart, worker::Demand, AppsData, DataProvider, PowerData, Schedule},
    theme,
};

/// Width of the y-axis labels ("200 W").
const Y_LABEL_WIDTH: f32 = 44.;

const CORES_COLOR: u32 = theme::SERIES[0];
const GRAPHICS_COLOR: u32 = theme::SERIES[6];
const REST_COLOR: u32 = theme::SERIES[2];
const MEMORY_COLOR: u32 = theme::SERIES[3];
const DISCHARGE_COLOR: u32 = theme::SERIES[1];
const CHARGE_COLOR: u32 = theme::SERIES[5];
/// The battery's draw split: the processor's part as the Cores series, the rest
/// apart from discharge and charge.
const SPLIT_PROCESSOR_COLOR: u32 = theme::SERIES[0];
const SPLIT_REST_COLOR: u32 = theme::SERIES[4];

/// Charts are drawn in milliwatts.
const MILLI: f64 = 1000.;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Chart {
    Processor,
    /// A battery's, by index.
    Battery(usize),
}

pub struct PowerView {
    data: Entity<PowerData>,
    apps: Entity<AppsData>,
    /// The page is shown.
    active: bool,
    /// Windows' energy estimates, while shown (and the privileged calls run
    /// elevated: in this process or the RWPI service).
    energy: Option<Demand>,
    scroll: ScrollState,
    /// Where each chart was painted.
    bounds: HashMap<Chart, ChartBounds>,
    /// The chart under the mouse, and the mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

/// How often the view asks for Windows' energy estimate; E3 makes one about
/// once a minute, and asking costs one call to the trace.
const ENERGY_EVERY: Duration = Duration::from_secs(5);
/// Applications listed in the energy estimate, the most power first.
const TOP_APPLICATIONS: usize = 12;
/// Width of an application's row in the energy estimate, as the RAM view's.
const APPLICATION_WIDTH: f32 = 300.;

impl PowerView {
    /// Power is sampled as long as the app runs, for the charts and the
    /// toolbar's tab; the view adds only Windows' energy estimates, while shown.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).power.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        let apps = DataProvider::global(cx).apps.clone();
        // Where the privileged calls run is known only once the Applications
        // worker has connected (to the service, or not): look again whenever
        // it reports, so a page shown before that still gets the estimates.
        cx.observe(&apps, |view, _, cx| {
            if view.active {
                view.demand_energy(cx);
                cx.notify();
            }
        })
        .detach();
        Self {
            data,
            apps,
            active: false,
            energy: None,
            scroll: ScrollState::default(),
            bounds: HashMap::new(),
            hover: None,
        }
    }

    /// Asks for Windows' energy estimates while shown; they need administrator
    /// rights, so only where the privileged calls have them.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.demand_energy(cx);
    }

    /// Holds the energy demand while shown and the calls run elevated.
    fn demand_energy(&mut self, cx: &mut Context<Self>) {
        let wanted = self.active && self.apps.read(cx).elevated();
        if wanted == self.energy.is_some() {
            return;
        }
        self.energy = wanted.then(|| {
            self.apps
                .read(cx)
                .demand(AppPart::Energy, Schedule::Every(ENERGY_EVERY))
        });
    }

    fn chart_bounds(&mut self, chart: Chart) -> ChartBounds {
        self.bounds.entry(chart).or_default().clone()
    }

    fn hovered(&self, history: &PowerHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds.get(&chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    fn hovered_point<'a>(
        &self,
        chart: Chart,
        history: &'a PowerHistory,
    ) -> Option<&'a PowerUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(element: Stateful<Div>, chart: Chart, cx: &mut Context<PowerView>) -> Stateful<Div> {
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

fn from_right(p: &PowerUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<PowerHistory>,
    batteries: Arc<Vec<BatteryInfo>>,
}

impl Frame {
    fn latest(&self) -> Option<&PowerUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

impl crate::views::MinSize for PowerView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for PowerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = Frame {
            history: data.history(),
            batteries: data.batteries(),
        };
        let content = match frame.latest() {
            None if !data.present() => {
                muted("This computer reports no energy meters and no battery.").into_any_element()
            }
            None => muted("Collecting power data…").into_any_element(),
            Some(latest) => {
                let latest = latest.clone();
                let mut panels = Vec::new();
                if latest.breakdown().is_some() {
                    panels.push(processor_panel(self, &frame, &latest, cx));
                }
                for (i, info) in frame.batteries.iter().enumerate() {
                    panels.push(battery_panel(self, &frame, i, info, cx));
                }
                panels.push(energy_panel(self, cx));
                if let Some(thermal) = thermal_panel(&latest) {
                    panels.push(thermal);
                }
                div()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(panels)
                    .into_any_element()
            }
        };
        scroll_y(
            "power-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// Stacked points of the history's runs with `values` picking them; a point
/// without values breaks the run.
fn runs<const N: usize>(
    history: &PowerHistory,
    values: impl Fn(&PowerUsePoint) -> Option<[u64; N]>,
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

/// The top of a chart (milliwatts) for the highest stack in the shown part.
fn scale_of<const N: usize>(runs: &[Vec<StackedPoint<N>>], bounds: &ChartBounds) -> u64 {
    let shown = bounds.width().map(|w| CHART_PER_PX.mul_f32(f32::from(w)));
    let highest = runs
        .iter()
        .flatten()
        .filter(|p| shown.is_none_or(|shown| p.age <= shown))
        .map(|p| p.values.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    (chart_scale(highest as f64 / MILLI) * MILLI) as u64
}

/// Labels of a chart's grid lines, from 0 at the bottom to `top` watts at the top.
fn y_labels(top: f64) -> Div {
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
            let watts = top * fraction;
            div()
                .absolute()
                .right_0()
                .top(px(CHART_HEIGHT * (1. - fraction as f32) - label_height / 2.))
                .line_height(px(label_height))
                .whitespace_nowrap()
                .child(if watts == 0. {
                    "0".to_string()
                } else if watts.fract() != 0. {
                    format!("{watts:.1} W")
                } else {
                    format!("{watts:.0} W")
                })
        }))
}

/// A chart's hover tooltip with `entries`, beside the marker `from_right` pixels
/// from the right edge of a chart `width` wide.
fn chart_tooltip(
    p: &PowerUsePoint,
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

/// The parts of the processor's power a reading has, as charted (bottom up).
fn processor_entries(usage: &PowerUsage) -> Vec<Div> {
    let Some(b) = usage.breakdown() else {
        return Vec::new();
    };
    let mut entries = vec![legend_entry(
        "Cores",
        Some(swatch(CORES_COLOR)),
        format_watts(b.cores),
    )];
    if usage.of(RailKind::Graphics).is_some() {
        entries.push(legend_entry(
            "Graphics",
            Some(swatch(GRAPHICS_COLOR)),
            format_watts(b.graphics),
        ));
    }
    entries.push(legend_entry(
        "Rest of package",
        Some(swatch(REST_COLOR)),
        format_watts(b.rest_of_package),
    ));
    if usage.of(RailKind::Memory).is_some() {
        entries.push(legend_entry(
            "Memory",
            Some(swatch(MEMORY_COLOR)),
            format_watts(b.memory),
        ));
    }
    entries
}

/// The processor's power by part over the last minutes, from its energy
/// meters, and the key figures.
fn processor_panel(
    view: &mut PowerView,
    frame: &Frame,
    latest: &PowerUsage,
    cx: &mut Context<PowerView>,
) -> Div {
    let b = latest.breakdown().unwrap_or_default();
    let mut stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat("Total", format_watts(b.total())))
        .child(stat(
            "Package",
            format_watts(latest.of(RailKind::Package).unwrap_or(0.)),
        ))
        .child(stat("Cores", format_watts(b.cores)));
    if latest.of(RailKind::Graphics).is_some() {
        stats = stats.child(stat("Graphics", format_watts(b.graphics)));
    }
    if latest.of(RailKind::Memory).is_some() {
        stats = stats.child(stat("Memory", format_watts(b.memory)));
    }
    if let Some(platform) = latest.of(RailKind::Platform) {
        stats = stats.child(stat("Platform", format_watts(platform)));
    }
    let newest = frame.history.points().last().map(|p| p.at);
    let bounds = view.chart_bounds(Chart::Processor);
    let parts = runs(&frame.history, |p| {
        let b = p.usage.breakdown()?;
        Some([b.cores, b.graphics, b.rest_of_package, b.memory].map(|w| (w * MILLI) as u64))
    });
    let max = scale_of(&parts, &bounds);
    let hovered = view.hovered_point(Chart::Processor, &frame.history);
    let chart = div()
        .id("power-processor")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, Chart::Processor, cx)
        .child(
            stacked_area(
                parts,
                [
                    Some(CORES_COLOR),
                    Some(GRAPHICS_COLOR),
                    Some(REST_COLOR),
                    Some(MEMORY_COLOR),
                ],
                max,
                CHART_PER_PX,
                bounds.clone(),
            )
            .size_full(),
        )
        .when_some(hovered.zip(newest), |chart, (p, newest)| {
            let from_right = from_right(p, newest);
            let mut entries = vec![legend_entry(
                "Total",
                None,
                format_watts(p.usage.total().unwrap_or(0.)),
            )];
            entries.extend(processor_entries(&p.usage));
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                entries,
                from_right,
                bounds.width(),
            ))
        });
    panel()
        .child(header("Processor".into(), processor_entries(latest)))
        .child(stats)
        .child(chart_with_axes(y_labels(max as f64 / MILLI), chart))
        .child(muted(
            "From the processor's energy counters (RAPL): the package (cores, graphics \
             and the rest of the chip: caches, memory controller, media and display \
             engines, NPU) and, where reported, the memory. The display, storage, \
             Wi-Fi and the rest of the machine are not measured; on battery, the \
             battery's discharge rate covers the whole machine.",
        ))
}

/// A point's battery figures, as stacked: with the split, what the
/// processor and memory took and the rest of the machine (2-minute averages);
/// without it, the battery's discharge or charge rate.
fn battery_entries(split: Option<BatterySplit>, u: &BatteryUse) -> Vec<Div> {
    match split {
        Some(split) => vec![
            legend_entry(
                "Processor & memory, 2 min",
                Some(swatch(SPLIT_PROCESSOR_COLOR)),
                format_watts(split.processor),
            ),
            legend_entry(
                "Rest of machine, 2 min",
                Some(swatch(SPLIT_REST_COLOR)),
                format_watts(split.rest()),
            ),
        ],
        None => vec![
            legend_entry(
                "Discharging",
                Some(swatch(DISCHARGE_COLOR)),
                format_watts(u.discharge()),
            ),
            legend_entry(
                "Charging",
                Some(swatch(CHARGE_COLOR)),
                format_watts(u.charge_rate()),
            ),
        ],
    }
}

/// A battery's charge, state and rate, its rate over the last minutes (split
/// into the processor's part and the rest while it is the only battery and
/// discharging), and its description.
fn battery_panel(
    view: &mut PowerView,
    frame: &Frame,
    index: usize,
    info: &BatteryInfo,
    cx: &mut Context<PowerView>,
) -> Div {
    let title = if frame.batteries.len() > 1 {
        format!("Battery {}", index + 1)
    } else {
        "Battery".into()
    };
    // The split is of the whole machine's draw: shown with one battery only.
    let only = frame.batteries.len() == 1;
    let split_of = |p: &PowerUsePoint| p.split.filter(|_| only);
    let newest_point = frame.history.points().last();
    let latest_split = newest_point.and_then(split_of);
    let latest = frame
        .latest()
        .and_then(|u| u.batteries.get(index))
        .copied()
        .unwrap_or_default();
    let mut stats = div().flex().flex_wrap().gap_x_10().gap_y_3();
    if let Some(level) = latest.level() {
        stats = stats.child(stat("Charge", format!("{:.0}%", level * 100.)));
    }
    stats = stats.child(stat(
        "State",
        if latest.critical {
            format!("{}, critical", latest.state())
        } else {
            latest.state().to_string()
        },
    ));
    if let Some(rate) = latest.rate {
        stats = stats.child(stat("Rate now", format_watts(rate.abs())));
    }
    // Averages over a window, apart from the figures of the moment: they add
    // up to the battery's average, not to its rate now.
    let split_stats = latest_split.map(|split| {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(muted(
                "Over the last 2 minutes (the energy counters' 2 minutes ending 40 s \
                 earlier, as the battery reports late):",
            ))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_10()
                    .gap_y_3()
                    .child(stat("Battery delivered", format_watts(split.battery)))
                    .child(stat("Processor & memory", format_watts(split.processor)))
                    .child(stat("Rest of machine", format_watts(split.rest()))),
            )
    });
    if let Some(left) = latest.time_to_empty() {
        stats = stats.child(stat("Time left", format_time_left(left)));
    }
    if let Some(left) = latest.time_to_full() {
        stats = stats.child(stat("Time to full", format_time_left(left)));
    }
    if let Some(volts) = latest.voltage {
        stats = stats.child(stat("Voltage", format!("{volts:.2} V")));
    }

    let chart_id = Chart::Battery(index);
    let newest = newest_point.map(|p| p.at);
    let bounds = view.chart_bounds(chart_id);
    let rates = runs(&frame.history, |p| {
        let b = p.usage.batteries.get(index)?;
        b.rate?;
        let watts = match split_of(p) {
            Some(split) => [split.processor, split.rest(), 0., 0.],
            None => [0., 0., b.discharge(), b.charge_rate()],
        };
        Some(watts.map(|w| (w * MILLI) as u64))
    });
    let has_rate = !rates.is_empty();
    let max = scale_of(&rates, &bounds);
    let hovered = view.hovered_point(chart_id, &frame.history);
    let chart = div()
        .id(("power-battery", index))
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, chart_id, cx)
        .child(
            stacked_area(
                rates,
                [
                    Some(SPLIT_PROCESSOR_COLOR),
                    Some(SPLIT_REST_COLOR),
                    Some(DISCHARGE_COLOR),
                    Some(CHARGE_COLOR),
                ],
                max,
                CHART_PER_PX,
                bounds.clone(),
            )
            .size_full(),
        )
        .when_some(hovered.zip(newest), |chart, (p, newest)| {
            let from_right = from_right(p, newest);
            let u = p.usage.batteries.get(index).copied().unwrap_or_default();
            let mut entries = battery_entries(split_of(p), &u);
            if split_of(p).is_some() {
                entries.push(legend_entry("Rate", None, format_watts(u.discharge())));
            }
            chart.child(marker(from_right)).child(chart_tooltip(
                p,
                entries,
                from_right,
                bounds.width(),
            ))
        });

    let mut details = Vec::new();
    if !info.name.is_empty() {
        details.push(detail("Name", info.name.clone()));
    }
    if !info.manufacturer.is_empty() {
        details.push(detail("Manufacturer", info.manufacturer.clone()));
    }
    if !info.chemistry.is_empty() {
        details.push(detail("Chemistry", info.chemistry_name()));
    }
    if let Some(charge) = latest.charge.filter(|_| info.full > 0) {
        details.push(detail(
            "Charge",
            format!(
                "{} of {}",
                format_watt_hours(charge),
                format_watt_hours(info.full)
            ),
        ));
    }
    if info.designed > 0 {
        details.push(detail("Design capacity", format_watt_hours(info.designed)));
    }
    if info.full > 0 {
        details.push(detail("Full charge capacity", format_watt_hours(info.full)));
    }
    if let Some(health) = info.health() {
        details.push(detail("Health", format!("{:.0}% of design", health * 100.)));
    }
    if let Some(cycles) = info.cycles {
        details.push(detail("Charge cycles", cycles.to_string()));
    }

    panel()
        .child(header(
            title,
            if has_rate {
                battery_entries(latest_split, &latest)
            } else {
                Vec::new()
            },
        ))
        .child(stats)
        .children(split_stats)
        .when(has_rate, |d| {
            d.child(chart_with_axes(y_labels(max as f64 / MILLI), chart))
        })
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_10()
                .gap_y_2()
                .children(details),
        )
        .child(muted(
            "On battery, the discharge rate is what the whole machine draws; the \
             battery reports it smoothed, about 40 s late. After 2 minutes and 40 \
             seconds on battery, the chart splits it: processor & memory (the energy \
             counters, averaged over 2 minutes, 40 s earlier) and the rest of the \
             machine (display, voltage regulators, storage, Wi-Fi, …), both 2-minute \
             averages. Plugged in, the rate is what goes into the battery, not what \
             the machine draws.",
        ))
}

/// Windows' energy estimate (the Energy Estimation Engine): its power by
/// component and the applications using the most; or what it needs
/// (administrator rights or the RWPI service), or that it is on its way.
fn energy_panel(view: &PowerView, cx: &Context<PowerView>) -> Div {
    let apps = view.apps.read(cx);
    if !apps.elevated() {
        return panel()
            .child(heading("Windows' energy estimate"))
            .child(muted(
                "Windows estimates the power of the display, network, disk and each \
             application (the Energy Estimation Engine). Reading it needs \
             administrator rights: restart as administrator, or install the RWPI \
             service (Settings › Service).",
            ));
    }
    let Some(part) = apps.energy() else {
        return panel()
            .child(heading("Windows' energy estimate"))
            .child(muted(
                "Waiting for Windows' next estimate (about once a minute)…",
            ));
    };
    let estimate = &part.value;
    let cycle = &estimate.cycle;
    let c = cycle.components();
    let arrived =
        power::local_time().earlier_by(Instant::now().saturating_duration_since(part.taken));
    let mut stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat("Cores", format_watts(c.cpu)))
        .child(stat("Graphics", format_watts(c.gpu)))
        .child(stat("Display", format_watts(c.display)))
        .child(stat("Network", format_watts(c.network)))
        .child(stat("Disk", format_watts(c.disk)));
    for (label, watts) in [
        ("NPU", c.npu),
        ("Mobile broadband", c.mbb),
        ("Losses", c.loss),
        ("Other", c.other),
    ] {
        if watts > 0. {
            stats = stats.child(stat(label, format_watts(watts)));
        }
    }
    if let Some(unknown) = estimate.unknown.and_then(|u| u.watts()) {
        stats = stats.child(stat("Unattributed", format_watts(unknown)));
    }
    let ms = cycle.duration_ms.max(1) as f64;
    let all = cycle.applications();
    let mut applications: Vec<Stateful<Div>> = all
        .iter()
        .take(TOP_APPLICATIONS)
        .enumerate()
        .map(|(i, (record, watts))| {
            let mut tip = format!("{}\n{}", record.app, format_watts(*watts));
            for (label, mj) in [
                ("CPU", record.cpu),
                ("GPU", record.gpu),
                ("Display", record.display),
                ("Network", record.network),
                ("Disk", record.disk),
                ("NPU", record.npu),
            ] {
                if mj > 0 {
                    tip.push_str(&format!("\n{label}: {}", format_watts(mj as f64 / ms)));
                }
            }
            application_row(("energy-app", i), record.name().to_string(), *watts)
                .tooltip(tooltip::text(tip))
        })
        .collect();
    let rest = all.len().saturating_sub(TOP_APPLICATIONS);
    if rest > 0 {
        let rest_watts = all.iter().skip(TOP_APPLICATIONS).map(|(_, w)| w).sum();
        applications.push(application_row(
            "energy-rest",
            format!("{rest} more applications"),
            rest_watts,
        ));
    }
    panel()
        .child(header("Windows' energy estimate".into(), Vec::new()))
        .child(muted(format!(
            "Over {:.0} s, received {arrived}",
            cycle.duration_ms as f64 / 1000.
        )))
        .child(stats)
        .when(!applications.is_empty(), |d| {
            d.child(div().text_sm().child("Applications")).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_10()
                    .gap_y_1()
                    .children(applications),
            )
        })
        .child(muted(
            "Windows' own estimate (the Energy Estimation Engine), made about once \
                 a minute: cores and graphics are the energy counters' figures shared \
                 out by processor time; display, network and disk are models (the \
                 display's from its brightness, charged to the application in front). \
                 \"Unattributed\" is what the battery delivered beyond the estimates, \
                 reported now and then on battery.",
        ))
}

/// One application of the energy estimate, as the RAM view lists programs: its
/// name (cut short if long) and power, at a fixed width so the figures line up.
fn application_row(id: impl Into<ElementId>, name: String, watts: f64) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(APPLICATION_WIDTH))
        .flex()
        .justify_between()
        .gap_3()
        .text_sm()
        .child(
            div()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(rgb(theme::text_muted()))
                .child(name),
        )
        .child(div().flex_none().child(format_watts(watts)))
}

/// Thermal zones; `None` without one.
fn thermal_panel(latest: &PowerUsage) -> Option<Div> {
    if latest.thermal.is_empty() {
        return None;
    }
    let zones = latest.thermal.iter().map(|zone| {
        let mut value = format!("{:.1} °C", zone.celsius);
        if let Some(limit) = zone.passive_limit.filter(|&l| l < 100.) {
            value.push_str(&format!(", limited to {limit:.0}%"));
        }
        if zone.throttle_reasons != 0 {
            value.push_str(", throttling");
        }
        detail(zone.name.trim_start_matches('\\').to_string(), value)
    });
    Some(
        panel()
            .child(heading("Thermal zones"))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_10()
                    .gap_y_2()
                    .children(zones),
            )
            .child(muted(
                "Thermal zones are the firmware's (ACPI): where on the board each \
                 sits is not reported. \"Limited\" is how far passive cooling lets the \
                 processors run.",
            )),
    )
}
