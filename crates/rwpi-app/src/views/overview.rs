//! Overview: every device at a glance, laid out as Task Manager's Performance
//! page. On the left, a list with a small chart and the current figures of
//! the system, the processor, memory, each disk, network adapter, GPU and NPU,
//! Bluetooth and power; on the right, the selected one's chart and key figures,
//! with a link to its own view. The System entry describes Windows (edition,
//! build, Windows Update) and the machine.
//!
//! Everything shown comes from the providers' chart histories, which are
//! sampled anyway; while the view is shown it adds the disks' and adapters'
//! full samples (their names) and, for the selected entry only, the CPU's full
//! samples (process counts) or memory snapshots (commit, pools).

use std::time::Duration;

use gpui::{
    div, prelude::*, px, rgb, svg, AnyElement, App, Context, Div, EventEmitter, FontWeight,
    SharedString, Window,
};
use rwpi_data::collectors::{cpu::cpu_info, power, system, updates};
use rwpi_data::model::bluetooth::bluetooth_version;
use rwpi_data::model::cpu::{format_count, format_mhz, format_uptime, CpuInfo};
use rwpi_data::model::disk::{self, format_rate, format_response};
use rwpi_data::model::gpu::format_temperature;
use rwpi_data::model::history::{History, Timed};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{self, format_bits, Throughput};
use rwpi_data::model::npu::format_frequency;
use rwpi_data::model::power::{self as power_model, format_time_left, format_watts};
use rwpi_data::model::system::{RestartReason, SystemInfo, UpdateStatus};
use rwpi_data::provider::channel;

use crate::{
    assets::OVERVIEW_ICON,
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint},
        scrollbar::{scroll_y, ScrollState},
        widgets::{heading, muted, panel},
    },
    provider::{worker::Demand, DataProvider, Schedule},
    settings::Settings,
    theme,
    views::cpu::{detail, stat, CHART_PER_PX},
};

/// Width of the device list.
const LIST_WIDTH: f32 = 272.;
/// An entry's small chart.
const SPARK_WIDTH: f32 = 72.;
const SPARK_HEIGHT: f32 = 50.;
/// Time per pixel of the small charts: a minute and a bit across, as Task
/// Manager's.
const SPARK_PER_PX: Duration = Duration::from_secs(1);
const CHART_HEIGHT: f32 = 260.;
/// Charts take integers: percentages in hundredths, watts in hundredths.
const SCALE: f64 = 100.;
const PERCENT_MAX: u64 = 100 * SCALE as u64;

const CPU_COLOR: u32 = theme::SERIES[0];
const MEMORY_COLOR: u32 = theme::SERIES[6];
const DISK_COLOR: u32 = theme::SERIES[5];
const NETWORK_COLOR: u32 = theme::SERIES[4];
/// Sent, stacked over received.
const NETWORK_SENT_COLOR: u32 = theme::SERIES[1];
const GPU_COLOR: u32 = theme::SERIES[2];
const NPU_COLOR: u32 = theme::SERIES[3];
const BLUETOOTH_COLOR: u32 = theme::SERIES[0];
const POWER_COLOR: u32 = theme::SERIES[3];

/// What the list shows, and what is selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    System,
    Cpu,
    Memory,
    /// By disk number.
    Disk(u32),
    /// By adapter LUID.
    Network(u64),
    /// By adapter id.
    Gpu(u64),
    Npu(u64),
    Bluetooth,
    Power,
}

/// A view the Overview links to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
    Npu,
    Bluetooth,
    Power,
}

impl Target {
    fn label(self) -> &'static str {
        match self {
            Target::Cpu => "Open the CPU view",
            Target::Memory => "Open the RAM view",
            Target::Disk => "Open the Disk view",
            Target::Network => "Open the Network view",
            Target::Gpu => "Open the GPU view",
            Target::Npu => "Open the NPU view",
            Target::Bluetooth => "Open the Bluetooth view",
            Target::Power => "Open the Power view",
        }
    }
}

/// Asks the root view to show `Target`'s view.
pub struct Open(pub Target);

/// A chart: bands (one, or two stacked) from the bottom up, `max` at the top.
struct Chart {
    runs: Vec<Vec<StackedPoint<2>>>,
    colors: [Option<u32>; 2],
    max: u64,
    /// What it shows ("% Utilization") and its top ("100%").
    label: &'static str,
    top: String,
}

/// One entry of the list.
struct Entry {
    item: Item,
    title: String,
    lines: Vec<String>,
    /// The entry's chart; the System entry has its icon instead.
    chart: Option<Chart>,
    /// The chart's frame.
    color: u32,
}

