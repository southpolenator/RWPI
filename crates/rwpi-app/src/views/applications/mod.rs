//! Applications: what each application, service, Windows component and kernel
//! group uses. Eight pages share the table, kind and name filters, expanded
//! rows and selection: Summary (RAM freed if closed, CPU, network, disk, GPU,
//! NPU, power), CPU, Memory, Network, Disk, GPU, NPU and Power.
//!
//! Layout: a header
//! with the page tabs and when the data is from, then the filters and the
//! page's options; the table, which takes the height left; a footer with what
//! the figures cover. In a narrow page the options become menus.

mod cpu;
mod disk;
mod disk_period;
mod energy;
mod gpu;
mod gpu_period;
mod memory;
mod network;
mod network_period;
mod notes;
mod npu;
mod npu_period;
mod period;
mod summary;
mod summary_period;
mod table;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, rgb, rgba, svg, AnyElement, App, Axis, Context, Div, DragMoveEvent,
    ElementId, Entity, EventEmitter, HighlightStyle, InteractiveText, Pixels, ScrollHandle,
    SharedString, Stateful, StyledText, Task, UnderlineStyle, WeakEntity, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    resizable::{resize_handle, HandleEdge},
    tab::{Tab, TabBar},
    table::TableState,
    Icon, InteractiveElementExt as _, Sizable as _,
};
use rwpi_data::collectors::power::{self, ClockTime, PowerSource};
use rwpi_data::model::app_cpu::{AppCpu, AppsCpu, ExitInfo, ProcessCpu};
use rwpi_data::model::app_energy::AppsEnergy;
use rwpi_data::model::apps::{service_name, AppKind, Service};
use rwpi_data::model::attribution::{AppAttribution, Attribution, ProcessAttribution, SharedMode};
use rwpi_data::model::cpu_period::CpuPeriod;
use rwpi_data::model::disk::{AppsDisk, DiskPeriod};
use rwpi_data::model::gpu::{AppsGpu, EngineKind, GpuInfo, GpuPeriod};
use rwpi_data::model::network::{AppsNetwork, NetworkPeriod};
use rwpi_data::model::npu::{AppsNpu, NpuPeriod};
use rwpi_data::model::process_map::ProcessId;
use rwpi_data::model::roles::MAIN_ROLE;

use crate::{
    assets::{
        CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON, CHEVRON_UP_ICON, CLOSE_ICON, KIND_APP_ICON,
        KIND_KERNEL_ICON, KIND_SERVICE_ICON, KIND_WINDOWS_ICON, REFRESH_ICON, SEARCH_ICON,
    },
    components::{
        choice,
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{muted, swatch},
    },
    provider::{apps::AppPart, worker::Demand, AppsData, DataProvider, Present, Schedule},
    settings::Settings,
    theme,
};

use memory::Breakdown;
use notes::{Note, NoteKind};
use summary::Values;
use table::{AppsTable, RowCells, TableCol};

/// How often the power source is checked, to switch to manual refresh on battery.
const POWER_CHECK: Duration = Duration::from_secs(30);
/// Processes listed in a detail panel.
const DETAIL_PROCESSES: usize = 12;

// Cell widths include the cell padding.
const COL_PROCESSES: f32 = 56.;
const COL_BAR: f32 = 120.;
/// The name column takes the width the others leave, down to this; a narrower
/// table scrolls horizontally.
const NAME_MIN: f32 = 220.;
/// Expander in front of an application's name; process rows are indented by it.
const EXPANDER: f32 = 16.;
/// Kind icon tile in front of an application's name.
const KIND_ICON: f32 = 22.;
/// The detail panel's width until the user drags its edge, and after a double
/// click on it.
const DETAIL_WIDTH: f32 = 360.;
/// The least the detail panel can be dragged to.
const DETAIL_MIN: f32 = 280.;
/// What the detail panel leaves the table, at least, when it is widened.
const DETAIL_TABLE_MIN: f32 = 300.;
/// How long after the last move of a drag of the detail panel's edge its
/// width is saved: once per drag, not on every move, wherever it is released.
const DETAIL_SAVE_DELAY: Duration = Duration::from_millis(500);
/// Page width below which the options become menus and the refresh time is
/// shortened.
const COMPACT_WIDTH: f32 = 1100.;
/// Page width below which the name filter is narrower.
const NARROW_WIDTH: f32 = 700.;
/// Smallest page the view is laid out for: the header's controls on two
/// lines, the frozen name column and a few rows.
const MIN_WIDTH: f32 = 520.;
const MIN_HEIGHT: f32 = 320.;

/// Text of the link in the access notice that restarts the app elevated.
const RESTART_LINK: &str = "Restart as administrator";

/// A page of the Applications view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// RAM freed if closed, CPU and network and disk use, side by side.
    Summary,
    Cpu,
    Memory,
    Network,
    Disk,
    Gpu,
    Npu,
    /// Windows' energy estimate per application, by component (elevated).
    Power,
}

impl Page {
    const ALL: [Page; 8] = [
        Page::Summary,
        Page::Cpu,
        Page::Memory,
        Page::Network,
        Page::Disk,
        Page::Gpu,
        Page::Npu,
        Page::Power,
    ];

    fn label(self) -> &'static str {
        match self {
            Page::Summary => "Summary",
            Page::Cpu => "CPU",
            Page::Memory => "Memory",
            Page::Network => "Network",
            Page::Disk => "Disk",
            Page::Gpu => "GPU",
            Page::Npu => "NPU",
            Page::Power => "Power",
        }
    }

    /// Shows use over time, so follows the Period choice: Memory shows a
    /// state (the latest scan), Power Windows' latest estimate, which covers
    /// the minute before it.
    fn has_period(self) -> bool {
        !matches!(self, Page::Memory | Page::Power)
    }

    /// The pages this machine has: GPU and NPU only with the hardware.
    fn shown(present: Present) -> Vec<Page> {
        Page::ALL
            .into_iter()
            .filter(|page| match page {
                Page::Gpu => present.gpu,
                Page::Npu => present.npu,
                _ => true,
            })
            .collect()
    }
}

/// How much room the page has for its header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// Options as button groups, the refresh time in full.
    Wide,
    /// Options as menus.
    Compact,
    /// Options as menus, a narrower name filter and a short refresh time.
    Narrow,
}

impl Fit {
    fn of(width: f32) -> Fit {
        if width >= COMPACT_WIDTH {
            Fit::Wide
        } else if width >= NARROW_WIDTH {
            Fit::Compact
        } else {
            Fit::Narrow
        }
    }
}

/// Emitted when the user asks to restart elevated; `RootView` owns the restart.
pub struct RestartElevated;

/// Emitted when the view links to another of its pages; `RootView` owns
/// navigation.
pub struct ShowPage(pub Page);

impl EventEmitter<RestartElevated> for ApplicationsView {}
impl EventEmitter<ShowPage> for ApplicationsView {}

/// Sortable columns of the applications tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Processes,
    Freed,
    Private,
    Shared,
    Total,
    Commit,
    Cpu,
    Kernel,
    Threads,
    Handles,
    Switches,
    Faults,
    Io,
    CpuTime,
    Started,
    Exited,
    /// Bytes received per second.
    Received,
    /// Bytes sent per second.
    Sent,
    /// Bytes received and sent per second.
    Network,
    Connections,
    Listening,
    Udp,
    /// Bytes received and sent per second over a period.
    Average,
    /// Physical disk bytes read and written (per second, or over a period).
    Disk,
    DiskRead,
    DiskWrite,
    /// File bytes read and written by read and write operations.
    FileIo,
    FileRead,
    FileWrite,
    /// NPU use: a share of the NPUs' time (or, over a period, time and average).
    /// GPU use: the busiest engine's share of the time (or, over a period, its
    /// running time and average).
    Gpu,
    /// The engine that was busiest.
    GpuEngine,
    /// GPU memory held (overlapping across processes).
    GpuDedicated,
    GpuShared,
    /// GPU running time over a period.
    GpuTime,
    /// GPU memory in RAM per application, shared allocations split (elevated).
    GpuMemory,
    /// GPU memory allocated per application, shared allocations split (elevated).
    GpuAllocated,
    Npu,
    /// Power from Windows' energy estimate (W).
    Power,
    /// GPU and NPU memory held in RAM (the Memory and NPU pages).
    DeviceMemory,
    /// NPU running time over a period.
    NpuTime,
    /// Components of Windows' energy estimate (W).
    PowerCpu,
    PowerGpu,
    PowerDisplay,
    PowerDisk,
    PowerNetwork,
    PowerNpu,
    /// Mobile broadband, losses and other.
    PowerOther,
}

/// Order of the applications table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sort {
    column: Column,
    descending: bool,
}

impl Sort {
    /// Largest first: what the user acts on.
    fn by(column: Column) -> Sort {
        Sort {
            column,
            descending: true,
        }
    }

    /// The order after clicking `column`'s header: the sorted column reverses,
    /// another one starts in its natural order (names A–Z, amounts largest first).
    fn clicked(self, column: Column) -> Sort {
        Sort {
            column,
            descending: if column == self.column {
                !self.descending
            } else {
                column != Column::Name
            },
        }
    }

    fn apply(self, order: Ordering) -> Ordering {
        if self.descending {
            order.reverse()
        } else {
            order
        }
    }
}

/// A numeric column of a page's table.
struct ColumnSpec {
    column: Column,
    label: &'static str,
    width: f32,
    tooltip: Option<&'static str>,
}

const fn col(column: Column, label: &'static str, width: f32) -> ColumnSpec {
    ColumnSpec {
        column,
        label,
        width,
        tooltip: None,
    }
}

impl ColumnSpec {
    const fn tip(self, tooltip: &'static str) -> Self {
        ColumnSpec {
            tooltip: Some(tooltip),
            ..self
        }
    }
}

/// An application as the table lists it.
struct AppIdentity<'a> {
    key: &'a str,
    kind: AppKind,
    name: &'a str,
    /// Indices of its processes in the page's data.
    processes: &'a [usize],
    /// Every process of it has exited (it is still listed for a while).
    exited: bool,
}

/// A process as the table and detail panels name it.
struct ProcessIdentity<'a> {
    pid: u32,
    name: &'a str,
    role: Option<&'a str>,
    window_titles: &'a [String],
    command_line: Option<&'a str>,
    /// Set when it has exited (and is still listed for a while).
    exit: Option<ExitInfo>,
}

impl<'a> From<&'a ProcessAttribution> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessAttribution) -> Self {
        Self {
            pid: p.pid,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            command_line: p.command_line.as_deref(),
            exit: None,
        }
    }
}

impl<'a> From<&'a ProcessCpu> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessCpu) -> Self {
        Self {
            pid: p.pid,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            command_line: p.command_line.as_deref(),
            exit: p.exit,
        }
    }
}

impl<'a> From<&'a AppAttribution> for AppIdentity<'a> {
    fn from(app: &'a AppAttribution) -> Self {
        Self {
            key: &app.key,
            kind: app.kind,
            name: &app.name,
            processes: &app.processes,
            exited: false,
        }
    }
}

impl<'a> From<&'a AppCpu> for AppIdentity<'a> {
    fn from(app: &'a AppCpu) -> Self {
        Self {
            key: &app.key,
            kind: app.kind,
            name: &app.name,
            processes: &app.processes,
            exited: app.exited,
        }
    }
}

/// What the table needs from a page's data.
trait TableSource {
    fn app_count(&self) -> usize;
    fn app(&self, i: usize) -> AppIdentity<'_>;
    fn process(&self, i: usize) -> ProcessIdentity<'_>;
    /// Orders two applications by an amount column, smallest first.
    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering;
    /// Orders two processes by an amount column, smallest first. The process
    /// count says nothing about one process; each page picks its main amount.
    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering;
}