/// The selected entry's page.
struct Page {
    title: String,
    /// Model or name, at the header's right end.
    name: Option<String>,
    chart: Option<Chart>,
    stats: Vec<(&'static str, String)>,
    facts: Vec<(String, String)>,
    open: Option<Target>,
}

/// Windows Update's state as the view knows it.
#[derive(Default)]
struct Updates {
    status: UpdateStatus,
    /// The history is being read (once, when the view is first shown).
    reading_history: bool,
    /// A search for pending updates runs.
    searching: bool,
    error: Option<String>,
}

pub struct OverviewView {
    system: SystemInfo,
    cpu_info: Option<CpuInfo>,
    restart: Vec<RestartReason>,
    updates: Updates,
    selected: Item,
    /// Demands held while the view is shown: the disks' and adapters' full
    /// samples (their names), and the selected entry's details.
    demands: Vec<Demand>,
    active: bool,
    list_scroll: ScrollState,
    page_scroll: ScrollState,
    /// Where the page's chart was painted: its width sets the network scale.
    chart_bounds: ChartBounds,
}

impl EventEmitter<Open> for OverviewView {}

impl OverviewView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let p = DataProvider::global(cx);
        let (cpu, memory, disk, network) = (
            p.cpu.clone(),
            p.memory.clone(),
            p.disk.clone(),
            p.network.clone(),
        );
        let (gpu, npu, bluetooth, power) = (
            p.gpu.clone(),
            p.npu.clone(),
            p.bluetooth.clone(),
            p.power.clone(),
        );
        cx.observe(&cpu, |_, _, cx| cx.notify()).detach();
        cx.observe(&memory, |_, _, cx| cx.notify()).detach();
        cx.observe(&disk, |_, _, cx| cx.notify()).detach();
        cx.observe(&network, |_, _, cx| cx.notify()).detach();
        cx.observe(&gpu, |_, _, cx| cx.notify()).detach();
        cx.observe(&npu, |_, _, cx| cx.notify()).detach();
        cx.observe(&bluetooth, |_, _, cx| cx.notify()).detach();
        cx.observe(&power, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Settings>(|view, cx| {
            if view.active {
                view.demand(cx);
            }
        })
        .detach();
        Self {
            system: system::system_info(),
            cpu_info: cpu_info()
                .inspect_err(|e| tracing::warn!("processor information unavailable: {e:#}"))
                .ok(),
            restart: Vec::new(),
            updates: Updates::default(),
            selected: Item::System,
            demands: Vec::new(),
            active: false,
            list_scroll: ScrollState::default(),
            page_scroll: ScrollState::default(),
            chart_bounds: ChartBounds::default(),
        }
    }

    /// Samples beyond the charts only while shown. Showing it reads again
    /// whether Windows waits for a restart, and the first time Windows
    /// Update's history.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.active {
            return;
        }
        self.active = active;
        if !active {
            self.demands.clear();
            return;
        }
        self.restart = system::restart_pending();
        self.demand(cx);
        if self.updates.status.last_installed.is_none() && !self.updates.reading_history {
            self.updates.reading_history = true;
            self.run_update_query(
                updates::last_installed,
                |updates, result| {
                    updates.reading_history = false;
                    match result {
                        Ok(last) => updates.status.last_installed = last,
                        Err(e) => tracing::warn!("cannot read Windows Update's history: {e:#}"),
                    }
                },
                cx,
            );
        }
    }

    /// The demands for what is shown, at the speeds set in Settings.
    fn demand(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        let every = |speed: crate::settings::UpdateSpeed| Schedule::Every(speed.interval());
        let (disk, network, cpu, memory) = (
            every(settings.disk_update),
            every(settings.network_update),
            every(settings.cpu_update),
            every(settings.system_update),
        );
        let provider = DataProvider::global(cx);
        let mut demands = vec![
            provider.disk.read(cx).demand_samples(disk),
            provider.network.read(cx).demand_samples(network),
        ];
        match self.selected {
            Item::Cpu => demands.push(provider.cpu.read(cx).demand_samples(cpu)),
            Item::Memory => demands.push(provider.memory.read(cx).demand_snapshots(memory)),
            _ => {}
        }
        self.demands = demands;
    }

    fn select(&mut self, item: Item, cx: &mut Context<Self>) {
        if item == self.selected {
            return;
        }
        self.selected = item;
        if self.active {
            self.demand(cx);
        }
        cx.notify();
    }

    /// Searches for updates Windows Update knows of and has not installed: on
    /// the user's request, since it takes seconds.
    fn search_updates(&mut self, cx: &mut Context<Self>) {
        if self.updates.searching {
            return;
        }
        self.updates.searching = true;
        self.updates.error = None;
        cx.notify();
        self.run_update_query(
            updates::pending,
            |updates, result| {
                updates.searching = false;
                match result {
                    Ok(pending) => updates.status.pending = Some(pending),
                    Err(e) => {
                        tracing::warn!("cannot search for updates: {e:#}");
                        updates.error = Some(format!("{e:#}"));
                    }
                }
            },
            cx,
        );
    }

    /// Runs `query` on a thread of its own (it initializes COM there and may
    /// block for seconds) and hands its result to `done` on the UI thread.
    fn run_update_query<T: Send + 'static>(
        &self,
        query: fn() -> anyhow::Result<T>,
        done: impl FnOnce(&mut Updates, anyhow::Result<T>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let (tx, rx) = channel::channel();
        let spawned = std::thread::Builder::new()
            .name("windows-update".into())
            .spawn(move || {
                let _ = tx.send(query());
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot start the Windows Update query: {e}");
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = match rx.recv().await {
                Some(mut results) => results.pop(),
                None => None,
            };
            let result = result.unwrap_or_else(|| Err(anyhow::anyhow!("the query ended")));
            let _ = this.update(cx, |this, cx| {
                done(&mut this.updates, result);
                cx.notify();
            });
        })
        .detach();
    }
}

impl crate::views::MinSize for OverviewView {
    fn min_size(&self, _cx: &App) -> gpui::Size<gpui::Pixels> {
        // The list and a page narrow enough for a column of figures.
        gpui::size(px(LIST_WIDTH + 380.), px(320.))
    }
}

impl Render for OverviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entries = entries(self, cx);
        // An entry that went away (adapter disconnected) leaves the System page.
        if !entries.iter().any(|e| e.item == self.selected) {
            self.selected = Item::System;
            if self.active {
                self.demand(cx);
            }
        }
        let selected = self.selected;
        let list = div().flex().flex_col().gap_1().p_2().children(
            entries
                .into_iter()
                .map(|entry| list_entry(entry, selected, cx)),
        );
        let page = match selected {
            Item::System => system_page(self, cx),
            item => match device_page(self, item, cx) {
                Some(page) => render_page(page, self.chart_bounds.clone(), cx),
                None => div()
                    .text_color(rgb(theme::text_muted()))
                    .child("Collecting data…")
                    .into_any_element(),
            },
        };
        div()
            .size_full()
            .flex()
            .child(
                div()
                    .flex_none()
                    .w(px(LIST_WIDTH))
                    .h_full()
                    .border_r_1()
                    .border_color(rgb(theme::border()))
                    .child(scroll_y("overview-list", &self.list_scroll, list).size_full()),
            )
            .child(
                div().flex_1().min_w(px(0.)).h_full().child(
                    scroll_y(
                        "overview-page",
                        &self.page_scroll,
                        div().p_5().flex().flex_col().gap_4().child(page),
                    )
                    .size_full(),
                ),
            )
    }
}

/// Stacked points of `history`'s runs, ending no more than `span` before its
/// newest point (`None`: all of them); `values` gives a point's bands, and a
/// point without them breaks the run as a gap does.
fn runs<P: Timed>(
    history: &History<P>,
    span: Option<Duration>,
    values: impl Fn(&P) -> Option<[u64; 2]>,
) -> Vec<Vec<StackedPoint<2>>> {
    let Some(latest) = history.points().last().map(Timed::at) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        let mut points = Vec::new();
        for p in run {
            let age = latest.saturating_duration_since(p.at());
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

/// The highest stack within `span` of the newest point (`None`: all).
fn highest(runs: &[Vec<StackedPoint<2>>], span: Option<Duration>) -> u64 {
    runs.iter()
        .flatten()
        .filter(|p| span.is_none_or(|span| p.age <= span))
        .map(|p| p.values.iter().sum())
        .max()
        .unwrap_or(0)
}

fn hundredths(percent: f64) -> u64 {
    (percent * SCALE).round().max(0.) as u64
}

fn percent(value: f64) -> String {
    format!("{value:.0}%")
}

/// How much history a chart of each size needs.
#[derive(Clone, Copy)]
enum Size {
    /// An entry's chart: a minute and a bit.
    Spark,
    /// The page's chart: all of it (it is as wide as the window allows), its
    /// scale over the `Duration` it was last painted wide.
    Page(Option<Duration>),
}

impl Size {
    fn span(self) -> Option<Duration> {
        match self {
            Size::Spark => Some(SPARK_PER_PX.mul_f32(SPARK_WIDTH) + Duration::from_secs(5)),
            Size::Page(_) => None,
        }
    }

    /// The span the scale is computed over.
    fn shown(self) -> Option<Duration> {
        match self {
            Size::Spark => self.span(),
            Size::Page(shown) => shown,
        }
    }
}

fn percent_chart(runs: Vec<Vec<StackedPoint<2>>>, color: u32, label: &'static str) -> Chart {
    Chart {
        runs,
        colors: [Some(color), None],
        max: PERCENT_MAX,
        label,
        top: "100%".into(),
    }
}

/// Received and sent stacked, in bits per second, on the Network view's scale.
fn traffic_chart(runs: Vec<Vec<StackedPoint<2>>>, size: Size) -> Chart {
    let max = network::chart_scale(highest(&runs, size.shown()) as f64);
    Chart {
        runs,
        colors: [Some(NETWORK_COLOR), Some(NETWORK_SENT_COLOR)],
        max,
        label: "Throughput",
        top: format_bits(max as f64),
    }
}

fn traffic_values(t: Throughput) -> [u64; 2] {
    [
        (t.received * 8.).round() as u64,
        (t.sent * 8.).round() as u64,
    ]
}

/// "S: 72.0 Kbps R: 56.0 Kbps", as Task Manager.
fn traffic_line(t: Throughput) -> String {
    format!(
        "S: {}  R: {}",
        format_bits(t.sent * 8.),
        format_bits(t.received * 8.)
    )
}

fn cpu_chart(size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).cpu.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some([hundredths(p.total.usage.into()), 0])
    });
    percent_chart(runs, CPU_COLOR, "% Utilization")
}

fn memory_chart(size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).memory.read(cx).history();
    let usable = history
        .points()
        .last()
        .map_or(1, |p| p.in_use + p.cache + p.free);
    let runs = runs(&history, size.span(), |p| Some([p.in_use, 0]));
    Chart {
        runs,
        colors: [Some(MEMORY_COLOR), None],
        max: usable,
        label: "Memory in use",
        top: format_bytes(usable),
    }
}

fn disk_chart(number: u32, size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).disk.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some([hundredths(p.usage.disk(number)?.active.into()), 0])
    });
    percent_chart(runs, DISK_COLOR, "Active time")
}

fn network_chart(luid: u64, size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).network.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some(traffic_values(p.adapter(luid)?))
    });
    traffic_chart(runs, size)
}

fn gpu_chart(id: u64, size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).gpu.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some([hundredths(p.usage.gpu(id)?.busiest().into()), 0])
    });
    percent_chart(runs, GPU_COLOR, "Busiest engine")
}

fn npu_chart(id: u64, size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).npu.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some([hundredths(p.usage.npu(id)?.utilization.into()), 0])
    });
    percent_chart(runs, NPU_COLOR, "% Utilization")
}

fn bluetooth_chart(size: Size, cx: &App) -> Chart {
    let history = DataProvider::global(cx).bluetooth.read(cx).history();
    let runs = runs(&history, size.span(), |p| {
        Some(traffic_values(p.usage.total()))
    });
    let mut chart = traffic_chart(runs, size);
    chart.colors = [Some(BLUETOOTH_COLOR), Some(NETWORK_SENT_COLOR)];
    chart
}