/// One row of an applications table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableRow {
    /// Index of an application in the page's data.
    App(usize),
    /// A process of an expanded application: indices of the application and the
    /// process in the page's data.
    Process { app: usize, process: usize },
    /// The exited processes of an expanded application with more than
    /// `EXITED_ROWS` of them, as one row.
    Exited { app: usize },
}

/// Exited processes of an application listed one per row; more are summed up in
/// one row, so a program that starts many short-lived helpers does not flood
/// the table.
const EXITED_ROWS: usize = 3;

/// A page's table in display order.
struct Rows {
    rows: Vec<TableRow>,
    /// The selected application, if it is listed.
    selected: Option<String>,
}

/// Whether the name filter `query` (lower case) keeps application `app`: its
/// name or one of its processes' image names contains it. An empty query
/// keeps every application.
fn matches_query(s: &impl TableSource, app: usize, query: &str) -> bool {
    let has = |name: &str| name.to_lowercase().contains(query);
    let app = s.app(app);
    query.is_empty() || has(app.name) || app.processes.iter().any(|&p| has(s.process(p).name))
}

/// The applications of kind `filter` (all when `None`) whose name or
/// processes' names contain `query` (case-insensitive), sorted by `sort`, each
/// followed by its processes when its key is in `expanded` and it has more than
/// one: running ones first, then exited ones (summed up in one row when there are
/// more than `EXITED_ROWS`). Ties are ordered by name (applications) or PID
/// (processes), so rows keep their places across samples.
fn table_rows(
    s: &impl TableSource,
    filter: Option<AppKind>,
    query: &str,
    sort: Sort,
    expanded: &HashSet<String>,
    selected: Option<&str>,
) -> Rows {
    let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
    let app_names = |a: usize, b: usize| {
        let (a, b) = (s.app(a), s.app(b));
        lower(a.name)
            .cmp(&lower(b.name))
            .then_with(|| a.key.cmp(b.key))
    };
    let query = query.trim().to_lowercase();
    let mut apps: Vec<usize> = (0..s.app_count())
        .filter(|&i| filter.is_none_or(|kind| s.app(i).kind == kind))
        .filter(|&i| matches_query(s, i, &query))
        .collect();
    apps.sort_by(|&a, &b| {
        let order = match sort.column {
            Column::Name => app_names(a, b),
            column => s.compare_apps(a, b, column),
        };
        sort.apply(order).then_with(|| app_names(a, b))
    });

    let process_names = |a: usize, b: usize| {
        let (a, b) = (s.process(a), s.process(b));
        // The main process first, processes without a role last.
        let role_rank = |p: &ProcessIdentity| match p.role {
            Some(MAIN_ROLE) => 0,
            Some(_) => 1,
            None => 2,
        };
        role_rank(&a)
            .cmp(&role_rank(&b))
            .then_with(|| a.role.cmp(&b.role))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    };
    let mut rows = Vec::with_capacity(apps.len());
    for &i in &apps {
        let app = s.app(i);
        rows.push(TableRow::App(i));
        if app.processes.len() > 1 && expanded.contains(app.key) {
            let mut processes = app.processes.to_vec();
            processes.sort_by(|&a, &b| {
                let order = match sort.column {
                    Column::Name => process_names(a, b),
                    column => s.compare_processes(a, b, column),
                };
                sort.apply(order)
                    .then_with(|| s.process(a).pid.cmp(&s.process(b).pid))
            });
            let (exited, running): (Vec<usize>, Vec<usize>) = processes
                .into_iter()
                .partition(|&p| s.process(p).exit.is_some());
            let process_row = |process| TableRow::Process { app: i, process };
            rows.extend(running.into_iter().map(process_row));
            if exited.len() > EXITED_ROWS {
                rows.push(TableRow::Exited { app: i });
            } else {
                rows.extend(exited.into_iter().map(process_row));
            }
        }
    }
    let selected = selected
        .filter(|key| apps.iter().any(|&i| s.app(i).key == *key))
        .map(str::to_string);
    Rows { rows, selected }
}

/// Data a page shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Parts {
    memory: bool,
    /// CPU use since the refresh before.
    cpu: bool,
    /// CPU use since the period started (the app started, or Clear).
    period: bool,
    /// Sockets and (elevated) traffic per process.
    network: bool,
    /// Physical disk I/O per process (elevated).
    disk: bool,
    /// GPU use per process.
    gpu: bool,
    /// GPU memory per process: the allocation trace (elevated).
    gpu_memory: bool,
    /// NPU use per process.
    npu: bool,
    /// Windows' energy estimate, shared out between processes (elevated).
    energy: bool,
}

impl Parts {
    /// Each part of the provider's data and whether it is among these.
    fn each(self) -> [(AppPart, bool); 9] {
        [
            (AppPart::Cpu, self.cpu),
            (AppPart::Period, self.period),
            (AppPart::Memory, self.memory),
            (AppPart::Network, self.network),
            (AppPart::Disk, self.disk),
            (AppPart::Gpu, self.gpu),
            (AppPart::GpuMemory, self.gpu_memory),
            (AppPart::Npu, self.npu),
            (AppPart::Energy, self.energy),
        ]
    }
}

/// The latest memory scan with lookups by application key and process instance,
/// which the
/// Summary page joins with the CPU sample. Both are grouped by the same map.
struct MemoryData {
    attribution: Arc<Attribution>,
    app_by_key: HashMap<String, usize>,
    process_by_id: HashMap<ProcessId, usize>,
}

impl MemoryData {
    fn new(attribution: Arc<Attribution>) -> Self {
        Self {
            app_by_key: attribution
                .apps
                .iter()
                .enumerate()
                .map(|(i, app)| (app.key.clone(), i))
                .collect(),
            process_by_id: attribution
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    (
                        ProcessId {
                            pid: p.pid,
                            create_time: p.create_time,
                        },
                        i,
                    )
                })
                .collect(),
            attribution,
        }
    }

    fn app(&self, key: &str) -> Option<&AppAttribution> {
        self.app_by_key.get(key).map(|&i| &self.attribution.apps[i])
    }

    fn process(&self, id: ProcessId) -> Option<&ProcessAttribution> {
        self.process_by_id
            .get(&id)
            .map(|&i| &self.attribution.processes[i])
    }
}

/// Every engine of `gpus`, in the order of [`rwpi_data::model::gpu::AppsGpu::engines`]:
/// its display name, with the GPU's when there are several, and kind.
fn gpu_engines(gpus: &[GpuInfo]) -> Vec<(String, EngineKind)> {
    gpus.iter()
        .enumerate()
        .flat_map(|(g, gpu)| {
            gpu.engine_names()
                .into_iter()
                .zip(gpu.engines.iter().map(|e| e.kind))
                .map(move |(name, kind)| {
                    let name = if gpus.len() > 1 {
                        format!("GPU {g} · {name}")
                    } else {
                        name
                    };
                    (name, kind)
                })
        })
        .collect()
}

/// What Applications › Memory counts as GPU and NPU memory, by label: elevated,
/// the allocation trace covers integrated GPUs (whose memory is RAM) and NPUs;
/// unelevated, only NPUs' counters can be added up. `None` without either.
fn device_memory_label(elevated: bool, integrated_gpu: bool, npu: bool) -> Option<&'static str> {
    match (elevated && integrated_gpu, npu) {
        (true, true) => Some("GPU & NPU"),
        (true, false) => Some("GPU"),
        (false, true) => Some("NPU"),
        (false, false) => None,
    }
}

/// What refreshes collect with page `shown` on screen (`None`: the view is
/// hidden), the pages set to `period` and, with `elevated`, per-application
/// traffic and disk I/O available (Summary shows network use only then:
/// unelevated there are only sockets, and the Network page has nothing over a
/// period; disk pages show file I/O from the CPU sample unelevated), and with
/// `npu`, an NPU (Summary shows NPU use only then).
fn needs(shown: Option<Page>, period: Period, elevated: bool, present: Present) -> Parts {
    let since_clear = period == Period::SinceClear;
    match shown {
        // RAM is a state, not a use over time: always the latest scan.
        Some(Page::Summary) => Parts {
            memory: true,
            cpu: !since_clear,
            network: elevated && !since_clear,
            disk: elevated && !since_clear,
            gpu: present.gpu && !since_clear,
            // The memory scan takes an allocation trace of its own (elevated).
            gpu_memory: false,
            npu: present.npu && !since_clear,
            // A use over the last estimate, not over a period.
            energy: elevated && !since_clear,
            period: since_clear,
        },
        Some(Page::Cpu) => Parts {
            cpu: !since_clear,
            period: since_clear,
            ..Parts::default()
        },
        Some(Page::Memory) => Parts {
            memory: true,
            ..Parts::default()
        },
        // The network sample is grouped by the CPU sample of its pass; the
        // period's traffic comes with the CPU period.
        Some(Page::Network) => Parts {
            cpu: !since_clear,
            network: !since_clear,
            period: since_clear && elevated,
            ..Parts::default()
        },
        // File I/O comes with the CPU sample (or period); physical disk I/O is
        // attributed by that sample's threads.
        Some(Page::Disk) => Parts {
            cpu: !since_clear,
            disk: elevated && !since_clear,
            period: since_clear,
            ..Parts::default()
        },
        // Resolved by the CPU sample of its pass; running time over the period
        // comes with the CPU period.
        Some(Page::Gpu) => Parts {
            cpu: !since_clear,
            gpu: !since_clear,
            // The allocation trace (elevated), for GPU memory per application.
            gpu_memory: elevated && !since_clear,
            period: since_clear,
            ..Parts::default()
        },
        // Resolved by the CPU sample of its pass; running time over the period
        // comes with the CPU period.
        Some(Page::Npu) => Parts {
            cpu: !since_clear,
            npu: !since_clear,
            period: since_clear,
            ..Parts::default()
        },
        // The latest estimate whatever the period, shared out by the CPU
        // sample's processes and processor time; unelevated there is nothing
        // to share out.
        Some(Page::Power) => Parts {
            cpu: elevated,
            energy: elevated,
            ..Parts::default()
        },
        None => Parts::default(),
    }
}

/// Use over the period, as the pages show it.
struct PeriodView {
    cpu: CpuPeriod,
    /// When the period started (FILETIME units).
    since: u64,
    /// Traffic per process instance; `None` where it is not counted (not
    /// elevated, or the trace failed).
    network: Option<NetworkPeriod>,
    /// Physical disk I/O per process instance; `None` where it is not counted.
    disk: Option<DiskPeriod>,
    /// NPU running time per process instance; `None` without an NPU.
    /// GPU running time per process instance and engine; `None` without a GPU.
    gpu: Option<GpuPeriod>,
    npu: Option<NpuPeriod>,
}

/// What the Summary, CPU and Network pages' figures cover; one choice for all
/// of them (Memory shows the latest scan: RAM in use is a state, not a use over
/// time).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Period {
    /// Since the refresh before: rates and shares now.
    LastRefresh,
    /// Since the app started, or since the user cleared.
    SinceClear,
}