/// The processor's and memory's power where energy meters report it, else the
/// battery's discharge.
fn power_chart(size: Size, cx: &App) -> Chart {
    let data = DataProvider::global(cx).power.read(cx);
    let history = data.history();
    let meters = data.usage().is_some_and(|u| u.total().is_some());
    let runs = runs(&history, size.span(), |p| {
        let watts = if meters {
            p.usage.total()?
        } else {
            p.usage.battery_draw()?.max(0.)
        };
        Some([hundredths(watts), 0])
    });
    let scale = power_model::chart_scale(highest(&runs, size.shown()) as f64 / SCALE);
    Chart {
        runs,
        colors: [Some(POWER_COLOR), None],
        max: hundredths(scale),
        label: if meters {
            "Processor & memory power"
        } else {
            "Battery discharge"
        },
        top: format_watts(scale),
    }
}

/// The list: System, CPU, memory, then what this machine has.
fn entries(view: &OverviewView, cx: &App) -> Vec<Entry> {
    let provider = DataProvider::global(cx);
    let mut entries = Vec::new();

    let system = &view.system;
    let mut lines: Vec<String> = [&system.display_version, &system.computer_name]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    if !view.restart.is_empty() {
        lines.push("Restart pending".into());
    }
    entries.push(Entry {
        item: Item::System,
        title: system.edition.clone().unwrap_or_else(|| "System".into()),
        lines,
        chart: None,
        color: theme::accent(),
    });

    let cpu = provider.cpu.read(cx);
    let mut cpu_line = cpu
        .total()
        .map(|l| percent(l.usage.into()))
        .unwrap_or_default();
    if let Some(mhz) = cpu.history().points().last().and_then(|p| p.mhz) {
        cpu_line = format!("{cpu_line}  {}", format_mhz(mhz));
    }
    entries.push(Entry {
        item: Item::Cpu,
        title: "CPU".into(),
        lines: vec![cpu_line],
        chart: Some(cpu_chart(Size::Spark, cx)),
        color: CPU_COLOR,
    });

    let memory_line = provider.memory.read(cx).usage().map(|u| {
        let usable = u.in_use + u.cache + u.free;
        format!(
            "{} / {} ({})",
            format_bytes(u.in_use),
            format_bytes(usable),
            percent(u.in_use_share() * 100.)
        )
    });
    entries.push(Entry {
        item: Item::Memory,
        title: "Memory".into(),
        lines: memory_line.into_iter().collect(),
        chart: Some(memory_chart(Size::Spark, cx)),
        color: MEMORY_COLOR,
    });

    let disk = provider.disk.read(cx);
    let sample = disk.sample();
    for u in disk.usage().map(|u| u.disks.as_slice()).unwrap_or_default() {
        let info = sample.as_ref().and_then(|s| {
            s.disks
                .iter()
                .find_map(|(i, _)| i.as_ref().filter(|i| i.number == u.number))
        });
        let mut lines = Vec::new();
        if let Some(kind) = info.and_then(disk_kind) {
            lines.push(kind);
        }
        lines.push(percent(u.active.into()));
        entries.push(Entry {
            item: Item::Disk(u.number),
            title: info.map_or_else(|| format!("Disk {}", u.number), |i| i.name()),
            lines,
            chart: Some(disk_chart(u.number, Size::Spark, cx)),
            color: DISK_COLOR,
        });
    }

    let network = provider.network.read(cx);
    let sample = network.sample();
    for u in network
        .usage()
        .map(|u| u.adapters.as_slice())
        .unwrap_or_default()
    {
        let info = sample
            .as_ref()
            .and_then(|s| s.adapters.iter().find(|a| a.info.luid == u.luid))
            .map(|a| &a.info);
        let mut lines = Vec::new();
        if let Some(info) = info {
            lines.push(info.description.clone());
        }
        lines.push(traffic_line(u.throughput));
        entries.push(Entry {
            item: Item::Network(u.luid),
            title: info.map_or_else(|| "Network adapter".into(), |i| i.name.clone()),
            lines,
            chart: Some(network_chart(u.luid, Size::Spark, cx)),
            color: NETWORK_COLOR,
        });
    }

    let gpu = provider.gpu.read(cx);
    for (i, info) in gpu.gpus().iter().enumerate() {
        let use_ = gpu.usage().and_then(|u| u.gpu(info.id));
        let mut figure = use_
            .map(|u| percent(u.busiest().into()))
            .unwrap_or_default();
        if let Some(t) = use_.and_then(|u| u.sensors.temperature) {
            figure = format!("{figure}  ({})", format_temperature(t));
        }
        entries.push(Entry {
            item: Item::Gpu(info.id),
            title: format!("GPU {i}"),
            lines: vec![info.name.clone(), figure],
            chart: Some(gpu_chart(info.id, Size::Spark, cx)),
            color: GPU_COLOR,
        });
    }

    let npu = provider.npu.read(cx);
    for (i, info) in npu.npus().iter().enumerate() {
        let figure = npu
            .usage()
            .and_then(|u| u.npu(info.id))
            .map(|u| percent(u.utilization.into()))
            .unwrap_or_default();
        entries.push(Entry {
            item: Item::Npu(info.id),
            title: format!("NPU {i}"),
            lines: vec![info.name.clone(), figure],
            chart: Some(npu_chart(info.id, Size::Spark, cx)),
            color: NPU_COLOR,
        });
    }

    let bluetooth = provider.bluetooth.read(cx);
    if bluetooth.present() {
        let mut lines = Vec::new();
        if let Some(usage) = bluetooth.usage() {
            lines.push(match usage.devices.len() {
                0 => "No device connected".to_string(),
                1 => "1 device connected".to_string(),
                n => format!("{n} devices connected"),
            });
            lines.push(traffic_line(usage.total()));
        }
        entries.push(Entry {
            item: Item::Bluetooth,
            title: "Bluetooth".into(),
            lines,
            chart: Some(bluetooth_chart(Size::Spark, cx)),
            color: BLUETOOTH_COLOR,
        });
    }

    let power = provider.power.read(cx);
    if power.present() {
        let usage = power.usage();
        let battery = usage.and_then(|u| u.batteries.first());
        let mut lines = Vec::new();
        if let Some(b) = battery {
            let level = b.level().map(|l| percent(l * 100.));
            lines.push(match level {
                Some(level) => format!("{level}  {}", b.state()),
                None => b.state().to_string(),
            });
        }
        if let Some(watts) = usage.and_then(|u| u.total()) {
            lines.push(format!("Processor & memory {}", format_watts(watts)));
        } else if let Some(draw) = usage.and_then(|u| u.battery_draw()).filter(|d| *d > 0.) {
            lines.push(format!("Drawing {}", format_watts(draw)));
        }
        entries.push(Entry {
            item: Item::Power,
            title: if battery.is_some() {
                "Battery"
            } else {
                "Power"
            }
            .into(),
            lines,
            chart: Some(power_chart(Size::Spark, cx)),
            color: POWER_COLOR,
        });
    }
    entries
}

/// "SSD (NVMe)".
fn disk_kind(info: &disk::DiskInfo) -> Option<String> {
    match (info.kind.map(|k| k.label()), info.bus.as_deref()) {
        (Some(kind), Some(bus)) => Some(format!("{kind} ({bus})")),
        (Some(kind), None) => Some(kind.to_string()),
        (None, Some(bus)) => Some(bus.to_string()),
        (None, None) => None,
    }
}

fn list_entry(entry: Entry, selected: Item, cx: &mut Context<OverviewView>) -> impl IntoElement {
    let item = entry.item;
    let frame = div()
        .flex_none()
        .w(px(SPARK_WIDTH))
        .h(px(SPARK_HEIGHT))
        .border_1()
        .border_color(rgb(entry.color))
        .bg(rgb(theme::background()))
        .overflow_hidden();
    let graphic = match entry.chart {
        Some(chart) => frame.child(
            stacked_area(
                chart.runs,
                chart.colors,
                chart.max,
                SPARK_PER_PX,
                ChartBounds::default(),
            )
            .size_full(),
        ),
        None => frame.flex().items_center().justify_center().child(
            svg()
                .path(OVERVIEW_ICON)
                .size(px(28.))
                .text_color(rgb(entry.color)),
        ),
    };
    div()
        .id(SharedString::from(format!("overview-entry-{item:?}")))
        .flex()
        .items_center()
        .gap_3()
        .px_2()
        .py_2()
        .rounded_md()
        .cursor_pointer()
        .when(item == selected, |d| d.bg(rgb(theme::selected())))
        .when(item != selected, |d| {
            d.hover(|s| s.bg(rgb(theme::chrome())))
        })
        .on_click(cx.listener(move |view, _, _, cx| view.select(item, cx)))
        .child(graphic)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .text_base()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(entry.title),
                )
                .children(entry.lines.into_iter().map(|line| {
                    div()
                        .text_xs()
                        .text_color(rgb(theme::text_muted()))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(line)
                })),
        )
}