pub struct ApplicationsView {
    memory: Option<MemoryData>,
    cpu: Option<Arc<AppsCpu>>,
    /// Sockets and (elevated) traffic per process, grouped by `cpu` of its pass.
    network: Option<Arc<AppsNetwork>>,
    /// Physical disk I/O per process (elevated), attributed by `cpu` of its pass.
    disk: Option<Arc<AppsDisk>>,
    /// GPU use per process, resolved by `cpu` of its pass.
    gpu: Option<Arc<AppsGpu>>,
    /// NPU use per process, resolved by `cpu` of its pass.
    npu: Option<Arc<AppsNpu>>,
    /// Windows' latest energy estimate, per process (elevated).
    energy: Option<Arc<AppsEnergy>>,
    /// Optional hardware: the GPU and NPU pages and columns exist only with it.
    present: Present,
    /// Every GPU engine, in the order per-process GPU figures index them: its
    /// display name ("3D"; "GPU 1 · 3D" with several GPUs) and kind.
    gpu_engines: Vec<(String, EngineKind)>,
    /// A GPU is discrete: per-process dedicated GPU memory means something (an
    /// integrated GPU's is always empty).
    discrete_gpu: bool,
    /// An integrated GPU, whose memory is RAM.
    integrated_gpu: bool,
    /// How Applications › Memory labels the GPU and NPU memory it counts ("GPU &
    /// NPU"); `None` where it counts none.
    device_memory: Option<&'static str>,
    /// The GPUs' adapter LUIDs, to tell their allocations from the NPUs'.
    gpu_ids: Vec<u64>,
    /// GPU memory per PID from the latest allocation trace (elevated): in RAM and
    /// allocated, shared allocations split between their users.
    gpu_memory: Option<gpu::GpuMemoryShares>,
    /// Use since the period started.
    period_data: Option<PeriodView>,
    page: Page,
    /// The page on screen; `None` while the view is hidden.
    shown: Option<Page>,
    /// The application the user selected, which the table highlights and the
    /// detail panel shows, by key, so it survives samples and pages. `None` at
    /// first: nothing is selected until the user clicks a row. A page that does
    /// not list it (filtered out, exited) shows no detail panel but keeps it,
    /// so it is selected again where it is listed.
    selected: Option<String>,
    /// Applications whose processes are listed under them, by key.
    expanded: HashSet<String>,
    /// Only applications of this kind are listed; `None` lists all.
    filter: Option<AppKind>,
    mode: SharedMode,
    breakdown: Breakdown,
    /// Per page, in `Page` order.
    sorts: [Sort; 8],
    /// What the CPU page shows.
    period: Period,
    /// Per-application data, shared through the data provider.
    data: Entity<AppsData>,
    /// The latest pass of `data` taken in.
    seen: u64,
    /// What the shown page needs, by `AppPart`, on the schedule from the settings.
    demands: [Option<Demand>; 9],
    schedule: Schedule,
    power: PowerSource,
    /// A refresh was asked for and its result has not arrived yet.
    refreshing: bool,
    /// Wall-clock time of the latest refresh.
    updated_at: Option<ClockTime>,
    /// Summary's totals of the listed applications (its totals row, and
    /// what its cells are shaded against); `None` on the other pages.
    summary_totals: Option<summary::Totals>,
    /// The shown page's rows, in display order, as the table lists them.
    rows: Vec<TableRow>,
    table: Entity<TableState<AppsTable>>,
    /// The name filter (lower case is not required: matching ignores case).
    query: String,
    query_input: Entity<InputState>,
    /// Width of the page and of the table, as last laid out.
    width: Pixels,
    table_width: Pixels,
    /// The page tabs' scroll range: they overflow when it is not empty.
    tabs_scroll: ScrollHandle,
    /// The footer shows its notes in full rather than a line each.
    footer_open: bool,
    detail_scroll: ScrollState,
    /// The detail panel's width as a share of the page's, as the user dragged
    /// it; `None`: `DETAIL_WIDTH`. Saved in the settings once a drag settles.
    detail_share: Option<f32>,
    /// Saves `detail_share` shortly after the last move of a drag.
    save_detail: Option<Task<()>>,
    /// Running as administrator; changes what the "could not be read" notices say.
    elevated: bool,
    /// How the Summary page shows amounts.
    values: Values,
    /// RAM Windows can use, the base of the Summary page's RAM shares.
    usable_ram: Option<u64>,
    _power_watch: Task<()>,
}