/// The page of a device entry; `None` before its first reading.
fn device_page(view: &OverviewView, item: Item, cx: &App) -> Option<Page> {
    let size = Size::Page(
        view.chart_bounds
            .width()
            .map(|w| CHART_PER_PX.mul_f32(f32::from(w))),
    );
    let provider = DataProvider::global(cx);
    match item {
        Item::System => None,
        Item::Cpu => {
            let data = provider.cpu.read(cx);
            let latest = data.history().points().last()?.clone();
            let mut stats = vec![("Utilization", percent(latest.total.usage.into()))];
            stats.extend(latest.mhz.map(|mhz| ("Speed", format_mhz(mhz))));
            let sample = data.sample();
            if let Some(s) = &sample {
                stats.push(("Processes", format_count(s.processes.into())));
                stats.push(("Threads", format_count(s.threads.into())));
                stats.push(("Handles", format_count(s.handles.into())));
                stats.push(("Up time", format_uptime(s.uptime)));
            }
            let mut facts = Vec::new();
            if let Some(base) = sample.as_ref().and_then(|s| s.base_mhz) {
                facts.push(("Base speed".into(), format_mhz(base)));
            }
            if let Some(info) = &view.cpu_info {
                facts.push(("Sockets".into(), info.sockets.len().to_string()));
                facts.push(("Cores".into(), info.cores.len().to_string()));
                facts.push((
                    "Logical processors".into(),
                    info.logical_processors().to_string(),
                ));
                for group in info.cache_groups() {
                    facts.push((format!("{} cache", group.name()), format_bytes(group.total)));
                }
            }
            if let Some(on) = view.system.virtualization {
                facts.push((
                    "Virtualization".into(),
                    if on { "Enabled" } else { "Disabled" }.into(),
                ));
            }
            Some(Page {
                title: "CPU".into(),
                name: view
                    .cpu_info
                    .as_ref()
                    .and_then(|i| i.name())
                    .map(str::to_string),
                chart: Some(cpu_chart(size, cx)),
                stats,
                facts,
                open: Some(Target::Cpu),
            })
        }
        Item::Memory => {
            let data = provider.memory.read(cx);
            let u = data.usage()?;
            let usable = u.in_use + u.cache + u.free;
            let mut stats = vec![
                ("In use", format_bytes(u.in_use)),
                ("Available", format_bytes(u.cache + u.free)),
                ("Cached", format_bytes(u.cache)),
            ];
            let mut facts = Vec::new();
            if let Some(snapshot) = data.snapshot() {
                let c = &snapshot.counters;
                stats.push((
                    "Committed",
                    format!(
                        "{} / {}",
                        format_bytes(c.commit_total),
                        format_bytes(c.commit_limit)
                    ),
                ));
                stats.push(("Paged pool", format_bytes(c.pool_paged_resident)));
                stats.push(("Non-paged pool", format_bytes(c.pool_nonpaged)));
                if c.compression_enabled {
                    facts.push((
                        "Compressed (in RAM)".into(),
                        format_bytes(c.compression_store),
                    ));
                }
            }
            if let Some(installed) = u.hardware_reserved.checked_add(usable) {
                facts.insert(0, ("Installed".into(), format_bytes(installed)));
            }
            facts.push(("Usable by Windows".into(), format_bytes(usable)));
            facts.push((
                "Hardware reserved".into(),
                format_bytes(u.hardware_reserved),
            ));
            Some(Page {
                title: "Memory".into(),
                name: Some(format_bytes(usable + u.hardware_reserved)),
                chart: Some(memory_chart(size, cx)),
                stats,
                facts,
                open: Some(Target::Memory),
            })
        }
        Item::Disk(number) => {
            let data = provider.disk.read(cx);
            let u = *data.usage()?.disk(number)?;
            let sample = data.sample();
            let info = sample.as_ref().and_then(|s| {
                s.disks
                    .iter()
                    .find_map(|(i, _)| i.as_ref().filter(|i| i.number == number))
            });
            let stats = vec![
                ("Active time", percent(u.active.into())),
                ("Average response time", format_response(u.response)),
                ("Read speed", format_rate(u.read)),
                ("Write speed", format_rate(u.write)),
            ];
            let mut facts = Vec::new();
            if let Some(info) = info {
                facts.push(("Capacity".into(), format_bytes(info.size)));
                if let Some(kind) = disk_kind(info) {
                    facts.push(("Type".into(), kind));
                }
                if info.removable {
                    facts.push(("Removable".into(), "Yes".into()));
                }
                for v in &info.volumes {
                    let name = match v.label.as_str() {
                        "" => v.path.clone(),
                        label => format!("{} {label}", v.path),
                    };
                    facts.push((
                        name,
                        format!("{} free of {}", format_bytes(v.free), format_bytes(v.size)),
                    ));
                }
            }
            Some(Page {
                title: info.map_or_else(|| format!("Disk {number}"), |i| i.name()),
                name: info.map(|i| i.model.clone()),
                chart: Some(disk_chart(number, size, cx)),
                stats,
                facts,
                open: Some(Target::Disk),
            })
        }
        Item::Network(luid) => {
            let data = provider.network.read(cx);
            let t = data
                .usage()?
                .adapters
                .iter()
                .find(|a| a.luid == luid)?
                .throughput;
            let sample = data.sample();
            let adapter = sample
                .as_ref()
                .and_then(|s| s.adapters.iter().find(|a| a.info.luid == luid));
            let stats = vec![
                ("Send", format_bits(t.sent * 8.)),
                ("Receive", format_bits(t.received * 8.)),
            ];
            let mut facts = Vec::new();
            if let Some(a) = adapter {
                if let Some(kind) = a.info.kind {
                    facts.push(("Connection type".into(), kind.label().into()));
                }
                let speed = a.info.receive_link.max(a.info.transmit_link);
                if speed > 0 {
                    facts.push(("Link speed".into(), format_bits(speed as f64)));
                }
                if let Some(addresses) = &a.addresses {
                    for ip in &addresses.ipv4 {
                        facts.push(("IPv4 address".into(), ip.to_string()));
                    }
                    for ip in &addresses.ipv6 {
                        facts.push(("IPv6 address".into(), ip.to_string()));
                    }
                    if let Some(suffix) = &addresses.dns_suffix {
                        facts.push(("DNS suffix".into(), suffix.clone()));
                    }
                }
            }
            Some(Page {
                title: adapter.map_or_else(|| "Network adapter".into(), |a| a.info.name.clone()),
                name: adapter.map(|a| a.info.description.clone()),
                chart: Some(network_chart(luid, size, cx)),
                stats,
                facts,
                open: Some(Target::Network),
            })
        }
        Item::Gpu(id) => {
            let data = provider.gpu.read(cx);
            let gpus = data.gpus();
            let (index, info) = gpus.iter().enumerate().find(|(_, g)| g.id == id)?;
            let u = data.usage()?.gpu(id)?;
            let mut stats = vec![("Utilization", percent(u.busiest().into()))];
            if let Some((engine, _)) = u.busiest_engine() {
                if let Some(name) = info.engine_names().get(engine) {
                    stats.push(("Busiest engine", name.clone()));
                }
            }
            if !info.integrated {
                stats.push(("Dedicated memory", format_bytes(u.dedicated)));
            }
            stats.push(("Shared memory", format_bytes(u.shared)));
            if let Some(t) = u.sensors.temperature {
                stats.push(("Temperature", format_temperature(t)));
            }
            let mut facts = vec![(
                "Type".into(),
                if info.integrated {
                    "Integrated"
                } else {
                    "Discrete"
                }
                .into(),
            )];
            if !info.integrated {
                facts.push((
                    "Dedicated memory".into(),
                    format_bytes(info.dedicated_memory),
                ));
            }
            facts.push(("Shared memory".into(), format_bytes(info.shared_memory)));
            facts.push(("Engines".into(), info.engines.len().to_string()));
            if let Some(driver) = &info.driver_version {
                facts.push(("Driver version".into(), driver.clone()));
            }
            Some(Page {
                title: format!("GPU {index}"),
                name: Some(info.name.clone()),
                chart: Some(gpu_chart(id, size, cx)),
                stats,
                facts,
                open: Some(Target::Gpu),
            })
        }
        Item::Npu(id) => {
            let data = provider.npu.read(cx);
            let npus = data.npus();
            let (index, info) = npus.iter().enumerate().find(|(_, n)| n.id == id)?;
            let u = data.usage()?.npu(id)?;
            let mut stats = vec![
                ("Utilization", percent(u.utilization.into())),
                ("Memory", format_bytes(u.memory())),
            ];
            stats.extend(u.frequency.map(|hz| ("Clock speed", format_frequency(hz))));
            let mut facts = vec![("Engines".into(), info.engines.to_string())];
            if let Some(hz) = info.max_frequency {
                facts.push(("Max clock speed".into(), format_frequency(hz)));
            }
            facts.push(("Shared memory".into(), format_bytes(info.shared_memory)));
            if info.dedicated_memory > 0 {
                facts.push((
                    "Dedicated memory".into(),
                    format_bytes(info.dedicated_memory),
                ));
            }
            if let Some(driver) = &info.driver_version {
                facts.push(("Driver version".into(), driver.clone()));
            }
            Some(Page {
                title: format!("NPU {index}"),
                name: Some(info.name.clone()),
                chart: Some(npu_chart(id, size, cx)),
                stats,
                facts,
                open: Some(Target::Npu),
            })
        }
        Item::Bluetooth => {
            let data = provider.bluetooth.read(cx);
            let usage = data.usage()?;
            let t = usage.total();
            let stats = vec![
                ("Send", format_bits(t.sent * 8.)),
                ("Receive", format_bits(t.received * 8.)),
                ("Connected devices", usage.devices.len().to_string()),
            ];
            let mut facts: Vec<(String, String)> = usage
                .devices
                .iter()
                .map(|d| (d.name.to_string(), traffic_line(d.traffic.total())))
                .collect();
            let radios = data.radios();
            if let Some(radio) = radios.first() {
                if let Some(version) = radio.lmp_version {
                    facts.push(("Radio version".into(), bluetooth_version(version)));
                }
            }
            Some(Page {
                title: "Bluetooth".into(),
                name: radios
                    .first()
                    .and_then(|r| r.manufacturer)
                    .map(|m| format!("{m} radio")),
                chart: Some(bluetooth_chart(size, cx)),
                stats,
                facts,
                open: Some(Target::Bluetooth),
            })
        }
        Item::Power => {
            let data = provider.power.read(cx);
            let usage = data.usage()?;
            let mut stats = Vec::new();
            if let Some(watts) = usage.total() {
                stats.push(("Processor & memory", format_watts(watts)));
            }
            let batteries = data.batteries();
            let battery = usage.batteries.first();
            if let Some(b) = battery {
                stats.extend(b.level().map(|l| ("Charge", percent(l * 100.))));
                stats.push(("State", b.state().to_string()));
                if let Some(left) = b.time_to_empty() {
                    stats.push(("Time left", format_time_left(left)));
                } else if let Some(full) = b.time_to_full() {
                    stats.push(("Time to full", format_time_left(full)));
                }
                if let Some(rate) = b.rate.filter(|r| *r != 0.) {
                    stats.push(("Rate", format_watts(rate.abs())));
                }
            }
            let mut facts = Vec::new();
            if let Some(info) = batteries.first() {
                if let Some(health) = info.health() {
                    facts.push(("Battery health".into(), percent(health * 100.)));
                }
                facts.push(("Chemistry".into(), info.chemistry_name()));
                if let Some(cycles) = info.cycles {
                    facts.push(("Charge cycles".into(), cycles.to_string()));
                }
            }
            for zone in &usage.thermal {
                facts.push((zone.name.clone(), format!("{:.0} °C", zone.celsius)));
            }
            Some(Page {
                title: if battery.is_some() {
                    "Battery"
                } else {
                    "Power"
                }
                .into(),
                name: batteries.first().map(|b| b.name.clone()),
                chart: Some(power_chart(size, cx)),
                stats,
                facts,
                open: Some(Target::Power),
            })
        }
    }
}