impl ApplicationsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let power = power::power_source();
        let schedule = cx.global::<Settings>().applications_schedule(power);
        let present = Present::of(cx);
        let gpus = DataProvider::global(cx).gpu.read(cx).gpus();
        let gpu_engines = gpu_engines(&gpus);
        let discrete_gpu = gpus.iter().any(|g| !g.integrated);
        let integrated_gpu = gpus.iter().any(|g| g.integrated);
        let data = DataProvider::global(cx).apps.clone();
        // Collected with administrator rights: by this process, or by the helper.
        let elevated = data.read(cx).elevated();
        let device_memory = device_memory_label(elevated, integrated_gpu, present.npu);
        let gpu_ids = gpus.iter().map(|g| g.id).collect();
        let view = cx.entity().downgrade();
        let table = cx.new(|cx| {
            // Rows select through the view (a click on the selected one
            // unselects it); headers sort through it.
            crate::components::table::state(TableState::new(
                AppsTable::new(view, Sort::by(Column::Freed)),
                window,
                cx,
            ))
        });
        let query_input = cx.new(|cx| InputState::new(window, cx).placeholder("Filter by name"));
        cx.subscribe(&query_input, |view, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                view.query = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        cx.observe(&data, |view, _, cx| {
            view.take_data(cx);
            cx.notify();
        })
        .detach();
        // Refresh settings change the schedule; the "*" thresholds the rendering.
        cx.observe_global::<Settings>(|view, cx| {
            view.apply_settings(cx);
            cx.notify();
        })
        .detach();
        // Cheap (one system call); a change of power source can change the schedule.
        let power_watch = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POWER_CHECK).await;
            let power = power::power_source();
            let updated = this.update(cx, |view, cx| {
                if view.power != power {
                    view.power = power;
                    view.apply_settings(cx);
                    cx.notify();
                }
            });
            if updated.is_err() {
                return;
            }
        });
        Self {
            memory: None,
            cpu: None,
            network: None,
            disk: None,
            gpu: None,
            npu: None,
            energy: None,
            present,
            gpu_engines,
            discrete_gpu,
            integrated_gpu,
            device_memory,
            gpu_ids,
            gpu_memory: None,
            period_data: None,
            page: Page::Summary,
            shown: None,
            selected: None,
            expanded: HashSet::new(),
            filter: None,
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
            // What closing an application gives back is what the user acts on.
            sorts: [
                Sort::by(Column::Freed),
                Sort::by(Column::Cpu),
                Sort::by(Column::Freed),
                // Traffic, or sockets where traffic is not measured.
                Sort::by(if elevated {
                    Column::Network
                } else {
                    Column::Connections
                }),
                // Physical disk I/O, or file I/O where that is not measured.
                Sort::by(if elevated {
                    Column::Disk
                } else {
                    Column::FileIo
                }),
                Sort::by(Column::Gpu),
                Sort::by(Column::Npu),
                Sort::by(Column::Power),
            ],
            period: Period::LastRefresh,
            data,
            seen: 0,
            demands: Default::default(),
            schedule,
            power,
            refreshing: false,
            updated_at: None,
            summary_totals: None,
            rows: Vec::new(),
            table,
            query: String::new(),
            query_input,
            width: px(0.),
            table_width: px(0.),
            tabs_scroll: ScrollHandle::new(),
            footer_open: false,
            detail_scroll: ScrollState::default(),
            detail_share: cx.global::<Settings>().detail_share,
            save_detail: None,
            elevated,
            values: Values::Exact,
            // Static; read once.
            usable_ram: rwpi_data::collectors::system::usable_memory()
                .inspect_err(|e| tracing::warn!("cannot read the usable RAM: {e:#}"))
                .ok(),
            _power_watch: power_watch,
        }
    }

    /// Takes in the parts of the provider's data that are newer than those shown.
    fn take_data(&mut self, cx: &App) {
        let data = self.data.read(cx);
        // The helper went away and this process took over, or the other way round.
        let elevated = data.elevated();
        if elevated != self.elevated {
            self.elevated = elevated;
            self.device_memory =
                device_memory_label(elevated, self.integrated_gpu, self.present.npu);
            self.update_demands(cx);
        }
        let seen = self.seen;
        if data.seq() == seen {
            return;
        }
        if data.period_reset() > seen {
            self.period_data = None;
        }
        if let Some(part) = data.cpu().filter(|p| p.seq > seen) {
            self.cpu = Some(part.value.clone());
        }
        if let Some(part) = data.period().filter(|p| p.seq > seen) {
            let since = part.value.since;
            self.period_data = Some(PeriodView {
                cpu: CpuPeriod::of(&part.value.cpu, since),
                since,
                network: part.value.network.clone(),
                disk: part.value.disk.clone(),
                gpu: part.value.gpu.clone(),
                npu: part.value.npu.clone(),
            });
        }
        if let Some(part) = data.gpu_memory().filter(|p| p.seq > seen) {
            self.gpu_memory = Some(gpu::GpuMemoryShares::of(&part.value, &self.gpu_ids));
        }
        if let Some(part) = data.gpu().filter(|p| p.seq > seen) {
            self.gpu = Some(part.value.clone());
        }
        if let Some(part) = data.npu().filter(|p| p.seq > seen) {
            self.npu = Some(part.value.clone());
        }
        if let Some(part) = data.apps_energy().filter(|p| p.seq > seen) {
            self.energy = Some(part.value.clone());
        }
        if let Some(part) = data.disk().filter(|p| p.seq > seen) {
            self.disk = Some(part.value.clone());
        }
        if let Some(part) = data.network().filter(|p| p.seq > seen) {
            self.network = Some(part.value.clone());
        }
        if let Some(part) = data.memory().filter(|p| p.seq > seen) {
            self.memory = Some(MemoryData::new(part.value.clone()));
        }
        self.seen = data.seq();
        self.refreshing = false;
        self.updated_at = Some(power::local_time());
    }

    /// Applies the refresh settings for the current power source.
    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        self.schedule = cx.global::<Settings>().applications_schedule(self.power);
        for demand in self.demands.iter().flatten() {
            demand.set_schedule(self.schedule);
        }
    }

    /// Shows `page`, or with `None` hides the view.
    pub fn show(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        self.shown = page;
        match page {
            Some(page) => self.page = page,
            // Its demands go, and with them perhaps the reading that would end it.
            None => self.refreshing = false,
        }
        self.update_demands(cx);
        cx.notify();
    }

    /// Demands only what the shown page needs: the memory scan is expensive, and
    /// any periodic wake-up costs battery. The provider refreshes at once what is
    /// missing or older than the refresh interval; nothing is demanded while the
    /// view is hidden.
    fn update_demands(&mut self, cx: &App) {
        let data = self.data.read(cx);
        let parts = needs(self.shown, self.period, self.elevated, self.present);
        for (part, needed) in parts.each() {
            let demand = &mut self.demands[part as usize];
            if needed != demand.is_some() {
                *demand = needed.then(|| data.demand(part, self.schedule));
            }
        }
    }

    /// Refreshes what the page shows now, whatever the schedule.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        // Only when a reading will come back to end it: the button spins until then.
        for demand in self.demands.iter().flatten() {
            demand.refresh();
            self.refreshing = true;
        }
        cx.notify();
    }

    /// Shows use since the last refresh or since the period started, on every page
    /// but Memory.
    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.update_demands(cx);
        cx.notify();
    }

    /// Starts the period afresh: the next refresh, at once, is its first
    /// reading, and the one after it gives the first figures.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.period_data = None;
        self.data.update(cx, |data, _| data.clear_period());
        cx.notify();
    }

    /// Selects an application the user clicked, or unselects it when it was
    /// selected. On the CPU page it is sampled at once, so its threads are
    /// described without waiting for the next refresh.
    fn select(&mut self, key: String, cx: &mut Context<Self>) {
        if self.selected.as_deref() == Some(key.as_str()) {
            self.unselect(cx);
            return;
        }
        if self.page == Page::Cpu
            && self.period == Period::LastRefresh
            && self.inspect(Some(&key), cx)
        {
            self.data.read(cx).request(AppPart::Cpu);
        }
        self.selected = Some(key);
        cx.notify();
    }

    /// Sizes the detail panel to `share` of the page (`None`: its usual
    /// width) and saves it in the settings after `delay`, unless it changes
    /// again before.
    fn set_detail_share(&mut self, share: Option<f32>, delay: Duration, cx: &mut Context<Self>) {
        self.detail_share = share;
        cx.notify();
        self.save_detail = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |_, cx| {
                cx.update_global::<Settings, _>(|settings, _| {
                    if settings.detail_share != share {
                        settings.detail_share = share;
                        if let Err(e) = settings.save() {
                            tracing::warn!("cannot save settings: {e:#}");
                        }
                    }
                });
            });
        }));
    }

    /// Unselects the selected application, closing the detail panel.
    fn unselect(&mut self, cx: &mut Context<Self>) {
        self.selected = None;
        self.inspect(None, cx);
        cx.notify();
    }

    /// Has CPU samples describe the threads of `key`'s application from the next
    /// one on; returns whether that changed.
    fn inspect(&self, key: Option<&str>, cx: &mut App) -> bool {
        self.data.update(cx, |data, _| data.inspect(key))
    }

    /// The network data shown has traffic per process (elevated).
    fn traffic(&self) -> bool {
        self.network.as_ref().is_some_and(|n| n.traffic)
    }

    fn sort(&self) -> Sort {
        self.sorts[self.page as usize]
    }

    /// Explains unreadable processes and what would make them readable; when not
    /// elevated, offers the elevated restart as a link.
    fn access_notice(&self, a: &Attribution, cx: &mut Context<Self>) -> Note {
        let unreadable = format!(
            "{} of {} processes could not be read",
            a.inaccessible_processes,
            a.processes.len()
        );
        let short = format!("{} processes unreadable", a.inaccessible_processes);
        let effect = "only their private memory is known, so shared and total figures \
                      marked \"≥\" are lower bounds (\"–\": unknown).";
        if self.elevated {
            let text = format!("{unreadable} (protected processes); {effect}");
            return Note::warning(notice(text.clone()), text, short);
        }
        self.restart_note(
            format!(
                "{unreadable} (other users' processes, services, protected processes); \
                 {effect} Windows also hides from non-administrators how many processes \
                 share memory without a file, so those sharers and fair shares are \
                 estimated (*). "
            ),
            "to read most processes and get exact share counts.",
            short,
            cx,
        )
    }

    /// A warning note ending in the restart link followed by `after`.
    fn restart_note(
        &self,
        text: String,
        after: &str,
        short: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Note {
        let full = format!("{text}{RESTART_LINK} {after}");
        Note::warning(self.restart_notice(text, after, cx), full, short)
    }

    /// A notice ending in the restart link followed by `after`.
    fn restart_notice(&self, text: String, after: &str, cx: &mut Context<Self>) -> Div {
        let link_start = text.len();
        let text = format!("{text}{RESTART_LINK} {after}");
        let link = link_start..link_start + RESTART_LINK.len();
        let accent = rgb(theme::accent()).into();
        let styled = StyledText::new(text).with_highlights([(
            link.clone(),
            HighlightStyle {
                color: Some(accent),
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(accent),
                    wavy: false,
                }),
                ..Default::default()
            },
        )]);
        let view = cx.entity().downgrade();
        notice(InteractiveText::new("restart-elevated", styled).on_click(
            vec![link],
            move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(RestartElevated));
            },
        ))
    }

    /// How the data is refreshed (a chip, in full in its tooltip), when it is
    /// from and the refresh button: the end of the header's first line. Short,
    /// so the page tabs keep their room.
    fn refresh_stamp(&self, fit: Fit, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>();
        let battery = self.power == PowerSource::Battery;
        let (schedule, full) = match settings.applications_schedule(self.power) {
            Schedule::Every(interval) if interval.as_secs() >= 60 => {
                let minutes = interval.as_secs() / 60;
                (
                    format!("every {minutes} min"),
                    format!("Refreshes every {minutes} min (Settings)."),
                )
            }
            Schedule::Every(interval) => {
                let seconds = interval.as_secs();
                (
                    format!("every {seconds} s"),
                    format!("Refreshes every {seconds} s (Settings)."),
                )
            }
            Schedule::Manual if battery => (
                "manual".into(),
                "On battery: refreshes only when asked (Settings).".into(),
            ),
            Schedule::Manual => (
                "manual".into(),
                "Refreshes only when asked (Settings).".into(),
            ),
        };
        let chip = match (battery, fit) {
            (true, Fit::Narrow) | (false, _) => schedule,
            (true, _) => format!("On battery · {schedule}"),
        };
        let updated = self.updated_at.map(|t| match fit {
            Fit::Narrow => t.to_string(),
            _ => format!("Updated {t}"),
        });
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(theme::text_muted()))
            .child(
                div()
                    .id("refresh-schedule")
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .tooltip(tooltip::text(full))
                    .when(battery, |d| {
                        d.child(div().size(px(6.)).rounded_sm().bg(rgb(theme::warning())))
                    })
                    .child(chip),
            )
            .children(updated)
            .child(
                Button::new("refresh")
                    .outline()
                    .small()
                    .icon(Icon::empty().path(REFRESH_ICON))
                    // Spins the icon until the refresh's data arrives: an
                    // animation only while work runs, none at rest.
                    .loading(self.refreshing)
                    .loading_icon(Icon::empty().path(REFRESH_ICON))
                    .tooltip(if self.refreshing {
                        "Refreshing…"
                    } else {
                        "Refresh now"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        if !this.refreshing {
                            this.refresh(cx);
                        }
                    })),
            )
    }

    /// What the figures cover, notices and legends, under the table: in full,
    /// or one line of their short forms (each in full in its tooltip), so the
    /// table keeps its height.
    fn footer(&self, notes: Vec<Note>, cx: &mut Context<Self>) -> Div {
        let open = self.footer_open;
        let content = if open {
            div()
                .flex_col()
                .gap_1()
                .children(notes.into_iter().map(|note| note.full))
        } else {
            let (mut infos, mut warnings, mut legends) = (Vec::new(), Vec::new(), Vec::new());
            for (i, note) in notes.into_iter().enumerate() {
                match note.kind {
                    NoteKind::Info => infos.push(
                        div()
                            .id(("footer-note", i))
                            .min_w(px(0.))
                            .truncate()
                            .child(format!("ⓘ {}", note.short))
                            .tooltip(tooltip::text(note.text)),
                    ),
                    NoteKind::Warning => warnings.push(
                        div()
                            .id(("footer-note", i))
                            // Warnings matter more than the explanations,
                            // which give way first.
                            .flex_none()
                            .px_2()
                            .rounded_md()
                            .border_1()
                            .border_color(rgb(theme::border()))
                            .bg(rgb(theme::chrome()))
                            .cursor_pointer()
                            .child(format!("⚠ {}", note.short))
                            .tooltip(tooltip::text(note.text))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.footer_open = true;
                                cx.notify();
                            })),
                    ),
                    NoteKind::Legend => legends.push(note.full.flex_none().flex_nowrap()),
                }
            }
            div()
                .items_center()
                .gap_4()
                .overflow_hidden()
                .text_xs()
                .text_color(rgb(theme::text_muted()))
                .children(infos)
                .child(div().flex_1())
                .children(warnings)
                .children(legends)
        };
        div()
            .flex_none()
            .flex()
            .items_start()
            .gap_2()
            .px_4()
            .py_2()
            .border_t_1()
            .border_color(rgb(theme::border()))
            .child(content.flex().flex_1().min_w(px(0.)))
            .child(
                Button::new("footer-toggle")
                    .ghost()
                    .xsmall()
                    .icon(Icon::empty().path(if open {
                        CHEVRON_DOWN_ICON
                    } else {
                        CHEVRON_UP_ICON
                    }))
                    .tooltip(if open {
                        "One line of short notes"
                    } else {
                        "Show the notes in full"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.footer_open = !this.footer_open;
                        cx.notify();
                    })),
            )
    }

    /// The button in the detail panel's top-right corner that unselects the
    /// application.
    fn close_detail(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id("close-detail")
            .absolute()
            .top(px(8.))
            .right(px(8.))
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(rgb(theme::border())))
            .tooltip(tooltip::text("Close"))
            .on_click(cx.listener(|this, _, _, cx| this.unselect(cx)))
            .child(
                svg()
                    .path(CLOSE_ICON)
                    .size(px(12.))
                    .text_color(rgb(theme::text_muted())),
            )
    }

    /// The name filter and the page's options: the header's second line.
    /// Filters on the left, the page's options on the right; they wrap only
    /// when even the menus do not fit.
    fn controls(&self, fit: Fit, cx: &mut Context<Self>) -> Div {
        let compact = fit != Fit::Wide;
        // No `min_w(0)`: the group keeps the filter's minimum and Show, so when
        // they and the options do not fit the options wrap onto a line of their own
        // instead of overlapping Show.
        let filters = div()
            .flex_1()
            .flex()
            .items_center()
            .gap_3()
            .child(
                // Gives way to the options in a narrow page.
                div().flex_1().min_w(px(120.)).max_w(px(260.)).child(
                    Input::new(&self.query_input)
                        .small()
                        .cleanable(true)
                        .prefix(
                            Icon::empty()
                                .path(SEARCH_ICON)
                                .text_color(rgb(theme::text_muted())),
                        ),
                ),
            )
            .child(choice(
                "show",
                "Show",
                &[
                    (None, "All"),
                    (Some(AppKind::Application), "Apps"),
                    (Some(AppKind::Service), "Services"),
                    (Some(AppKind::Windows), "Windows"),
                    (Some(AppKind::Kernel), "Kernel"),
                ],
                self.filter,
                compact,
                cx,
                |this, kind, cx| {
                    this.filter = kind;
                    cx.notify();
                },
            ));
        let options = div()
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .when(self.page == Page::Summary, |d| {
                d.child(summary::controls(self, compact, cx))
            })
            // One period for every page showing use over time.
            .when(self.page.has_period(), |d| {
                d.child(period::controls(self, cx))
            })
            .when(self.page == Page::Memory, |d| {
                d.children(memory::controls(self, compact, cx))
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_4()
            .gap_y_2()
            .child(filters)
            .child(options)
    }

    /// A row of the shown page's table; `i` is its index.
    fn table_row(&self, i: usize, row: TableRow, cx: &mut Context<Self>) -> Option<RowCells> {
        match (self.page, self.since_clear()) {
            (Page::Summary, false) => summary::row(self, i, row, cx),
            (Page::Summary, true) => summary_period::row(self, i, row, cx),
            (Page::Cpu, false) => cpu::row(self, i, row, cx),
            (Page::Cpu, true) => period::row(self, i, row, cx),
            (Page::Memory, _) => memory::row(self, i, row, cx),
            (Page::Network, false) => network::row(self, i, row, cx),
            (Page::Network, true) => network_period::row(self, i, row, cx),
            (Page::Disk, false) => disk::row(self, i, row, cx),
            (Page::Disk, true) => disk_period::row(self, i, row, cx),
            (Page::Gpu, false) => gpu::row(self, i, row, cx),
            (Page::Gpu, true) => gpu_period::row(self, i, row, cx),
            (Page::Npu, false) => npu::row(self, i, row, cx),
            (Page::Npu, true) => npu_period::row(self, i, row, cx),
            (Page::Power, _) => energy::row(self, i, row, cx),
        }
    }

    /// The cells of the table's row `i`; the table asks for a row as it lays
    /// it out, so only rows in view are built.
    fn row_cells(&mut self, i: usize, cx: &mut Context<Self>) -> Option<RowCells> {
        let row = *self.rows.get(i)?;
        self.table_row(i, row, cx)
    }

    /// The cells of the totals row, on a page that has one.
    fn totals_cells(&self) -> Option<RowCells> {
        summary::totals_row(self)
    }

    /// Sorts the shown page's table by `column`, or reverses it when it is
    /// sorted by it already.
    fn sort_by(&mut self, column: Column, cx: &mut Context<Self>) {
        let page = self.page as usize;
        self.sorts[page] = self.sorts[page].clicked(column);
        cx.notify();
    }

    /// The shown page shows use since the period started (every page with a
    /// period follows the one Period choice).
    fn since_clear(&self) -> bool {
        self.period == Period::SinceClear && self.page.has_period()
    }

    /// The table's columns: the frozen name, the page's own and, on pages with
    /// one, the bar. The name takes what the others leave of the table's
    /// width, at least `NAME_MIN`; a narrower table scrolls sideways.
    fn table_columns(&self, columns: &[ColumnSpec], bar: bool) -> Vec<TableCol> {
        let others = columns.iter().map(|c| c.width).sum::<f32>() + if bar { COL_BAR } else { 0. };
        let name = name_width(f32::from(self.table_width), others);
        let mut cols = Vec::with_capacity(columns.len() + 2);
        cols.push(TableCol {
            key: "name".into(),
            label: "Name",
            width: name,
            tooltip: None,
            sort: Some(Column::Name),
            right: false,
        });
        cols.extend(columns.iter().map(|c| TableCol {
            key: format!("{:?}", c.column).into(),
            label: c.label,
            width: c.width,
            tooltip: c.tooltip,
            sort: Some(c.column),
            right: true,
        }));
        if bar {
            cols.push(TableCol {
                key: "bar".into(),
                label: "",
                width: COL_BAR,
                tooltip: None,
                sort: None,
                right: false,
            });
        }
        cols
    }

    /// The row of an application: selectable, with an expander when it has
    /// several processes, its kind icon and name, and its process count. The
    /// caller adds the values.
    fn app_row(&self, i: usize, app: AppIdentity, cx: &mut Context<Self>) -> RowCells {
        let key = app.key.to_string();
        let is_selected = self.selected.as_deref() == Some(app.key);
        // A single process is already the whole row; the detail panel names it.
        let expandable = app.processes.len() > 1;
        let expanded = expandable && self.expanded.contains(app.key);
        let expander = div()
            .id(("expand", i))
            .flex_none()
            .size(px(EXPANDER))
            .flex()
            .items_center()
            .justify_center()
            .when(expandable, |d| {
                let key = key.clone();
                d.rounded_sm()
                    .hover(|s| s.bg(rgb(theme::border())))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&key) {
                            this.expanded.insert(key.clone());
                        }
                        // Expanding or collapsing does not select the row.
                        cx.stop_propagation();
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(if expanded {
                                CHEVRON_DOWN_ICON
                            } else {
                                CHEVRON_RIGHT_ICON
                            })
                            .size(px(12.))
                            .text_color(rgb(theme::text_muted())),
                    )
            });
        RowCells::new()
            .selects(key, is_selected)
            .dim(app.exited)
            .child(
                name_cell()
                    .gap_2()
                    .child(expander)
                    .child(kind_icon(("app-kind", i), app.kind))
                    .child(div().min_w(px(0.)).truncate().child(app.name.to_string())),
            )
            .child(cell(app.processes.len().to_string()))
    }
}

/// Width of the name column: what the other columns leave of the table's
/// `table` width (its border and a pixel of rounding off), at least
/// `NAME_MIN`.
fn name_width(table: f32, others: f32) -> f32 {
    crate::components::table::fill_width(table, others, NAME_MIN)
}

/// The detail panel's width on a page `page` wide: `wanted` (as dragged),
/// leaving the table at least `DETAIL_TABLE_MIN`, but never under
/// `DETAIL_MIN`, however narrow the page.
fn detail_width(wanted: f32, page: f32) -> f32 {
    wanted.min(page - DETAIL_TABLE_MIN).max(DETAIL_MIN)
}

/// The detail panel's width on a page `page` wide, `share` of it (as last
/// dragged), or `DETAIL_WIDTH` when it was never dragged; within the limits
/// of [`detail_width`].
fn detail_width_of(share: Option<f32>, page: f32) -> f32 {
    detail_width(share.map_or(DETAIL_WIDTH, |s| s * page), page)
}

/// The share of a page `page` wide that a panel dragged to `wanted` takes,
/// within the limits of [`detail_width`]; `None` before the page was laid out.
fn detail_share(wanted: f32, page: f32) -> Option<f32> {
    (page > 0.).then(|| detail_width(wanted, page) / page)
}

/// What a drag of the detail panel's edge carries; it draws nothing.
#[derive(Clone, Copy)]
struct ResizeDetail;

impl Render for ResizeDetail {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

/// Records in the view the width its parent was laid out at, and re-renders
/// the view when it changed (the layout depends on it).
fn measure(
    view: WeakEntity<ApplicationsView>,
    slot: fn(&mut ApplicationsView) -> &mut Pixels,
) -> impl IntoElement {
    crate::components::table::measure(view, slot)
}

/// One of a few options: a labelled button group where there is room, else a
/// button naming the choice that opens a menu of them.
fn choice<T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    options: &[(T, &'static str)],
    current: T,
    compact: bool,
    cx: &mut Context<ApplicationsView>,
    pick: fn(&mut ApplicationsView, T, &mut Context<ApplicationsView>),
) -> Div {
    let options = options.iter().copied();
    let control = div().flex_none().flex().items_center().gap_2();
    if compact {
        control.child(choice::menu(id, label, options, current, cx, pick))
    } else {
        control
            .child(muted(label))
            .child(choice::buttons(id, options, current, cx, pick))
    }
}

impl crate::views::MinSize for ApplicationsView {
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(px(MIN_WIDTH), px(MIN_HEIGHT))
    }
}

impl Render for ApplicationsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fit = Fit::of(f32::from(self.width));
        let view = cx.entity().downgrade();
        let pages = Page::shown(self.present);
        // The overflow menu only when the tabs do not fit (it would show
        // regardless): known from the tabs' scroll range at the last layout,
        // which changes only with the page's width, which re-renders.
        let overflow = self.tabs_scroll.max_offset().x > px(0.);
        let tabs = TabBar::new("app-pages")
            .underline()
            .small()
            .track_scroll(&self.tabs_scroll)
            .menu(overflow)
            .selected_index(pages.iter().position(|&p| p == self.page).unwrap_or(0))
            .children(pages.iter().map(|page| Tab::new().label(page.label())))
            .suffix(self.refresh_stamp(fit, cx))
            // `RootView` owns navigation: it shows the page and remembers it.
            .on_click(cx.listener(move |_, ix: &usize, _, cx| {
                if let Some(&page) = pages.get(*ix) {
                    cx.emit(ShowPage(page));
                }
            }));
        let header = div()
            .flex_none()
            .px_4()
            .pt_1()
            .pb_3()
            .flex()
            .flex_col()
            .gap_3()
            .child(tabs)
            .child(self.controls(fit, cx));
        // The page: one framed panel of header, table and footer.
        let frame = div()
            .size_full()
            .flex()
            .flex_col()
            .rounded_lg()
            .border_1()
            .border_color(rgb(theme::border()))
            .bg(rgb(theme::panel()))
            .overflow_hidden()
            .child(header);
        let root = div()
            .relative()
            .size_full()
            .p_4()
            .child(measure(view.clone(), |v| &mut v.width));
        let notice_body = |text: AnyElement| div().p_4().child(text);

        let since_clear = self.since_clear();
        // Traffic over a period is counted only elevated, and only by the trace.
        let no_traffic = self
            .period_data
            .as_ref()
            .is_some_and(|p| p.network.is_none());
        if self.page == Page::Network && since_clear && (!self.elevated || no_traffic) {
            let unavailable = network_period::unavailable(self, cx).into_any_element();
            return root.child(frame.child(notice_body(unavailable)));
        }
        if self.page == Page::Power && !self.elevated {
            let unavailable = energy::unavailable(self, cx).into_any_element();
            return root.child(frame.child(notice_body(unavailable)));
        }
        let sort = self.sort();
        let selected = self.selected.as_deref();
        let rows = match (self.page, since_clear) {
            (Page::Summary, false) => summary::rows(self, sort, selected),
            (Page::Summary, true) => summary_period::rows(self, sort, selected),
            (Page::Cpu, false) => cpu::rows(self, sort, selected),
            (Page::Cpu, true) => period::rows(self, sort, selected),
            (Page::Memory, _) => memory::rows(self, sort, selected),
            (Page::Network, false) => network::rows(self, sort, selected),
            (Page::Network, true) => network_period::rows(self, sort, selected),
            (Page::Disk, false) => disk::rows(self, sort, selected),
            (Page::Disk, true) => disk_period::rows(self, sort, selected),
            (Page::Gpu, false) => gpu::rows(self, sort, selected),
            (Page::Gpu, true) => gpu_period::rows(self, sort, selected),
            (Page::Npu, false) => npu::rows(self, sort, selected),
            (Page::Npu, true) => npu_period::rows(self, sort, selected),
            (Page::Power, _) => energy::rows(self, sort, selected),
        };
        let Some(Rows { rows, selected }) = rows else {
            return root.child(
                frame.child(notice_body(
                    muted(match (self.page, since_clear) {
                        (Page::Memory, _) => "Scanning the working sets of all processes…",
                        (_, true) => "Measuring use since the start…",
                        (Page::Network, false) => "Listing every process's connections…",
                        (Page::Summary | Page::Cpu | Page::Disk, false) => {
                            "Measuring processor use…"
                        }
                        (Page::Gpu, false) => "Measuring GPU use…",
                        (Page::Npu, false) => "Measuring NPU use…",
                        (Page::Power, _) if self.cpu.is_some() => energy::WAITING,
                        (Page::Power, _) => "Measuring processor use…",
                    })
                    .into_any_element(),
                )),
            );
        };
        self.inspect(
            selected
                .as_deref()
                .filter(|_| self.page == Page::Cpu && self.period == Period::LastRefresh),
            cx,
        );

        let (status, columns, bar) = match (self.page, since_clear) {
            (Page::Summary, false) => (
                summary::status(self, cx),
                summary::columns(
                    self.values,
                    self.traffic(),
                    self.disk.is_some(),
                    self.gpu.is_some(),
                    self.npu.is_some(),
                    self.elevated,
                ),
                false,
            ),
            (Page::Summary, true) => (
                summary_period::status(self, cx),
                summary_period::columns(self),
                false,
            ),
            (Page::Cpu, false) => (cpu::status(self, cx), cpu::columns(), true),
            (Page::Cpu, true) => (period::status(self), period::columns(), true),
            (Page::Memory, _) => (
                memory::status(self, cx),
                memory::columns(self.mode, self.device_memory),
                true,
            ),
            (Page::Network, false) => (
                network::status(self, cx),
                network::columns(self.traffic()),
                self.traffic(),
            ),
            (Page::Network, true) => (
                network_period::status(self),
                network_period::columns(),
                true,
            ),
            (Page::Disk, false) => (disk::status(self, cx), disk::columns(self), true),
            (Page::Disk, true) => (
                disk_period::status(self, cx),
                disk_period::columns(self),
                true,
            ),
            (Page::Gpu, false) => (
                gpu::status(self),
                gpu::columns(self.discrete_gpu, self.gpu_memory.is_some()),
                true,
            ),
            (Page::Gpu, true) => (gpu_period::status(self), gpu_period::columns(), true),
            (Page::Npu, false) => (npu::status(self), npu::columns(), false),
            (Page::Npu, true) => (npu_period::status(self), npu_period::columns(), false),
            (Page::Power, _) => (
                energy::status(self, cx),
                energy::columns(self.present.npu),
                true,
            ),
        };
        let detail = selected.and_then(|key| match (self.page, since_clear) {
            (Page::Summary, false) => summary::detail(self, &key, cx),
            (Page::Summary, true) => summary_period::detail(self, &key, cx),
            (Page::Cpu, false) => cpu::detail(self, &key, cx),
            (Page::Cpu, true) => period::detail(self, &key, cx),
            (Page::Memory, _) => memory::detail(self, &key, cx),
            (Page::Network, false) => network::detail(self, &key),
            (Page::Network, true) => network_period::detail(self, &key),
            (Page::Disk, false) => disk::detail(self, &key),
            (Page::Gpu, false) => gpu::detail(self, &key),
            (Page::Gpu, true) => gpu_period::detail(self, &key),
            (Page::Npu, false) => npu::detail(self, &key),
            (Page::Npu, true) => npu_period::detail(self, &key),
            (Page::Disk, true) => disk_period::detail(self, &key),
            (Page::Power, _) => energy::detail(self, &key),
        });