/// A page's header: its title and, at the other end, what it is.
fn header(title: String, name: Option<String>) -> Div {
    div()
        .flex()
        .items_baseline()
        .justify_between()
        .gap_4()
        .child(
            div()
                .flex_none()
                .text_3xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .children(name.map(|name| {
            div()
                .min_w(px(0.))
                .text_lg()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(name)
        }))
}

fn render_page(page: Page, bounds: ChartBounds, cx: &mut Context<OverviewView>) -> AnyElement {
    let chart = page.chart.map(|chart| {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .text_xs()
                    .text_color(rgb(theme::text_muted()))
                    .child(chart.label)
                    .child(chart.top),
            )
            .child(
                div()
                    .w_full()
                    .h(px(CHART_HEIGHT))
                    .border_1()
                    .border_color(rgb(chart.colors[0].unwrap_or(theme::border())))
                    .child(
                        stacked_area(chart.runs, chart.colors, chart.max, CHART_PER_PX, bounds)
                            .size_full(),
                    ),
            )
            .child(time_axis(CHART_PER_PX).w_full().h(px(16.)))
    });
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .flex_1()
        .min_w(px(260.))
        .children(
            page.stats
                .into_iter()
                .map(|(label, value)| stat(label, value)),
        );
    let facts = div().flex().flex_col().gap_1().children(
        page.facts
            .into_iter()
            .map(|(label, value)| detail(label, value)),
    );
    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(header(page.title, page.name))
        .children(chart)
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x_10()
                .gap_y_4()
                .child(stats)
                .child(facts),
        )
        .children(page.open.map(|target| link(target, cx)))
        .into_any_element()
}