        let table_columns = self.table_columns(&columns, bar);
        let empty = if self.filter.is_none() && self.query.trim().is_empty() {
            "Nothing to list."
        } else {
            "No application matches the filters."
        };
        let count = rows.len();
        self.summary_totals = (self.page == Page::Summary && !since_clear)
            .then(|| summary::totals(self, &rows))
            .flatten();
        let totals =
            self.summary_totals.is_some() && count > 0 && cx.global::<Settings>().totals.is_on();
        self.rows = rows;
        self.table.update(cx, |table, cx| {
            if table
                .delegate_mut()
                .set(count, totals, table_columns, sort, empty)
            {
                table.refresh(cx);
            }
            table.set_frozen_rows(usize::from(totals), cx);
        });

        let body = div()
            .id("app-body")
            .flex_1()
            .min_h(px(0.))
            .flex()
            .border_t_1()
            .border_color(rgb(theme::border()))
            // Dragging the detail panel's edge: the panel ends at the body's
            // right edge, so it is as wide as from the pointer to there.
            // The share is of the page's width, as the panel is drawn.
            .on_drag_move(cx.listener(|this, e: &DragMoveEvent<ResizeDetail>, _, cx| {
                let wanted = f32::from(e.bounds.right() - e.event.position.x);
                let share = detail_share(wanted, f32::from(this.width));
                if share.is_some() && share != this.detail_share {
                    this.set_detail_share(share, DETAIL_SAVE_DELAY, cx);
                }
            }))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(measure(view, |v| &mut v.table_width))
                    .child(crate::components::table::table(&self.table)),
            )
            .children(detail.map(|panel| {
                // Part of the frame: no box of its own.
                let panel = panel.border_0().rounded_none();
                let width = detail_width_of(self.detail_share, f32::from(self.width));
                div()
                    .relative()
                    .w(px(width))
                    .flex_none()
                    .h_full()
                    .child(
                        scroll_y("app-detail", &self.detail_scroll, panel)
                            .size_full()
                            .child(self.close_detail(cx)),
                    )
                    // Its hairline is the border between table and panel.
                    .child(
                        resize_handle::<ResizeDetail, ResizeDetail>(
                            "detail-edge",
                            Axis::Horizontal,
                        )
                        .inside(HandleEdge::Leading)
                        .on_drag(ResizeDetail, |drag, _, _, cx| cx.new(|_| *drag))
                        .on_double_click(cx.listener(|this, _, _, cx| {
                            this.set_detail_share(None, Duration::ZERO, cx);
                        }))
                        .tooltip(tooltip::text(
                            "Drag to resize; double-click for the usual width",
                        )),
                    )
            }));
        root.child(
            frame
                .child(body)
                .when(!status.is_empty(), |d| d.child(self.footer(status, cx))),
        )
    }
}

/// The row of a process of an expanded application, indented under the
/// application's name; `row` is its index in the table. The caller adds the
/// values; the process count is left empty.
fn process_row(row: usize, p: ProcessIdentity, app_image: Option<&str>) -> RowCells {
    // A window title says the most; the image name only when it is not the
    // application's own or there is no role to tell the processes apart.
    let label = p.window_titles.first().cloned().or_else(|| {
        (p.role.is_none() || !app_image.is_some_and(|image| p.name.eq_ignore_ascii_case(image)))
            .then(|| p.name.to_string())
    });
    let suffix = match &p.exit {
        Some(exit) => Some(exit_label(exit)),
        None => more_windows(p.window_titles),
    };
    RowCells::new()
        .dim(p.exit.is_some())
        .child(
            name_cell()
                .id(("process-name", row))
                .gap_2()
                .tooltip(tooltip::text(process_tooltip(&p)))
                // Under the application's kind icon.
                .child(div().flex_none().w(px(EXPANDER)))
                .children(p.role.map(role_badge))
                // Before the label, which takes what is left and truncates.
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::text_muted()))
                        .child(p.pid.to_string()),
                )
                .children(label.map(|label| div().flex_1().min_w(px(0.)).truncate().child(label)))
                // The other windows are listed in the tooltip.
                .children(suffix.map(|suffix| {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::text_muted()))
                        .child(suffix)
                })),
        )
        .child(div())
}

/// Most characters of a command line shown in a tooltip.
const COMMAND_LINE_CHARS: usize = 600;
/// Most window titles listed in a tooltip.
const TOOLTIP_WINDOWS: usize = 20;

/// The windows after the first, which the label shows: "+2 windows".
fn more_windows(titles: &[String]) -> Option<String> {
    match titles.len() {
        0 | 1 => None,
        2 => Some("+1 window".into()),
        n => Some(format!("+{} windows", n - 1)),
    }
}

/// Image, PID, role, window titles and command line of a process.
fn process_tooltip(p: &ProcessIdentity) -> String {
    let mut text = format!("{} · PID {}", p.name, p.pid);
    if let Some(role) = p.role {
        text.push_str(&format!(" · {role}"));
    }
    match p.window_titles {
        [] => {}
        [title] => text.push_str(&format!("\nWindow: {title}")),
        titles => {
            text.push_str("\nWindows:");
            for title in titles.iter().take(TOOLTIP_WINDOWS) {
                text.push_str(&format!("\n  {title}"));
            }
            if titles.len() > TOOLTIP_WINDOWS {
                text.push_str(&format!("\n  … {} more", titles.len() - TOOLTIP_WINDOWS));
            }
        }
    }
    match (p.command_line, &p.exit) {
        (Some(command_line), _) => {
            let mut chars = command_line.chars();
            let shown: String = chars.by_ref().take(COMMAND_LINE_CHARS).collect();
            let more = if chars.next().is_some() { "…" } else { "" };
            text.push_str(&format!("\n{shown}{more}"));
        }
        // Seen only after it had exited: there was no command line to read.
        (None, Some(_)) => {}
        (None, None) => {
            text.push_str("\nCommand line not readable (another user's or a protected process).")
        }
    }
    if let Some(exit) = &p.exit {
        text.push_str(&format!("\n{}", exit_description(exit)));
    }
    text
}

/// Exited processes are listed a while longer, dimmed.
const EXITED_OPACITY: f32 = 0.5;

/// "exited 12:44:17", next to an exited process's name.
fn exit_label(exit: &ExitInfo) -> String {
    match rwpi_data::collectors::power::clock_time_of(exit.time) {
        Some(at) => format!("exited {at}"),
        None => "exited".into(),
    }
}

/// When and how a process ended, and whether its processor time is estimated.
fn exit_description(exit: &ExitInfo) -> String {
    let mut text = match rwpi_data::collectors::power::clock_time_of(exit.time) {
        Some(at) => format!("Exited at {at}"),
        None => "Exited".into(),
    };
    if let Some(code) = exit.code {
        text.push_str(&format!(" with exit code {code}"));
        if code > 0xFFFF {
            text.push_str(&format!(" (0x{code:08X})"));
        }
    }
    text.push('.');
    if exit.estimated {
        text.push_str(
            " It was gone before it could be opened: its processor time is estimated \
             from the cycles its exit event reports, and not split into kernel and \
             user mode.",
        );
    }
    text
}

/// How a process is named in a detail panel: its role or image, and PID, and
/// whether it has exited.
fn process_label(p: &ProcessIdentity) -> String {
    let exited = if p.exit.is_some() { " · exited" } else { "" };
    format!("{} · {}{exited}", p.role.unwrap_or(p.name), p.pid)
}

/// The exited processes of an application summed up in one row (see
/// `EXITED_ROWS`); `images` are their image names. The caller adds the values.
fn exited_row(row: usize, images: &[&str]) -> RowCells {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for image in images {
        match counts
            .iter_mut()
            .find(|(name, _)| name.eq_ignore_ascii_case(image))
        {
            Some((_, n)) => *n += 1,
            None => counts.push((image, 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    let tooltip = counts
        .iter()
        .take(TOOLTIP_WINDOWS)
        .map(|(name, n)| format!("{n} × {name}"))
        .collect::<Vec<_>>()
        .join("\n");
    RowCells::new()
        .dim(true)
        .child(
            name_cell()
                .id(("exited-name", row))
                .gap_2()
                .tooltip(tooltip::text(format!(
                    "Exited in the last 10 seconds:\n{tooltip}"
                )))
                .child(div().flex_none().w(px(EXPANDER)))
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .child(format!("{} exited processes", images.len())),
                ),
        )
        .child(div())
}

/// What a process does in its application, e.g. "Renderer".
fn role_badge(role: &str) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .bg(rgb(theme::border()))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .child(role.to_string())
}

/// Name, kind, process count, image path and services of an application: the
/// top of every detail panel.
fn app_header(
    name: &str,
    kind: AppKind,
    processes: usize,
    path: Option<&str>,
    services: &[Service],
) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        // Clear of the close button in the panel's corner.
                        .pr(px(24.))
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(name.to_string()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(kind_icon("detail-kind", kind))
                        .child(muted(format!(
                            "{} · {}",
                            kind.label(),
                            match processes {
                                1 => "1 process".to_string(),
                                n => format!("{n} processes"),
                            }
                        ))),
                ),
        )
        .child(muted(path.map_or_else(
            || kind_description(kind).to_string(),
            wrappable_path,
        )))
        .when(!services.is_empty(), |d| {
            d.child(crate::components::widgets::heading("Services"))
                .children(services.iter().map(|s| {
                    div()
                        .text_xs()
                        .child(service_name(s).to_string())
                        .child(muted(s.name.clone()))
                }))
        })
}

/// Icon of an application kind, naming the kind in a tooltip.
fn kind_icon(id: impl Into<ElementId>, kind: AppKind) -> Stateful<Div> {
    let (icon, color) = match kind {
        AppKind::Application => (KIND_APP_ICON, theme::kind_app()),
        AppKind::Service => (KIND_SERVICE_ICON, theme::KIND_SERVICE),
        AppKind::Windows => (KIND_WINDOWS_ICON, theme::KIND_WINDOWS),
        AppKind::Kernel => (KIND_KERNEL_ICON, theme::KIND_KERNEL),
    };
    // A tinted tile behind the glyph: colour tells kinds apart at a glance, the
    // shape still does without colour vision.
    div()
        .id(id)
        .flex_none()
        .size(px(KIND_ICON))
        .rounded_md()
        .bg(rgba(color << 8 | theme::KIND_TILE_ALPHA))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(tooltip::text(kind.label()))
        .child(svg().path(icon).size(px(14.)).text_color(rgb(color)))
}

/// Lets a path wrap after each directory separator instead of only where the
/// line breaker finds a word boundary (after the drive's colon).
fn wrappable_path(path: &str) -> String {
    path.replace('\\', "\\\u{200B}")
}

/// Shown in place of the image path for groups without one.
fn kind_description(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Kernel => "Part of the Windows kernel; has no program file.",
        AppKind::Application | AppKind::Service | AppKind::Windows => "Program file unknown.",
    }
}

/// A detail panel's row of [`big_number`]s: those that do not fit the panel's
/// width go on to the next line.
fn big_numbers() -> Div {
    div().flex().flex_wrap().gap_x_8().gap_y_3()
}

fn big_number(label: &'static str, value: String) -> Div {
    div().child(muted(label)).child(
        div()
            .text_2xl()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child(value),
    )
}

fn notice(text: impl IntoElement) -> Div {
    div()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::chrome()))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .child(text)
}