fn link(target: Target, cx: &mut Context<OverviewView>) -> impl IntoElement {
    div().flex().child(
        div()
            .id(SharedString::from(format!("overview-open-{target:?}")))
            .text_sm()
            .text_color(rgb(theme::accent()))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Open(target))))
            .child(format!("{} ›", target.label())),
    )
}

/// What Windows and the machine are, and Windows Update's state.
fn system_page(view: &OverviewView, cx: &mut Context<OverviewView>) -> AnyElement {
    let s = &view.system;
    let fact =
        |label: &str, value: Option<String>| value.map(|value| detail(label.to_string(), value));
    let date = |filetime: Option<u64>| filetime.and_then(system::local_date_time).map(|t| t.date());

    let boot = system::boot_time();
    let uptime = Duration::from_nanos(
        power::filetime_now()
            .saturating_sub(boot)
            .saturating_mul(100),
    );
    let windows = panel()
        .child(heading("Windows"))
        .children(fact("Edition", s.edition.clone()))
        .children(fact("Version", s.display_version.clone()))
        .children(fact("OS build", s.os_build()))
        .children(fact("Installed", date(s.installed)))
        .children(fact("Computer name", s.computer_name.clone()))
        .children(fact(
            "Started",
            system::local_date_time(boot).map(|t| t.to_string()),
        ))
        .child(detail("Up time", format_uptime(uptime)));

    let updates = &view.updates;
    let restart = if view.restart.is_empty() {
        detail("Restart", "Not needed")
    } else {
        let reasons: Vec<&str> = view.restart.iter().map(|r| r.label()).collect();
        div()
            .flex()
            .flex_col()
            .gap_0p5()
            .child(detail("Restart", "Pending"))
            .child(
                div()
                    .text_xs()
                    .text_color(rgb(theme::warning()))
                    .child(format!("Needed by {}", reasons.join(" and "))),
            )
    };
    let last = match (&updates.status.last_installed, updates.reading_history) {
        (Some(u), _) => Some(match date(u.installed) {
            Some(date) => format!("{date} · {}", u.title),
            None => u.title.clone(),
        }),
        (None, true) => Some("Reading…".into()),
        (None, false) => None,
    };
    let pending: AnyElement = if updates.searching {
        muted("Searching… (takes about 10 s)").into_any_element()
    } else if let Some(error) = &updates.error {
        div()
            .text_sm()
            .text_color(rgb(theme::bad()))
            .child(format!("Search failed: {error}"))
            .into_any_element()
    } else {
        match &updates.status.pending {
            None => muted("Not searched yet").into_any_element(),
            Some(titles) if titles.is_empty() => div().text_sm().child("None").into_any_element(),
            Some(titles) => div()
                .flex()
                .flex_col()
                .gap_1()
                .text_sm()
                .children(titles.iter().map(|t| div().child(t.clone())))
                .into_any_element(),
        }
    };
    let check = div()
        .id("overview-search-updates")
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::border()))
        .text_sm()
        .when(!updates.searching, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(rgb(theme::chrome())))
                .on_click(cx.listener(|view, _, _, cx| view.search_updates(cx)))
        })
        .when(updates.searching, |d| {
            d.text_color(rgb(theme::text_muted()))
        })
        .child("Check");
    let windows_update = panel()
        .child(heading("Windows Update"))
        .child(restart)
        .children(last.map(|last| {
            div()
                .flex()
                .flex_col()
                .gap_0p5()
                .text_sm()
                .child(
                    div()
                        .text_color(rgb(theme::text_muted()))
                        .child("Last installed"),
                )
                .child(last)
        }))
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(theme::text_muted()))
                                .child("Updates not installed yet"),
                        )
                        .child(check),
                )
                .child(pending)
                .child(muted(
                    "As Windows Update's last scan found them; nothing is searched online.",
                )),
        );

    let provider = DataProvider::global(cx);
    let installed_ram = provider
        .memory
        .read(cx)
        .usage()
        .map(|u| format_bytes(u.in_use + u.cache + u.free + u.hardware_reserved));
    let gpus: Vec<String> = provider
        .gpu
        .read(cx)
        .gpus()
        .iter()
        .map(|g| g.name.clone())
        .collect();
    let npus: Vec<String> = provider
        .npu
        .read(cx)
        .npus()
        .iter()
        .map(|n| n.name.clone())
        .collect();
    let bios = match (&s.bios_vendor, &s.bios_version, &s.bios_date) {
        (vendor, Some(version), date) => Some(
            [vendor.as_deref(), Some(version.as_str()), date.as_deref()]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
        ),
        _ => None,
    };
    let yes_no =
        |on: Option<bool>, yes: &str, no: &str| on.map(|on| if on { yes } else { no }.to_string());
    let device = panel()
        .child(heading("Device"))
        .children(fact("Manufacturer", s.manufacturer.clone()))
        .children(fact("Model", s.family.clone()))
        .children(fact("Product number", s.product.clone()))
        .children(fact(
            "Processor",
            view.cpu_info
                .as_ref()
                .and_then(|i| i.name())
                .map(str::to_string),
        ))
        .children(fact("Installed RAM", installed_ram))
        .children(gpus.into_iter().map(|g| detail("Graphics", g)))
        .children(npus.into_iter().map(|n| detail("NPU", n)))
        .children(fact("BIOS", bios))
        .children(fact("Firmware", s.firmware.map(|f| f.label().to_string())))
        .children(fact("Secure Boot", yes_no(s.secure_boot, "On", "Off")))
        .children(fact(
            "Virtualization",
            yes_no(s.virtualization, "Enabled", "Disabled"),
        ));

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(header(
            s.edition.clone().unwrap_or_else(|| "System".into()),
            s.model(),
        ))
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_start()
                .gap_4()
                .child(windows)
                .child(windows_update.w(px(420.)))
                .child(device),
        )
        .into_any_element()
}