/// The content of a name cell: fills the table's cell, its parts in a row.
fn name_cell() -> Div {
    div().size_full().px_2().flex().items_center()
}

/// A right-aligned amount filling the table's cell (the column sets the width).
fn cell(text: impl Into<SharedString>) -> Div {
    crate::components::table::cell(text, true)
}

/// Shading of the largest figure in a column; the smallest non-zero one gets
/// `HEAT_MIN`.
const HEAT_MIN: f64 = 0.07;
const HEAT_MAX: f64 = 0.45;

/// How strongly a cell of `amount` is shaded, of a column whose largest is
/// `max`: none for nothing, else from `HEAT_MIN` up to `HEAT_MAX`.
fn heat(amount: f64, max: f64) -> f64 {
    if amount <= 0. || max <= 0. {
        return 0.;
    }
    HEAT_MIN + (HEAT_MAX - HEAT_MIN) * (amount / max).min(1.)
}

/// A figure shaded in `color` by its share of its column's largest, `max`,
/// so heavy users stand out; nothing shows as a faint "·". Without an
/// `amount` ("–"), the text as it is.
fn amount_cell(text: String, amount: Option<f64>, max: f64, color: u32) -> Div {
    if amount.is_some_and(|a| a <= 0.) {
        return cell("·").text_color(rgb(theme::text_muted()));
    }
    let alpha = heat(amount.unwrap_or(0.), max);
    let figure = cell(text).px_1().font_weight(gpui::FontWeight::SEMIBOLD);
    div().size_full().px_1().py(px(5.)).child(if alpha > 0. {
        figure
            .rounded(px(4.))
            .bg(rgba((color << 8) | (alpha * 255.).round() as u32))
    } else {
        figure
    })
}

/// A figure of the totals row.
fn total_cell(text: String) -> Div {
    cell(text)
        .bg(rgb(theme::chrome()))
        .text_sm()
        .text_color(rgb(theme::text_muted()))
}

/// The totals row's name cell.
fn total_name_cell(text: String) -> Div {
    name_cell().bg(rgb(theme::chrome())).text_sm().child(text)
}

/// The bar column of a row.
fn bar_cell(bar: Div) -> Div {
    div().size_full().px_2().flex().items_center().child(bar)
}

/// One coloured part of a bar.
#[derive(Clone, Copy)]
struct Part {
    color: u32,
    amount: f64,
}

/// A full-width bar of what `parts` are made of, whatever their total, so rows
/// compare by structure rather than size (the columns give the sizes).
fn composition_bar(parts: &[Part], height: gpui::Pixels) -> Div {
    stacked_bar(parts, parts.iter().map(|part| part.amount).sum(), height)
}

/// One continuous horizontal bar, segment lengths relative to `max`; only the
/// bar's outer ends are rounded so the segments read as parts of a single bar.
fn stacked_bar(parts: &[Part], max: f64, height: gpui::Pixels) -> Div {
    let visible: Vec<_> = parts.iter().filter(|part| part.amount > 0.).collect();
    let last = visible.len().saturating_sub(1);
    let radius = px(3.);
    div()
        .w_full()
        .h(height)
        .flex()
        .children(visible.into_iter().enumerate().map(|(i, part)| {
            div()
                .h_full()
                .w(gpui::relative(
                    (part.amount / if max > 0. { max } else { 1. }) as f32,
                ))
                .bg(rgb(part.color))
                .when(i == 0, |d| d.rounded_l(radius))
                .when(i == last, |d| d.rounded_r(radius))
        }))
}

/// A full-width bar with a legend row per part: label, colour and value.
fn breakdown_detail(parts: &[(&'static str, Part, String)], max: f64) -> Div {
    let bar: Vec<Part> = parts.iter().map(|(_, part, _)| *part).collect();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(stacked_bar(&bar, max, px(18.)))
        .children(parts.iter().map(|(label, part, value)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(swatch(part.color))
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(theme::text_muted()))
                        .child(*label),
                )
                .child(value.clone())
        }))
}

fn legend(items: &[(&'static str, u32)]) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x_5()
        .gap_y_1()
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .children(items.iter().map(|&(label, color)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(swatch(color))
                .child(label)
        }))
}

fn small_header(first: &'static str, rest: [&'static str; 3]) -> Div {
    div()
        .flex()
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .border_b_1()
        .border_color(rgb(theme::border()))
        .pb_1()
        .child(div().flex_1().child(first))
        .children(rest.map(|h| div().w(px(72.)).flex().justify_end().child(h)))
}

fn small_row(first: String, rest: [String; 3]) -> Div {
    div()
        .flex()
        .text_xs()
        .child(div().flex_1().min_w(px(0.)).truncate().child(first))
        .children(rest.map(|v| div().w(px(72.)).flex().justify_end().child(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, processes: usize, commit: u64) -> AppAttribution {
        AppAttribution {
            key: name.to_string(),
            name: name.to_string(),
            processes: (0..processes).collect(),
            private_commit: commit,
            ..Default::default()
        }
    }

    fn rows(
        a: &Attribution,
        filter: Option<AppKind>,
        sort: Sort,
        expanded: &HashSet<String>,
    ) -> Vec<TableRow> {
        let source = memory::Source {
            a,
            mode: SharedMode::Fair,
        };
        table_rows(&source, filter, "", sort, expanded, None).rows
    }

    fn sorted(apps: Vec<AppAttribution>, sort: Sort) -> Vec<String> {
        let a = Attribution {
            apps,
            ..Default::default()
        };
        rows(&a, None, sort, &HashSet::new())
            .into_iter()
            .map(|row| match row {
                TableRow::App(i) => a.apps[i].name.clone(),
                TableRow::Process { .. } | TableRow::Exited { .. } => {
                    unreachable!("nothing is expanded")
                }
            })
            .collect()
    }

    #[test]
    fn clicking_a_column_sorts_names_ascending_and_amounts_descending() {
        let start = Sort::by(Column::Freed);
        assert_eq!(
            start.clicked(Column::Name),
            Sort {
                column: Column::Name,
                descending: false
            }
        );
        assert_eq!(start.clicked(Column::Cpu), Sort::by(Column::Cpu));
    }

    #[test]
    fn clicking_the_sorted_column_reverses_it() {
        let sort = Sort::by(Column::Total);
        assert!(!sort.clicked(Column::Total).descending);
        assert!(
            sort.clicked(Column::Total)
                .clicked(Column::Total)
                .descending
        );
    }

    #[test]
    fn more_windows_counts_those_after_the_first() {
        let with = |n: usize| (0..n).map(|i| format!("w{i}")).collect::<Vec<_>>();
        assert_eq!(more_windows(&with(0)), None);
        assert_eq!(more_windows(&with(1)), None);
        assert_eq!(more_windows(&with(2)).as_deref(), Some("+1 window"));
        assert_eq!(more_windows(&with(4)).as_deref(), Some("+3 windows"));
    }

    /// Two applications, `b` with processes 0 (commit 5) and 1 (commit 9), `a`
    /// a service with process 2.
    fn attribution() -> Attribution {
        let process = |pid: u32, commit: u64| ProcessAttribution {
            pid,
            name: "x.exe".into(),
            private_commit: commit,
            ..Default::default()
        };
        let mut a = app("a", 1, 50);
        a.kind = AppKind::Service;
        a.processes = vec![2];
        let mut b = app("b", 2, 14);
        b.processes = vec![0, 1];
        Attribution {
            processes: vec![process(10, 5), process(11, 9), process(12, 50)],
            apps: vec![b, a],
            ..Default::default()
        }
    }

    #[test]
    fn options_become_menus_in_a_narrow_page() {
        assert_eq!(Fit::of(1400.), Fit::Wide);
        assert_eq!(Fit::of(COMPACT_WIDTH), Fit::Wide);
        assert_eq!(Fit::of(COMPACT_WIDTH - 1.), Fit::Compact);
        assert_eq!(Fit::of(NARROW_WIDTH), Fit::Compact);
        assert_eq!(Fit::of(NARROW_WIDTH - 1.), Fit::Narrow);
        // Before the first layout.
        assert_eq!(Fit::of(0.), Fit::Narrow);
    }

    #[test]
    fn the_name_column_takes_what_the_others_leave() {
        assert_eq!(name_width(1003., 600.), 400.);
        // Never narrower than its minimum: the table scrolls sideways instead.
        assert_eq!(name_width(500., 600.), NAME_MIN);
        assert_eq!(name_width(0., 600.), NAME_MIN);
    }

    #[test]
    fn the_detail_panel_takes_its_dragged_width_within_limits() {
        assert_eq!(detail_width(500., 1600.), 500.);
        // Widened, it leaves the table its least width.
        assert_eq!(detail_width(1500., 1600.), 1600. - DETAIL_TABLE_MIN);
        // Narrowed, or on a narrow page, it keeps its own least width.
        assert_eq!(detail_width(100., 1600.), DETAIL_MIN);
        assert_eq!(detail_width(DETAIL_WIDTH, 400.), DETAIL_MIN);
    }

    #[test]
    fn the_detail_panel_keeps_its_share_of_the_page() {
        // Never dragged: its usual width, whatever the page's.
        assert_eq!(detail_width_of(None, 1600.), DETAIL_WIDTH);
        assert_eq!(detail_width_of(None, 2400.), DETAIL_WIDTH);
        // Dragged to 500 of 1000 px: half of a page twice as wide.
        let share = detail_share(500., 1000.);
        assert_eq!(share, Some(0.5));
        assert_eq!(detail_width_of(share, 2000.), 1000.);
        // Dragged past the limits: the share of the limited width.
        assert_eq!(detail_share(900., 1000.), Some(0.7));
        assert_eq!(detail_share(100., 1000.), Some(0.28));
        // Before the page is laid out, nothing to take a share of.
        assert_eq!(detail_share(500., 0.), None);
        // On a narrower page, the limits still hold.
        assert_eq!(detail_width_of(Some(0.7), 800.), 800. - DETAIL_TABLE_MIN);
    }

    #[test]
    fn gpu_and_npu_pages_exist_only_with_the_hardware() {
        let present = |gpu, npu| Present {
            gpu,
            npu,
            bluetooth: false,
            power: false,
        };
        assert_eq!(
            Page::shown(present(false, false)),
            [
                Page::Summary,
                Page::Cpu,
                Page::Memory,
                Page::Network,
                Page::Disk,
                // Windows' software estimate, on every machine.
                Page::Power,
            ]
        );
        assert_eq!(Page::shown(present(true, true)), Page::ALL);
        assert!(!Page::shown(present(true, false)).contains(&Page::Npu));
        assert!(!Page::shown(present(false, true)).contains(&Page::Gpu));
    }

    #[test]
    fn the_name_filter_keeps_applications_named_or_running_a_matching_process() {
        let mut a = attribution();
        a.processes[2].name = "Search.exe".into();
        let source = memory::Source {
            a: &a,
            mode: SharedMode::Fair,
        };
        let listed = |query| {
            let by_name = Sort {
                column: Column::Name,
                descending: false,
            };
            table_rows(&source, None, query, by_name, &HashSet::new(), None).rows
        };
        assert_eq!(listed(""), [TableRow::App(1), TableRow::App(0)]);
        // By name, ignoring case and surrounding spaces.
        assert_eq!(listed(" B "), [TableRow::App(0)]);
        // By a process's image name.
        assert_eq!(listed("search"), [TableRow::App(1)]);
        assert_eq!(listed("x.exe"), [TableRow::App(0)]);
        assert!(listed("nothing").is_empty());
    }

    #[test]
    fn table_rows_list_sorted_apps_with_expanded_processes() {
        let a = attribution();
        let sort = Sort::by(Column::Commit);
        let none = HashSet::new();
        assert_eq!(
            rows(&a, None, sort, &none),
            [TableRow::App(1), TableRow::App(0)]
        );
        // Processes follow their application, sorted by the same column.
        let expanded: HashSet<String> = ["b".to_string()].into();
        assert_eq!(
            rows(&a, None, sort, &expanded),
            [
                TableRow::App(1),
                TableRow::App(0),
                TableRow::Process { app: 0, process: 1 },
                TableRow::Process { app: 0, process: 0 },
            ]
        );
        // The filter applies to applications; a single process is not expanded.
        let all: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_eq!(
            rows(&a, Some(AppKind::Service), sort, &all),
            [TableRow::App(1)]
        );
    }

    /// One application with a running process using `running` and exited
    /// processes using `exited` each.
    fn cpu_with_exited(running: f64, exited: &[f64]) -> AppsCpu {
        use rwpi_data::model::app_cpu::CpuUse;
        let process = |pid: u32, user: f64, exit: bool| ProcessCpu {
            pid,
            name: format!("p{pid}.exe"),
            usage: CpuUse {
                user,
                ..Default::default()
            },
            exit: exit.then(ExitInfo::default),
            ..Default::default()
        };
        let mut processes = vec![process(1, running, false)];
        processes.extend(
            exited
                .iter()
                .enumerate()
                .map(|(i, &user)| process(10 + i as u32, user, true)),
        );
        AppsCpu {
            apps: vec![AppCpu {
                key: "app".into(),
                name: "app".into(),
                processes: (0..processes.len()).collect(),
                ..Default::default()
            }],
            processes,
            ..Default::default()
        }
    }

    #[test]
    fn exited_processes_follow_running_ones_and_many_are_summed_up() {
        let expanded: HashSet<String> = ["app".to_string()].into();
        let sort = Sort::by(Column::Cpu);
        let rows =
            |cpu: &AppsCpu| table_rows(&cpu::Source { cpu }, None, "", sort, &expanded, None).rows;

        // Busier exited processes still come after the running one.
        let few = cpu_with_exited(0.1, &[0.2, 0.3]);
        assert_eq!(
            rows(&few),
            [
                TableRow::App(0),
                TableRow::Process { app: 0, process: 0 },
                TableRow::Process { app: 0, process: 2 },
                TableRow::Process { app: 0, process: 1 },
            ]
        );
        let many = cpu_with_exited(0.1, &[0.1; EXITED_ROWS + 1]);
        assert_eq!(
            rows(&many),
            [
                TableRow::App(0),
                TableRow::Process { app: 0, process: 0 },
                TableRow::Exited { app: 0 },
            ]
        );
    }

    #[test]
    fn device_memory_is_counted_where_it_can_be_split() {
        // Elevated, the trace splits integrated GPUs' and NPUs' memory.
        assert_eq!(device_memory_label(true, true, true), Some("GPU & NPU"));
        assert_eq!(device_memory_label(true, true, false), Some("GPU"));
        // Unelevated, only the NPUs' counters add up.
        assert_eq!(device_memory_label(false, true, true), Some("NPU"));
        assert_eq!(device_memory_label(false, true, false), None);
        // A discrete GPU's memory is not RAM.
        assert_eq!(device_memory_label(true, false, false), None);
    }

    #[test]
    fn the_power_page_takes_the_latest_estimate_whatever_the_period() {
        let none = Present {
            gpu: false,
            npu: false,
            bluetooth: false,
            power: false,
        };
        let elevated = Parts {
            cpu: true,
            energy: true,
            ..Parts::default()
        };
        for period in [Period::LastRefresh, Period::SinceClear] {
            assert_eq!(needs(Some(Page::Power), period, true, none), elevated);
            // Unelevated there is no estimate to share out.
            assert_eq!(
                needs(Some(Page::Power), period, false, none),
                Parts::default()
            );
        }
        assert!(!Page::Power.has_period() && !Page::Memory.has_period());
        assert!(Page::shown(none).contains(&Page::Power));
    }

    #[test]
    fn refreshes_collect_what_the_shown_page_needs() {
        const NONE: Present = Present {
            gpu: false,
            npu: false,
            bluetooth: false,
            power: false,
        };
        const ALL: Present = Present {
            gpu: true,
            npu: true,
            bluetooth: true,
            power: true,
        };
        let parts = |memory, cpu, period, network| Parts {
            memory,
            cpu,
            period,
            network,
            disk: false,
            gpu: false,
            gpu_memory: false,
            npu: false,
            energy: false,
        };
        let last = Period::LastRefresh;
        let since = Period::SinceClear;
        let summary = |elevated| needs(Some(Page::Summary), last, elevated, NONE);
        assert_eq!(summary(false), parts(true, true, false, false));
        // Summary shows network and disk use and power per process only where
        // measured (file I/O comes with the CPU sample).
        assert_eq!(
            summary(true),
            Parts {
                disk: true,
                energy: true,
                ..parts(true, true, false, true)
            }
        );
        // Disk: file I/O unelevated, physical disk I/O too elevated; file I/O over
        // a period needs no elevation.
        assert_eq!(
            needs(Some(Page::Disk), last, false, NONE),
            parts(false, true, false, false)
        );
        assert_eq!(
            needs(Some(Page::Disk), last, true, NONE),
            Parts {
                disk: true,
                ..parts(false, true, false, false)
            }
        );
        assert_eq!(
            needs(Some(Page::Disk), since, false, NONE),
            parts(false, false, true, false)
        );
        assert_eq!(
            needs(Some(Page::Cpu), last, true, NONE),
            parts(false, true, false, false)
        );
        assert_eq!(
            needs(Some(Page::Cpu), since, false, NONE),
            parts(false, false, true, false)
        );
        assert_eq!(
            needs(Some(Page::Memory), since, true, NONE),
            parts(true, false, false, false)
        );
        // Sockets are listed unelevated too; grouped by a CPU sample of the pass.
        assert_eq!(
            needs(Some(Page::Network), last, false, NONE),
            parts(false, true, false, true)
        );
        // One period for Summary, CPU and Network; RAM stays the latest scan.
        assert_eq!(
            needs(Some(Page::Summary), since, true, NONE),
            parts(true, false, true, false)
        );
        assert_eq!(
            needs(Some(Page::Network), since, true, NONE),
            parts(false, false, true, false)
        );
        // Unelevated there is no traffic over a period: the page only says so.
        assert_eq!(
            needs(Some(Page::Network), since, false, NONE),
            Parts::default()
        );
        // GPU and NPU use come with a CPU sample, unelevated too; Summary shows
        // each only on a machine that has it.
        let gpu = Parts {
            gpu: true,
            ..parts(false, true, false, false)
        };
        assert_eq!(needs(Some(Page::Gpu), last, false, ALL), gpu);
        // Elevated, GPU memory per application comes from an allocation trace.
        assert_eq!(
            needs(Some(Page::Gpu), last, true, ALL),
            Parts {
                gpu_memory: true,
                ..gpu
            }
        );
        assert_eq!(
            needs(Some(Page::Gpu), since, false, ALL),
            parts(false, false, true, false)
        );
        let npu = Parts {
            npu: true,
            ..parts(false, true, false, false)
        };
        assert_eq!(needs(Some(Page::Npu), last, false, ALL), npu);
        assert_eq!(
            needs(Some(Page::Npu), since, false, ALL),
            parts(false, false, true, false)
        );
        assert_eq!(
            needs(Some(Page::Summary), last, false, ALL),
            Parts {
                gpu: true,
                npu: true,
                ..parts(true, true, false, false)
            }
        );
        let gpu_only = Present {
            gpu: true,
            npu: false,
            bluetooth: false,
            power: false,
        };
        assert_eq!(
            needs(Some(Page::Summary), last, false, gpu_only),
            Parts {
                gpu: true,
                ..parts(true, true, false, false)
            }
        );
        assert_eq!(
            needs(Some(Page::Summary), since, false, ALL),
            parts(true, false, true, false)
        );
        // Hidden: nothing, whatever the period (it is a difference of readings).
        assert_eq!(needs(None, since, true, ALL), Parts::default());
    }

    #[test]
    fn exit_descriptions_say_how_a_process_ended() {
        let exit = ExitInfo {
            time: 0,
            code: Some(0xC000_013A),
            estimated: true,
        };
        let text = exit_description(&exit);
        assert!(
            text.starts_with("Exited with exit code 3221225786 (0xC000013A)."),
            "{text}"
        );
        assert!(text.contains("estimated from the cycles"));
        assert_eq!(exit_label(&exit), "exited");
    }

    #[test]
    fn selection_stays_while_listed_and_none_is_chosen_by_default() {
        let a = attribution();
        let source = memory::Source {
            a: &a,
            mode: SharedMode::Fair,
        };
        let none = HashSet::new();
        let sort = Sort::by(Column::Commit);
        let selected = |filter, key| table_rows(&source, filter, "", sort, &none, key).selected;
        assert_eq!(selected(None, Some("b")).as_deref(), Some("b"));
        assert_eq!(selected(None, None), None);
        assert_eq!(selected(Some(AppKind::Service), Some("b")), None);
        assert_eq!(
            selected(Some(AppKind::Service), Some("a")).as_deref(),
            Some("a")
        );
        assert_eq!(selected(Some(AppKind::Kernel), Some("b")), None);
    }

    #[test]
    fn processes_sort_by_role_with_main_first() {
        let process = |pid: u32, role: Option<&str>, commit: u64| ProcessAttribution {
            pid,
            name: "a.exe".into(),
            role: role.map(Into::into),
            private_commit: commit,
            ..Default::default()
        };
        let mut app = app("a", 4, 0);
        app.processes = vec![0, 1, 2, 3];
        let a = Attribution {
            processes: vec![
                process(5, None, 10),
                process(4, Some("Renderer"), 30),
                process(3, Some(MAIN_ROLE), 20),
                process(2, Some("GPU"), 30),
            ],
            apps: vec![app],
            ..Default::default()
        };
        let expanded: HashSet<String> = ["a".to_string()].into();
        let by = |column, descending| {
            rows(&a, None, Sort { column, descending }, &expanded)
                .into_iter()
                .filter_map(|row| match row {
                    TableRow::Process { process, .. } => Some(a.processes[process].pid),
                    TableRow::App(_) | TableRow::Exited { .. } => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(by(Column::Name, false), [3, 2, 4, 5]);
        // Equal amounts keep PID order either way.
        assert_eq!(by(Column::Commit, true), [2, 4, 3, 5]);
        assert_eq!(by(Column::Commit, false), [5, 3, 2, 4]);
    }

    #[test]
    fn sorts_by_column_with_ties_by_name() {
        let apps = || vec![app("b", 1, 30), app("C", 2, 10), app("a", 2, 20)];
        let by = |column, descending| sorted(apps(), Sort { column, descending });
        assert_eq!(by(Column::Name, false), ["a", "b", "C"]);
        assert_eq!(by(Column::Name, true), ["C", "b", "a"]);
        assert_eq!(by(Column::Commit, true), ["b", "a", "C"]);
        assert_eq!(by(Column::Commit, false), ["C", "a", "b"]);
        // Equal process counts stay in name order either way.
        assert_eq!(by(Column::Processes, true), ["a", "C", "b"]);
        assert_eq!(by(Column::Processes, false), ["b", "a", "C"]);
    }

    /// Nothing is unshaded; the largest gets the strongest shade, others in
    /// proportion, never above it.
    #[test]
    fn cells_are_shaded_by_their_share_of_the_largest() {
        assert_eq!(heat(0., 10.), 0.);
        assert_eq!(heat(5., 0.), 0.);
        assert!((heat(10., 10.) - HEAT_MAX).abs() < 1e-9);
        assert!((heat(5., 10.) - (HEAT_MIN + HEAT_MAX) / 2.).abs() < 1e-9);
        assert!(heat(1e-9, 10.) >= HEAT_MIN);
        assert!((heat(20., 10.) - HEAT_MAX).abs() < 1e-9);
    }
}
