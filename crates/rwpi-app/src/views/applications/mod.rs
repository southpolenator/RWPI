//! Applications: what each application, service, Windows component and kernel
//! group uses. Eight pages share the table, kind and name filters, expanded
//! rows and selection: Summary (RAM freed if closed, CPU, network, disk, GPU,
//! NPU, power), CPU, Memory, Network, Disk, GPU, NPU and Power.
//!
//! Layout: a header
//! with the page tabs and when the data is from, then the filters and the
//! page's options; the table, which takes the height left; a footer with what
//! the figures cover. In a narrow page the options become menus.

mod actions;
mod cpu;
mod disk;
mod disk_period;
mod energy;
mod gpu;
mod gpu_period;
mod history;
mod keyboard;
mod layout;
mod memory;
mod network;
mod network_period;
mod notes;
mod npu;
mod npu_period;
mod period;
mod processes;
pub use processes::GroupingChanged;
mod sorting;
mod summary;
mod summary_period;
mod table;
mod tree;

use crate::i18n as tr;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, img, prelude::*, px, rgb, rgba, svg, AnyElement, App, Asset, Axis, Context, Div,
    DragMoveEvent, Entity, EventEmitter, Focusable, HighlightStyle, Image, ImageFormat,
    InteractiveText, Pixels, ScrollHandle, SharedString, Stateful, StyledText, Task,
    UnderlineStyle, WeakEntity, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    resizable::{resize_handle, HandleEdge},
    tab::{Tab, TabBar},
    table::{TableEvent, TableState},
    Icon, InteractiveElementExt as _, Sizable as _,
};
use rwpi_data::collectors::icon::{IconSource, ProcessIcon, ProcessIcons};
use rwpi_data::collectors::power::{self, ClockTime, PowerSource};
use rwpi_data::collectors::process_control::Accounts;
use rwpi_data::model::app_cpu::{AppCpu, AppsCpu, ExitInfo, ProcessCpu};
use rwpi_data::model::app_energy::AppsEnergy;
use rwpi_data::model::apps::{service_name, AppKind, Service};
use rwpi_data::model::attribution::{AppAttribution, Attribution, ProcessAttribution, SharedMode};
use rwpi_data::model::cpu_period::CpuPeriod;
use rwpi_data::model::disk::{AppsDisk, DiskPeriod};
use rwpi_data::model::gpu::{AppsGpu, EngineKind, GpuInfo, GpuPeriod};
use rwpi_data::model::network::{AppsNetwork, NetworkPeriod};
use rwpi_data::model::npu::{AppsNpu, NpuPeriod};
use rwpi_data::model::process_map::{Ancestry, ProcessId};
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
const COL_KIND: f32 = 64.;
const COL_USER: f32 = 150.;
const COL_PID: f32 = 80.;
/// The name column takes the width the others leave, down to this; a narrower
/// table scrolls horizontally.
const NAME_MIN: f32 = 220.;
/// Space reserved for the expander before each application icon.
const EXPANDER: f32 = 16.;
/// The executable and application type icons use the same space.
const KIND_ICON: f32 = 22.;
const DETAIL_ICON: f32 = 48.;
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
            Page::Summary => tr::summary(),
            Page::Cpu => "CPU",
            Page::Memory => tr::memory(),
            Page::Network => tr::network(),
            Page::Disk => tr::disk(),
            Page::Gpu => "GPU",
            Page::Npu => "NPU",
            Page::Power => tr::power(),
        }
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

// Column names double as persistent identifiers, independent of translations
// and display order. Keep spelling stable when rearranging the table.
macro_rules! sortable_columns {
    ($($(#[$doc:meta])* $name:ident,)+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Column {
            $($(#[$doc])* $name,)+
        }

        impl Column {
            fn key(self) -> &'static str {
                match self { $(Self::$name => stringify!($name),)+ }
            }

            fn from_key(key: &str) -> Option<Self> {
                match key {
                    $(stringify!($name) => Some(Self::$name),)+
                    _ => None,
                }
            }
        }
    };
}

sortable_columns! {
    User,
    Kind,
    Name,
    Pid,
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
    LoopbackReceived,
    LoopbackSent,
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
    GpuPinned,
    GpuVramOnly,
    Npu,
    /// Windows' estimated power (W) or energy over the period (Wh).
    Power,
    /// GPU and NPU memory held in RAM (the Memory and NPU pages).
    DeviceMemory,
    CacheMisses,
    /// NPU running time over a period.
    NpuTime,
    /// Components of Windows' energy estimate (W or Wh).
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
                !matches!(
                    column,
                    Column::Kind | Column::User | Column::Name | Column::Pid
                )
            },
        }
    }

    /// Keep the chosen order while its column is hidden.
    fn visible(self, show_type: bool, show_user: bool) -> Self {
        if (self.column == Column::Kind && !show_type)
            || (self.column == Column::User && !show_user)
        {
            self.clicked(Column::Name)
        } else {
            self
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
    path: Option<&'a str>,
    image: &'a str,
    /// Indices of its processes in the page's data.
    processes: &'a [usize],
    /// Every process of it has exited (it is still listed for a while).
    exited: bool,
}

/// A process as the table and detail panels name it.
struct ProcessIdentity<'a> {
    pid: u32,
    parent_pid: u32,
    create_time: u64,
    name: &'a str,
    role: Option<&'a str>,
    window_titles: &'a [String],
    path: Option<&'a str>,
    services: Option<&'a [Service]>,
    command_line: Option<&'a str>,
    /// Set when it has exited (and is still listed for a while).
    exit: Option<ExitInfo>,
}

impl<'a> From<&'a ProcessAttribution> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessAttribution) -> Self {
        Self {
            pid: p.pid,
            parent_pid: p.parent_pid,
            create_time: p.create_time,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            path: p.path.as_deref(),
            services: p.services.as_deref(),
            command_line: p.command_line.as_deref(),
            exit: None,
        }
    }
}

impl<'a> From<&'a ProcessCpu> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessCpu) -> Self {
        Self {
            pid: p.pid,
            parent_pid: p.parent_pid,
            create_time: p.create_time,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            path: p.path.as_deref(),
            services: p.services.as_deref(),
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
            path: app.path.as_deref(),
            image: &app.image,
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
            path: app.path.as_deref(),
            image: &app.image,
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
    /// Built separately for the header and excluded from selection.
    Totals,
    /// Index of an application in the page's data.
    App(usize),
    /// Indices in the page's data, shared by expanded and flat rows.
    Process { app: usize, process: usize },
    /// A retained ancestor outside the sample. It has no figures or row actions.
    Ancestor(ProcessId),
    /// The exited processes of an expanded application with more than
    /// `EXITED_ROWS` of them, as one row.
    Exited { app: usize },
}

/// Each top-level entry and its process indices. Expanded children (including
/// grouped exits) already contribute through their application.
fn contributors<'a, T>(
    apps: &'a [T],
    rows: &'a [TableRow],
    flat: bool,
) -> impl Iterator<Item = (Option<&'a T>, &'a [usize])>
where
    AppIdentity<'a>: From<&'a T>,
{
    rows.iter().filter_map(move |row| match row {
        TableRow::App(i) if !flat => {
            let app = apps.get(*i)?;
            Some((Some(app), AppIdentity::from(app).processes))
        }
        TableRow::Process { process, .. } if flat => Some((None, std::slice::from_ref(process))),
        _ => None,
    })
}

/// Exited processes of an application listed one per row; more are summed up in
/// one row, so a program that starts many short-lived helpers does not flood
/// the table.
const EXITED_ROWS: usize = 3;

#[derive(Default)]
struct RowOptions<'a> {
    selected: Option<&'a Selection>,
    /// None for a flat list. Trees start fully expanded.
    collapsed: Option<&'a HashSet<ProcessId>>,
    ancestry: Option<&'a Ancestry>,
    show_ancestors: bool,
    reveal: bool,
}

/// A page's table in display order.
struct Rows {
    tree: Option<tree::Tree>,
    targets: Vec<Option<actions::Target>>,
    rows: Vec<TableRow>,
    /// The selected application or the selected process's owner, if listed.
    selected: Option<String>,
    focus: Option<TableRow>,
}

impl Rows {
    /// Both lists resolve details against the displayed sample. A hidden
    /// child or a new process reusing its PID must not inherit the panel.
    fn new(
        source: &impl TableSource,
        accounts: &Accounts,
        mut rows: Vec<TableRow>,
        options: RowOptions<'_>,
    ) -> Self {
        let selection = options.selected;
        let tree = options.collapsed.map(|collapsed| {
            tree::Tree::arrange(
                source,
                &mut rows,
                collapsed,
                selection.filter(|_| options.reveal),
                options.ancestry,
                options.show_ancestors,
            )
        });
        let targets: Vec<_> = rows
            .iter()
            .map(|&row| actions::Target::of(source, row, accounts))
            .collect();
        let focus = selection.and_then(|key| {
            let index = targets
                .iter()
                .position(|t| t.as_ref().is_some_and(|t| &t.selection == key))?;
            Some(rows[index])
        });
        let selected = match focus {
            Some(TableRow::App(app) | TableRow::Process { app, .. }) => {
                Some(source.app(app).key.to_owned())
            }
            _ => None,
        };
        Self {
            tree,
            rows,
            targets,
            focus,
            selected,
        }
    }
}

/// Keep the whole group when any of its processes matches.
fn matches_query(s: &impl TableSource, app: usize, query: &str) -> bool {
    let app = s.app(app);
    query.is_empty()
        || app.name.to_lowercase().contains(query)
        || app
            .processes
            .iter()
            .any(|&p| s.process(p).matches_query(query))
}

/// The applications of kind `filter` (all when `None`) whose name or
/// processes' names or paths contain `query` (case-insensitive), sorted by `sort`, each
/// followed by its processes when its key is in `expanded`. In flat mode running
/// processes come first, then exited ones (summed up in one row when there are
/// more than `EXITED_ROWS`). Ties are ordered by name (applications) or PID
/// (processes), so rows keep their places across samples.
fn table_rows(
    s: &impl TableSource,
    accounts: &Accounts,
    filter: Option<AppKind>,
    query: &str,
    sort: Sort,
    expanded: &HashSet<String>,
    options: RowOptions<'_>,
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
    let users = (sort.column == Column::User).then(|| {
        (0..s.app_count())
            .map(|i| actions::app_users(s, i, accounts))
            .collect::<Vec<_>>()
    });
    apps.sort_by(|&a, &b| {
        let order = match sort.column {
            Column::User => users.as_ref().map_or(Ordering::Equal, |u| u[a].cmp(&u[b])),
            Column::Kind => s.app(a).kind.cmp(&s.app(b).kind),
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
        if expanded.contains(app.key) {
            let mut processes = app.processes.to_vec();
            processes.sort_by(|&a, &b| {
                let order = match sort.column {
                    // All children have their application's type. Break ties by PID.
                    Column::Kind => Ordering::Equal,
                    Column::User => actions::user(accounts, s.process(a).id())
                        .cmp(actions::user(accounts, s.process(b).id())),
                    Column::Name => process_names(a, b),
                    column => s.compare_processes(a, b, column),
                };
                sort.apply(order)
                    .then_with(|| s.process(a).id().cmp(&s.process(b).id()))
            });
            let process_row = |process| TableRow::Process { app: i, process };
            if options.collapsed.is_some() {
                // Even exited processes can be parents of running helpers.
                rows.extend(processes.into_iter().map(process_row));
                continue;
            }
            let (exited, running): (Vec<usize>, Vec<usize>) = processes
                .into_iter()
                .partition(|&p| s.process(p).exit.is_some());
            rows.extend(running.into_iter().map(process_row));
            if exited.len() > EXITED_ROWS {
                rows.push(TableRow::Exited { app: i });
            } else {
                rows.extend(exited.into_iter().map(process_row));
            }
        }
    }
    Rows::new(s, accounts, rows, options)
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
    power_period: bool,
}

impl Parts {
    /// Each part of the provider's data and whether it is among these.
    fn each(self) -> [(AppPart, bool); 10] {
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
            (AppPart::PowerPeriod, self.power_period),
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
            tr::engine_names(gpu)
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
            power_period: false,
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
        // The period demand includes its own CPU and E3 readings.
        Some(Page::Power) => Parts {
            cpu: elevated && !since_clear,
            energy: elevated && !since_clear,
            power_period: elevated && since_clear,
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

/// One choice shared by the Applications pages that show use over time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Period {
    /// Since the refresh before: rates and shares now.
    LastRefresh,
    /// Since the app started, or since the user cleared.
    SinceClear,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Selection {
    App(String),
    Process(ProcessId),
}

/// Each grouping keeps its own filters, cursor and detail panel selection.
struct ListState {
    collapsed: HashSet<ProcessId>,
    selected: Option<Selection>,
    /// Keyboard navigation moves the highlight independently of the detail panel.
    cursor: Option<Selection>,
    filter: Option<AppKind>,
    query: String,
    input: Entity<InputState>,
}

pub struct ApplicationsView {
    charts: Option<Entity<history::Charts>>,
    memory: Option<MemoryData>,
    memory_period: Option<Arc<rwpi_data::provider::apps::MemoryPeriod>>,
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
    power_period: Option<Arc<rwpi_data::provider::apps::PowerPeriod>>,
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
    /// GPU memory per PID from the latest allocation trace (elevated): in RAM and
    /// allocated, shared allocations split between their users.
    gpu_memory: Option<gpu::GpuMemoryShares>,
    /// Use since the period started.
    period_data: Option<PeriodView>,
    page: Page,
    /// The page on screen; `None` while the view is hidden.
    shown: Option<Page>,
    /// Applications whose processes are listed under them, by key.
    expanded: HashSet<String>,
    processes: bool,
    show_type: bool,
    show_user: bool,
    show_ancestors: bool,
    ancestry: Arc<Ancestry>,
    show_cache_misses: bool,
    cache_demand: Option<Demand>,
    accounts: Arc<Accounts>,
    process_icons: Arc<ProcessIcons>,
    targets: Vec<Option<actions::Target>>,
    focus_table: bool,
    reveal_cursor: bool,
    ending: bool,
    /// Explicit links between lists reveal the destination, even under a filter.
    reveal: bool,
    list: ListState,
    other_list: ListState,
    preferences: sorting::TablePreferences,
    /// The order in use with the current set of columns.
    active_sort: Sort,
    mode: SharedMode,
    breakdown: Breakdown,
    /// What the CPU page shows.
    period: Period,
    /// Per-application data, shared through the data provider.
    data: Entity<AppsData>,
    /// The latest pass of `data` taken in.
    seen: u64,
    /// What the shown page needs, by `AppPart`, on the schedule from the settings.
    demands: [Option<Demand>; rwpi_data::provider::apps::PARTS],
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
    tree: Option<tree::Tree>,
    table: Entity<TableState<AppsTable>>,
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

fn filter_hint(processes: bool) -> &'static str {
    if processes {
        tr::filter_processes()
    } else {
        tr::filter_applications()
    }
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
        let view = cx.entity().downgrade();
        let table = cx.new(|cx| {
            // Rows select through the view (a click on the selected one
            // unselects it); headers sort through it.
            crate::components::table::state(TableState::new(
                AppsTable::new(view, Sort::by(Column::Freed)),
                window,
                cx,
            ))
            .col_resizable(true)
        });
        cx.subscribe(&table, |view, table, event: &TableEvent, cx| {
            let columns = table.read(cx).delegate().columns();
            match event {
                TableEvent::ColumnWidthsChanged(widths) => {
                    view.edit_layout().resize(columns, widths)
                }
                TableEvent::MoveColumn(from, to) => {
                    view.edit_layout().move_column(columns, *from, *to)
                }
                _ => return,
            }
            cx.notify();
        })
        .detach();
        let mut new_list = |processes: bool| {
            let input =
                cx.new(|cx| InputState::new(window, cx).placeholder(filter_hint(processes)));
            cx.subscribe(&input, move |view, input, event: &InputEvent, cx| {
                if let InputEvent::Change = event {
                    let list = if processes == view.processes {
                        &mut view.list
                    } else {
                        &mut view.other_list
                    };
                    list.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            })
            .detach();
            ListState {
                collapsed: HashSet::new(),
                selected: None,
                cursor: None,
                filter: None,
                query: String::new(),
                input,
            }
        };
        let list = new_list(false);
        let other_list = new_list(true);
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
            charts: None,
            memory: None,
            memory_period: None,
            cpu: None,
            network: None,
            disk: None,
            gpu: None,
            npu: None,
            energy: None,
            power_period: None,
            present,
            gpu_engines,
            discrete_gpu,
            integrated_gpu,
            device_memory,
            gpu_memory: None,
            period_data: None,
            page: Page::Summary,
            shown: None,
            expanded: HashSet::new(),
            processes: false,
            show_type: cx.global::<Settings>().type_column.is_on(),
            show_user: cx.global::<Settings>().user_column.is_on(),
            show_ancestors: cx.global::<Settings>().exited_ancestors.is_on(),
            ancestry: Default::default(),
            show_cache_misses: cx.global::<Settings>().cache_misses.is_on(),
            cache_demand: None,
            accounts: Default::default(),
            process_icons: Default::default(),
            targets: Vec::new(),
            focus_table: false,
            reveal_cursor: false,
            ending: false,
            reveal: false,
            list,
            other_list,
            preferences: sorting::TablePreferences::load(),
            active_sort: Sort::by(Column::Freed),
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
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
            tree: None,
            table,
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

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.gpu_engines = gpu_engines(&DataProvider::global(cx).gpu.read(cx).gpus());
        for (list, processes) in [
            (&self.list, self.processes),
            (&self.other_list, !self.processes),
        ] {
            list.input.update(cx, |input, cx| {
                input.set_placeholder(filter_hint(processes), window, cx);
            });
        }
        cx.notify();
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
        self.accounts = data.accounts.clone();
        self.process_icons = data.process_icons.clone();
        self.ancestry = data.ancestry.clone();
        if data.period_reset() > seen {
            self.period_data = None;
            self.power_period = None;
            self.memory_period = None;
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
        if !elevated {
            self.gpu_memory = None;
        } else if let Some(part) = data.gpu_memory().filter(|p| p.seq > seen) {
            let gpus = DataProvider::global(cx).gpu.read(cx).gpus();
            self.gpu_memory = Some(gpu::GpuMemoryShares::of(&part.value, &gpus));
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
        if let Some(part) = data.power_period.as_ref().filter(|p| p.seq > seen) {
            self.power_period = Some(part.value.clone());
        }
        if let Some(part) = data.disk().filter(|p| p.seq > seen) {
            self.disk = Some(part.value.clone());
        }
        if let Some(part) = data.network().filter(|p| p.seq > seen) {
            self.network = Some(part.value.clone());
        }
        if let Some(part) = data.memory().filter(|p| p.seq > seen) {
            self.memory = Some(MemoryData::new(part.value.clone()));
            self.memory_period = data.memory_period.clone();
        }
        self.seen = data.seq();
        self.refreshing = false;
        self.updated_at = Some(power::local_time());
    }

    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        self.show_type = settings.type_column.is_on();
        self.show_user = settings.user_column.is_on();
        self.show_ancestors = settings.exited_ancestors.is_on();
        self.show_cache_misses = settings.cache_misses.is_on();
        self.schedule = settings.applications_schedule(self.power);
        for demand in self.demands.iter().flatten() {
            demand.set_schedule(self.schedule);
        }
        self.update_demands(cx);
    }

    /// Shows `page`, or with `None` hides the view.
    pub fn show(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        self.focus_table = page.is_some();
        self.shown = page;
        match page {
            Some(page) => self.page = page,
            // Its demands go, and with them perhaps the reading that would end it.
            None => {
                self.refreshing = false;
                self.charts = None;
            }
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
        let cache = self.shown == Some(Page::Memory) && self.show_cache_misses && self.elevated;
        if cache != self.cache_demand.is_some() {
            self.cache_demand = cache.then(|| data.demand(AppPart::Cache, Schedule::Manual));
            // A manual refresh schedule may otherwise leave the profiler running
            // indefinitely after a switch from Memory to another page.
            data.request(AppPart::Cache);
        }
        for (part, needed) in parts.each() {
            let demand = &mut self.demands[part as usize];
            if needed != demand.is_some() {
                *demand = needed.then(|| data.demand(part, self.schedule));
            }
        }
        self.update_history_traces(cx);
    }

    fn update_history_traces(&self, cx: &App) {
        let visible = |part: AppPart| {
            self.shown.is_some()
                && (self.charts.is_some()
                    || self.demands[part as usize].is_some()
                    || self.demands[AppPart::Period as usize].is_some())
        };
        DataProvider::global(cx).processes.read(cx).show_traces(
            visible(AppPart::Disk),
            visible(AppPart::Network),
            cx,
        );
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

    /// Share the selection across all pages with a Period control.
    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.update_demands(cx);
        cx.notify();
    }

    /// Starts the period afresh: the next refresh, at once, is its first
    /// reading, and the one after it gives the first figures.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.period_data = None;
        self.power_period = None;
        self.memory_period = None;
        self.data.update(cx, |data, _| data.clear_period());
        cx.notify();
    }

    /// Activating a row toggles its details in the current list.
    fn select(&mut self, selection: Selection, cx: &mut Context<Self>) {
        self.list.cursor = Some(selection.clone());
        if self.list.selected.as_ref() == Some(&selection) {
            self.unselect(cx);
        } else {
            self.list.selected = Some(selection);
            self.detail_scroll = Default::default();
            cx.notify();
        }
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

    /// Close the detail panel for the active list.
    fn unselect(&mut self, cx: &mut Context<Self>) {
        self.list.selected = None;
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

    pub(crate) fn save_table_preferences(&self) {
        if let Err(error) = self.preferences.save() {
            tracing::warn!("cannot save application table preferences: {error:#}");
        }
    }

    /// Explains unreadable processes and what would make them readable; when not
    /// elevated, offers the elevated restart as a link.
    fn access_notice(&self, a: &Attribution, cx: &mut Context<Self>) -> Note {
        let unreadable = tr::unreadable_count(a.inaccessible_processes, a.processes.len());
        let short = tr::processes_unreadable(a.inaccessible_processes);
        let effect = tr::unreadable_effect();
        if self.elevated {
            let text = tr::protected_processes(&unreadable, effect);
            return Note::warning(notice(text.clone()), text, short);
        }
        self.restart_note(
            tr::other_users_processes(&unreadable, effect),
            tr::read_more_processes(),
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
        let full = format!("{text}{} {after}", tr::restart_as_administrator());
        Note::warning(self.restart_notice(text, after, cx), full, short)
    }

    /// A notice ending in the restart link followed by `after`.
    fn restart_notice(&self, text: String, after: &str, cx: &mut Context<Self>) -> Div {
        let link_start = text.len();
        let text = format!("{text}{} {after}", tr::restart_as_administrator());
        let link = link_start..link_start + tr::restart_as_administrator().len();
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
                (tr::every_minutes(minutes), tr::refresh_minutes(minutes))
            }
            Schedule::Every(interval) => {
                let seconds = interval.as_secs();
                (tr::every_seconds(seconds), tr::refresh_seconds(seconds))
            }
            Schedule::Manual if battery => ("manual".into(), tr::battery_manual_refresh().into()),
            Schedule::Manual => ("manual".into(), tr::manual_refresh().into()),
        };
        let chip = match (battery, fit) {
            (true, Fit::Narrow) | (false, _) => schedule,
            (true, _) => tr::on_battery_schedule(&schedule),
        };
        let updated = self.updated_at.map(|t| match fit {
            Fit::Narrow => t.to_string(),
            _ => tr::updated_at(t),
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
                        tr::refreshing()
                    } else {
                        tr::refresh_now()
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
                        tr::one_line_of_short_notes()
                    } else {
                        tr::show_the_notes_in_full()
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
            .tooltip(tooltip::text(tr::close()))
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
        // Keep the switch next to Show, allowing long labels to wrap on narrow pages.
        let filters = div()
            .flex_1()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(
                // Gives way to the options in a narrow page.
                div().flex_1().min_w(px(120.)).max_w(px(260.)).child(
                    Input::new(&self.list.input).small().cleanable(true).prefix(
                        Icon::empty()
                            .path(SEARCH_ICON)
                            .text_color(rgb(theme::text_muted())),
                    ),
                ),
            )
            .child(choice(
                "show",
                tr::show(),
                &[
                    (None, tr::all()),
                    (Some(AppKind::Application), tr::applications_short()),
                    (Some(AppKind::Service), tr::services()),
                    (Some(AppKind::Windows), "Windows"),
                    (Some(AppKind::Kernel), tr::kernel()),
                ],
                self.list.filter,
                compact,
                cx,
                |this, kind, cx| {
                    this.list.filter = kind;
                    cx.notify();
                },
            ))
            .child(choice::labeled_switch(
                "process-tree",
                tr::process_tree(),
                self.preferences.tree,
                cx,
                |this, tree, cx| {
                    this.preferences.set_tree(tree);
                    this.focus_table = true;
                    this.reveal_cursor = true;
                    cx.notify();
                },
            ));
        let options = div()
            .flex_none()
            .max_w_full()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .when(self.page == Page::Summary, |d| {
                d.child(summary::controls(self, compact, cx))
            })
            .when(self.page == Page::Memory, |d| {
                d.children(memory::controls(self, compact, cx))
            })
            .child(period::controls(self, cx));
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
            (Page::Memory, false) => memory::row(self, i, row, cx),
            (Page::Memory, true) => memory::period::row(self, i, row, cx),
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
        if let TableRow::Ancestor(id) = row {
            return self.ancestor_row(i, id);
        }
        self.table_row(i, row, cx)
    }

    fn filtered_rows(&self) -> &[TableRow] {
        self.tree.as_ref().map_or(&self.rows, |tree| &tree.all)
    }

    /// Start the header totals and collect the indices used by this page's sample.
    fn totals_row<'a, T>(&'a self, apps: &'a [T]) -> (RowCells, Vec<usize>)
    where
        AppIdentity<'a>: From<&'a T>,
    {
        let mut applications = 0;
        let mut processes = Vec::new();
        for (app, ids) in contributors(apps, self.filtered_rows(), self.processes) {
            applications += usize::from(app.is_some());
            processes.extend_from_slice(ids);
        }
        (self.totals_header(applications, processes.len()), processes)
    }

    fn totals_header(&self, applications: usize, processes: usize) -> RowCells {
        let name = totals_name(self.processes, applications, processes);
        RowCells::totals(name, (!self.processes).then_some(processes))
    }

    /// Sorts the shown page's table by `column`, or reverses it when it is
    /// sorted by it already.
    fn sort_by(&mut self, column: Column, cx: &mut Context<Self>) {
        self.active_sort = self.active_sort.clicked(column);
        self.preferences
            .set(self.processes, self.page, self.active_sort);
        cx.notify();
    }

    fn since_clear(&self) -> bool {
        self.period == Period::SinceClear
    }

    fn edit_layout(&mut self) -> &mut layout::Layout {
        self.preferences
            .edit_layout(self.processes, self.page, self.since_clear())
    }

    /// Build columns in RowCells order before applying the user's layout.
    fn table_columns(&self, columns: &[ColumnSpec], bar: bool) -> Vec<TableCol> {
        let mut cols = Vec::with_capacity(columns.len() + 4);
        let name = if self.processes {
            tr::process()
        } else {
            tr::name()
        };
        cols.push(TableCol::new(
            Some(Column::Name),
            name,
            NAME_MIN,
            Some(filter_hint(self.processes)),
        ));
        if self.show_type {
            cols.push(TableCol::new(
                Some(Column::Kind),
                tr::app_type(),
                COL_KIND,
                None,
            ));
        }
        cols.extend(
            columns
                .iter()
                .map(|c| TableCol::new(Some(c.column), c.label, c.width, c.tooltip)),
        );
        if self.show_user {
            cols.insert(
                2 + usize::from(self.show_type),
                TableCol::new(Some(Column::User), tr::user(), COL_USER, None),
            );
        }
        if bar {
            cols.push(TableCol::new(None, tr::bars(), COL_BAR, None));
        }
        self.preferences
            .layout(self.processes, self.page, self.since_clear())
            .apply(
                &mut cols,
                f32::from(self.table_width),
                self.processes,
                self.show_type,
            );
        cols
    }

    fn row_tooltip(
        &self,
        text: impl Into<SharedString> + 'static,
    ) -> impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static {
        let table = self.table.downgrade();
        let tip = tooltip::text(text);
        move |window, cx| {
            // A tooltip requested before the click can open over the menu.
            if table.upgrade().is_some_and(|table| {
                table
                    .read(cx)
                    .delegate()
                    .menu_focus
                    .as_ref()
                    .is_some_and(|f| f.is_focused(window))
            }) {
                return cx.new(|_| gpui::EmptyView).into();
            }
            tip(window, cx)
        }
    }

    fn kind_cell(&self, row: usize, kind: AppKind) -> Stateful<Div> {
        name_cell()
            .justify_center()
            .id(("app-type", row))
            .tooltip(self.row_tooltip(tr::application_kind(kind)))
            .child(kind_tile(kind, KIND_ICON))
    }

    /// The caller adds the page's figures after the application identity.
    fn app_row(&self, i: usize, app: AppIdentity, cx: &mut Context<Self>) -> RowCells {
        let key = app.key.to_owned();
        let icon = if self.expanded.contains(app.key) {
            CHEVRON_DOWN_ICON
        } else {
            CHEVRON_RIGHT_ICON
        };
        let expander =
            row_chevron(("expand", i), icon).on_click(cx.listener(move |this, _, window, cx| {
                this.table.focus_handle(cx).focus(window, cx);
                if !this.expanded.remove(&key) {
                    this.expanded.insert(key.clone());
                }
                // Expanding or collapsing does not select the row.
                cx.stop_propagation();
                cx.notify();
            }));
        let name = name_cell()
            .gap_2()
            .child(expander)
            .child(app.icon())
            .child(div().min_w(px(0.)).truncate().child(app.name.to_string()));
        RowCells::new(
            name,
            Some(app.kind),
            crate::components::table::cell(app.processes.len().to_string(), true),
        )
        .dim(app.exited)
    }
}

/// Leave room for the process count or PID even with a wide detail panel.
fn name_width(table: f32, others: f32, processes: bool, kind: f32) -> f32 {
    let next = if processes { COL_PID } else { COL_PROCESSES };
    let min = (table - next - kind).clamp(NAME_MIN - kind, NAME_MIN);
    crate::components::table::fill_width(table, others + kind, min)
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
    let control = div()
        .flex_none()
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .items_center()
        .gap_2();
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
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.focus_table) {
            self.table.focus_handle(cx).focus(window, cx);
        }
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
            .when(!cx.global::<Settings>().processes_tab.is_on(), |tabs| {
                tabs.prefix(
                    div()
                        .flex_none()
                        .pr_3()
                        .child(self.grouping_control(fit, cx)),
                )
            })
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
        let (status, mut columns, bar) = match (self.page, since_clear) {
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
                memory::columns(
                    self.mode,
                    self.device_memory,
                    self.show_cache_misses,
                    since_clear,
                ),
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
                energy::columns(self.present.npu, since_clear),
                true,
            ),
        };
        if self.processes {
            columns[0] = col(Column::Pid, "PID", COL_PID);
        }
        let sort = self
            .preferences
            .order(self.processes, self.page, &columns)
            .visible(self.show_type, self.show_user);
        self.active_sort = sort;
        let rows = match (self.page, since_clear) {
            (Page::Summary, false) => summary::rows(self),
            (Page::Summary, true) => summary_period::rows(self),
            (Page::Cpu, false) => cpu::rows(self),
            (Page::Cpu, true) => period::rows(self),
            (Page::Memory, false) => memory::rows(self),
            (Page::Memory, true) => memory::period::rows(self),
            (Page::Network, false) => network::rows(self),
            (Page::Network, true) => network_period::rows(self),
            (Page::Disk, false) => disk::rows(self),
            (Page::Disk, true) => disk_period::rows(self),
            (Page::Gpu, false) => gpu::rows(self),
            (Page::Gpu, true) => gpu_period::rows(self),
            (Page::Npu, false) => npu::rows(self),
            (Page::Npu, true) => npu_period::rows(self),
            (Page::Power, _) => energy::rows(self),
        };
        let Some(Rows {
            mut tree,
            rows,
            targets,
            selected,
            focus,
        }) = rows
        else {
            self.charts = None;
            self.update_history_traces(cx);
            return root.child(
                frame.child(notice_body(
                    muted(match (self.page, since_clear) {
                        (Page::Memory, _) => tr::scanning_working_sets(),
                        (Page::Power, true) => tr::waiting_for_windows_energy_estimate(),
                        (_, true) => tr::measuring_use_since_the_start(),
                        (Page::Network, false) => tr::listing_connections(),
                        (Page::Summary | Page::Cpu | Page::Disk, false) => {
                            tr::measuring_processor_use()
                        }
                        (Page::Gpu, false) => tr::measuring_gpu_use(),
                        (Page::Npu, false) => tr::measuring_npu_use(),
                        (Page::Power, _) if self.cpu.is_some() => {
                            tr::waiting_for_windows_energy_estimate()
                        }
                        (Page::Power, _) => tr::measuring_processor_use(),
                    })
                    .into_any_element(),
                )),
            );
        };
        // A direct jump may target a row hidden by the other list's filters.
        // Plain mode switches always preserve both lists, including empty results.
        let reset = self.reveal
            && focus.is_none()
            && (self.list.filter.is_some() || !self.list.query.is_empty());
        if reset {
            self.list.filter = None;
            self.list.query.clear();
            self.list
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
            cx.notify();
        }
        let reveal = if self.reveal && !reset {
            self.reveal = false;
            focus.and_then(|target| rows.iter().position(|row| *row == target))
        } else {
            None
        };
        let inspect = selected
            .as_deref()
            .filter(|_| self.page == Page::Cpu && !since_clear);
        if self.inspect(inspect, cx) && inspect.is_some() {
            self.data.read(cx).request(AppPart::Cpu);
        }

        if let Some(tree) = &mut tree {
            for id in tree.opened.drain() {
                self.list.collapsed.remove(&id);
            }
        }
        self.tree = tree;
        self.rows = rows;
        self.summary_totals = (self.page == Page::Summary && !since_clear)
            .then(|| summary::totals(self, self.filtered_rows()))
            .flatten();
        let detail = if let Some(row @ TableRow::Process { .. }) = focus {
            self.process_detail(row, &columns, cx)
        } else if let Some(Selection::Process(id)) = self.list.selected {
            let data = self.data.read(cx);
            processes::has_ended(id, data.cpu(), data.memory()).then(|| processes::ended_detail(id))
        } else {
            selected.and_then(|key| match (self.page, since_clear) {
                (Page::Summary, false) => summary::detail(self, &key, cx),
                (Page::Summary, true) => summary_period::detail(self, &key, cx),
                (Page::Cpu, false) => cpu::detail(self, &key, cx),
                (Page::Cpu, true) => period::detail(self, &key, cx),
                (Page::Memory, false) => memory::detail(self, &key, cx),
                (Page::Memory, true) => memory::period::detail(self, &key, cx),
                (Page::Network, false) => network::detail(self, &key),
                (Page::Network, true) => network_period::detail(self, &key),
                (Page::Disk, false) => disk::detail(self, &key),
                (Page::Gpu, false) => gpu::detail(self, &key),
                (Page::Gpu, true) => gpu_period::detail(self, &key),
                (Page::Npu, false) => npu::detail(self, &key),
                (Page::Npu, true) => npu_period::detail(self, &key),
                (Page::Disk, true) => disk_period::detail(self, &key),
                (Page::Power, _) => energy::detail(self, &key),
            })
        };

        let target = focus
            .and_then(|row| self.rows.iter().position(|r| *r == row))
            .and_then(|i| targets[i].as_ref())
            .filter(|t| detail.is_some() && !t.ids.is_empty() && self.shown.is_some());
        history::follow(&mut self.charts, target, cx);
        self.update_history_traces(cx);
        let table_columns = self.table_columns(&columns, bar);
        let empty = if self.processes
            || (self.list.filter.is_none() && self.list.query.trim().is_empty())
        {
            tr::nothing_to_list()
        } else {
            tr::no_application_matches_the_filters()
        };
        let count = self.rows.len();
        let totals = count > 0 && cx.global::<Settings>().totals.is_on();
        self.targets = targets;
        let cursor = std::mem::take(&mut self.reveal_cursor)
            .then(|| self.cursor_index())
            .flatten();
        self.table.update(cx, |table, cx| {
            if table
                .delegate_mut()
                .set(count, totals, table_columns, sort, empty)
            {
                table.refresh(cx);
            }
            if let Some(index) = reveal {
                table.scroll_to_row(index, cx);
            } else if let Some(index) = cursor {
                keyboard::scroll_to(table, index);
            }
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
                    .key_context("ApplicationsTable")
                    .on_key_down(cx.listener(Self::table_key))
                    .child(
                        crate::components::table::table(&self.table).when(totals, |table| {
                            table.header_row_height(table::TOTALS_HEIGHT)
                        }),
                    ),
            )
            .children(detail.map(|panel| {
                // Part of the frame: no box of its own.
                let panel = panel.border_0().rounded_none();
                let panel = if let Some(charts) = &self.charts {
                    let anchor = self.detail_scroll.anchor();
                    let panel = panel.child(
                        div()
                            .id("detail-history")
                            .flex_none()
                            .anchor_scroll(Some(anchor.clone()))
                            .child(charts.clone()),
                    );
                    div()
                        .child(
                            div()
                                .id("jump-to-history")
                                .flex()
                                .when(tr::rtl(), |d| d.flex_row_reverse())
                                .items_center()
                                .gap_1()
                                .ml(px(16.))
                                .mr(px(36.))
                                .pt_3()
                                .text_sm()
                                .cursor_pointer()
                                .text_color(rgb(theme::accent()))
                                .hover(|d| d.underline())
                                .child(tr::history_title())
                                .child(
                                    svg()
                                        .path(CHEVRON_DOWN_ICON)
                                        .size(px(14.))
                                        .text_color(rgb(theme::accent())),
                                )
                                .on_click(cx.listener(move |_, _, window, cx| {
                                    anchor.scroll_to(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(panel)
                } else {
                    panel
                };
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
                        .tooltip(tooltip::text(tr::resize_tip())),
                    )
            }));
        root.child(
            frame
                .child(body)
                .when(!status.is_empty(), |d| d.child(self.footer(status, cx))),
        )
    }
}

/// Expanded children show their PID in the name cell and leave the count empty.
fn expanded_process_name(
    name: Stateful<Div>,
    p: &ProcessIdentity,
    app_image: &str,
) -> Stateful<Div> {
    // A window title says the most; the image name only when it is not the
    // application's own or there is no role to tell the processes apart.
    let label = p.window_titles.first().cloned().or_else(|| {
        (p.role.is_none() || !p.name.eq_ignore_ascii_case(app_image)).then(|| p.name.to_string())
    });
    let suffix = match &p.exit {
        Some(exit) => Some(exit_label(exit)),
        None => more_windows(p.window_titles),
    };
    name.children(p.role.map(role_badge))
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
        }))
}

/// Most characters of a command line shown in a tooltip.
const COMMAND_LINE_CHARS: usize = 600;
/// Most window titles listed in a tooltip.
const TOOLTIP_WINDOWS: usize = 20;

/// The windows after the first, which the label shows: "+2 windows".
fn more_windows(titles: &[String]) -> Option<String> {
    match titles.len() {
        0 | 1 => None,
        2 => Some(tr::one_window().into()),
        n => Some(tr::extra_windows(n - 1)),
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
        [title] => text.push_str(&tr::window_title(title)),
        titles => {
            text.push_str(tr::windows_title());
            for title in titles.iter().take(TOOLTIP_WINDOWS) {
                text.push_str(&format!("\n  {title}"));
            }
            if titles.len() > TOOLTIP_WINDOWS {
                text.push_str(&tr::more(titles.len() - TOOLTIP_WINDOWS));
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
        (None, None) => text.push_str(tr::command_line_unreadable()),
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
        Some(at) => tr::exited_at_lower(at),
        None => tr::exited_lower().into(),
    }
}

/// When and how a process ended, and whether its processor time is estimated.
fn exit_description(exit: &ExitInfo) -> String {
    let mut text = match rwpi_data::collectors::power::clock_time_of(exit.time) {
        Some(at) => tr::exited_at(at),
        None => tr::exited().into(),
    };
    if let Some(code) = exit.code {
        text.push_str(&tr::exit_code(code));
        if code > 0xFFFF {
            text.push_str(&format!(" (0x{code:08X})"));
        }
    }
    text.push('.');
    if exit.estimated {
        text.push_str(tr::exited_before_open());
    }
    text
}

/// How a process is named in a detail panel: its role or image, and PID, and
/// whether it has exited.
fn process_label(p: &ProcessIdentity) -> String {
    let exited = if p.exit.is_some() {
        tr::exited_suffix()
    } else {
        ""
    };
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
    let name = name_cell()
        .id(("exited-name", row))
        .gap_2()
        .tooltip(tooltip::text(tr::recent_exit_tip(&tooltip)))
        .child(child_indent())
        .child(
            div()
                .min_w(px(0.))
                .truncate()
                .child(tr::exited_processes(images.len())),
        );
    RowCells::new(name, None, div()).dim(true)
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

/// Shared by the application and process detail panels on every page.
fn detail_heading(name: &str, icon: AppIcon, subtitle: Div) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        // Leave room for the close button at the top right.
        .pr(px(24.))
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .child(AppIcon {
            side: DETAIL_ICON,
            ..icon
        })
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .when(tr::rtl(), |d| d.text_right())
                        .text_lg()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(name.to_string()),
                )
                .child(subtitle),
        )
}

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
        .child(detail_heading(
            name,
            AppIcon::new(kind, path),
            muted(format!(
                "{} · {}",
                tr::application_kind(kind),
                match processes {
                    1 => tr::one_process().to_string(),
                    n => tr::process_count(n),
                }
            )),
        ))
        .child(muted(path.map_or_else(
            || kind_description(kind).to_string(),
            wrappable_path,
        )))
        .when(!services.is_empty(), |d| {
            d.child(crate::components::widgets::heading(tr::services()))
                .children(services.iter().map(|s| {
                    div()
                        .text_xs()
                        .child(service_name(s).to_string())
                        .child(muted(s.name.clone()))
                }))
        })
}

impl AppIdentity<'_> {
    fn icon(&self) -> AppIcon {
        AppIcon::new(self.kind, self.path)
    }
}

// GPUI caches each source and physical size separately, including misses.
#[derive(IntoElement)]
struct AppIcon {
    path: Option<String>,
    process: ProcessIcon,
    kind: AppKind,
    side: f32,
}

impl AppIcon {
    fn new(kind: AppKind, path: Option<&str>) -> Self {
        Self {
            path: path.map(str::to_owned),
            process: ProcessIcon::default(),
            kind,
            side: KIND_ICON,
        }
    }
}

fn icon_pixels(side: f32, scale: f32) -> u16 {
    (side * scale).round().clamp(1., 256.) as u16
}

impl Asset for AppIcon {
    type Source = (IconSource, u16);
    type Output = Option<Arc<Image>>;

    fn load(
        (source, pixels): Self::Source,
        _: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        // The background future must not capture the UI's &mut App.
        async fn extract(source: IconSource, pixels: u16) -> Option<Arc<Image>> {
            source
                .bitmap(pixels)
                .map(|bmp| Arc::new(Image::from_bytes(ImageFormat::Bmp, bmp)))
        }
        extract(source, pixels)
    }
}

impl RenderOnce for AppIcon {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pixels = icon_pixels(self.side, window.scale_factor());
        for source in self.process.sources(self.path) {
            match window.use_asset::<Self>(&(source, pixels), cx) {
                Some(Some(image)) => {
                    return img(image)
                        .size(px(self.side))
                        .flex_none()
                        .into_any_element()
                }
                Some(None) => continue,
                // Wait for a definite miss before requesting a fallback.
                None => break,
            }
        }
        kind_tile(self.kind, self.side).into_any_element()
    }
}

fn kind_tile(kind: AppKind, side: f32) -> Div {
    let (icon, color) = match kind {
        AppKind::Application => (KIND_APP_ICON, theme::kind_app()),
        AppKind::Service => (KIND_SERVICE_ICON, theme::KIND_SERVICE),
        AppKind::Windows => (KIND_WINDOWS_ICON, theme::KIND_WINDOWS),
        AppKind::Kernel => (KIND_KERNEL_ICON, theme::KIND_KERNEL),
    };
    // A tinted tile behind the glyph: colour tells kinds apart at a glance, the
    // shape still does without colour vision.
    div()
        .flex_none()
        .size(px(side))
        .rounded_md()
        .bg(rgba(color << 8 | theme::KIND_TILE_ALPHA))
        .flex()
        .items_center()
        .justify_center()
        .child(
            svg()
                .path(icon)
                .size(px(14. * side / KIND_ICON))
                .text_color(rgb(color)),
        )
}

/// Lets a path wrap after each directory separator instead of only where the
/// line breaker finds a word boundary (after the drive's colon).
fn wrappable_path(path: &str) -> String {
    path.replace('\\', "\\\u{200B}")
}

/// Shown in place of the image path for groups without one.
fn kind_description(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Kernel => tr::kernel_no_file(),
        AppKind::Application | AppKind::Service | AppKind::Windows => tr::program_file_unknown(),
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

fn row_chevron(id: (&'static str, usize), icon: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(EXPANDER))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(theme::border())))
        .child(
            svg()
                .path(icon)
                .size(px(12.))
                .text_color(rgb(theme::text_muted())),
        )
}

/// Leave the expander space plus one application icon width for nested rows.
fn child_indent() -> Div {
    div().flex_none().w(px(EXPANDER + KIND_ICON))
}

/// A right-aligned amount filling the table's cell (the column sets the width).
fn cell(text: impl Into<SharedString>) -> table::Figure {
    table::Figure::Text {
        value: text.into(),
        weight: None,
        tip: None,
    }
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
        return crate::components::table::cell("·", true).text_color(rgb(theme::text_muted()));
    }
    let alpha = heat(amount.unwrap_or(0.), max);
    let figure = crate::components::table::cell(text, true)
        .px_1()
        .font_weight(gpui::FontWeight::SEMIBOLD);
    div().size_full().px_1().py(px(5.)).child(if alpha > 0. {
        figure
            .rounded(px(4.))
            .bg(rgba((color << 8) | (alpha * 255.).round() as u32))
    } else {
        figure
    })
}

fn totals_name(flat: bool, applications: usize, processes: usize) -> String {
    match (flat, applications, processes) {
        (false, 1, _) => tr::one_application().to_string(),
        (false, n, _) => tr::application_count(n),
        (true, _, 1) => tr::one_process().to_string(),
        (true, _, n) => tr::process_count(n),
    }
}

/// The bar column of a row.
fn bar_cell(parts: impl Into<Vec<Part>>, height: Pixels) -> table::Figure {
    table::Figure::Bar(parts.into(), height)
}

/// One coloured part of a bar.
#[derive(Clone, Copy)]
struct Part {
    color: u32,
    amount: f64,
}

/// A full-width bar of what `parts` are made of, whatever their total, so rows
/// compare by structure rather than size (the columns give the sizes).
fn render_bar(parts: &[Part], height: gpui::Pixels) -> Div {
    let bar = stacked_bar(parts, parts.iter().map(|part| part.amount).sum(), height);
    div().size_full().px_2().flex().items_center().child(bar)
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

    #[test]
    fn icons_follow_the_window_scale_and_logical_size() {
        assert_eq!(icon_pixels(KIND_ICON, 1.), 22);
        assert_eq!(icon_pixels(KIND_ICON, 1.75), 39);
        assert_eq!(icon_pixels(DETAIL_ICON, 1.75), 84);
        assert_eq!(icon_pixels(DETAIL_ICON, 2.), 96);
    }

    #[cfg(windows)]
    #[test]
    fn rwpi_uses_distinct_embedded_icons_for_the_table_and_details() {
        let exe = std::env::current_exe().unwrap();
        for (side, expected) in [(KIND_ICON, 40u32), (DETAIL_ICON, 128u32)] {
            let pixels = icon_pixels(side, 1.75);
            let bmp = rwpi_data::collectors::icon::application_bmp(exe.to_str().unwrap(), pixels)
                .unwrap();
            assert_eq!(bmp[18..22], expected.to_le_bytes());
        }
    }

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
        table_rows(
            &source,
            &Accounts::new(),
            filter,
            "",
            sort,
            expanded,
            RowOptions::default(),
        )
        .rows
    }

    fn sorted(apps: Vec<AppAttribution>, sort: Sort) -> Vec<String> {
        let a = Attribution {
            processes: vec![
                ProcessAttribution::default();
                apps.iter()
                    .map(|a| a.processes.len())
                    .max()
                    .unwrap_or_default()
            ],
            apps,
            ..Default::default()
        };
        rows(&a, None, sort, &HashSet::new())
            .into_iter()
            .map(|row| match row {
                TableRow::App(i) => a.apps[i].name.clone(),
                TableRow::Ancestor(_)
                | TableRow::Totals
                | TableRow::Process { .. }
                | TableRow::Exited { .. } => {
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
        for processes in [false, true] {
            assert_eq!(
                name_width(1003., 600., processes, COL_KIND),
                400. - COL_KIND
            );
            assert_eq!(name_width(1003., 600., processes, 0.), 400.);
            assert_eq!(name_width(500., 600., processes, COL_KIND), NAME_MIN);
            assert_eq!(name_width(0., 600., processes, 0.), NAME_MIN);
            let next = if processes { COL_PID } else { COL_PROCESSES };
            assert_eq!(
                name_width(DETAIL_TABLE_MIN, 600., processes, COL_KIND) + COL_KIND + next,
                DETAIL_TABLE_MIN
            );
        }
    }

    #[test]
    fn hidden_columns_fall_back_to_name_order() {
        let cpu = Sort::by(Column::Cpu);
        let kind = cpu.clicked(Column::Kind);
        let name = cpu.clicked(Column::Name);
        assert_eq!(kind.visible(false, true), name);
        assert_eq!(kind.visible(true, true), kind);
        let user = cpu.clicked(Column::User);
        assert_eq!(user.visible(true, false), name);
        assert_eq!(user.visible(false, true), user);
        assert_eq!(kind.clicked(Column::Kind).visible(false, true), name);
        assert_eq!(cpu.visible(false, true), cpu);
        assert!(kind.visible(false, true).clicked(Column::Name).descending);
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
        a.processes[1].path = Some(r"D:\Tools\x.exe".into());
        let source = memory::Source {
            a: &a,
            mode: SharedMode::Fair,
        };
        let listed = |query| {
            let by_name = Sort {
                column: Column::Name,
                descending: false,
            };
            table_rows(
                &source,
                &Accounts::new(),
                None,
                query,
                by_name,
                &HashSet::new(),
                RowOptions::default(),
            )
            .rows
        };
        assert_eq!(listed(""), [TableRow::App(1), TableRow::App(0)]);
        // By name, ignoring case and surrounding spaces.
        assert_eq!(listed(" B "), [TableRow::App(0)]);
        // By a process's image name.
        assert_eq!(listed("search"), [TableRow::App(1)]);
        assert_eq!(listed("x.exe"), [TableRow::App(0)]);
        assert_eq!(listed(r" tools\X "), [TableRow::App(0)]);
        assert!(listed("nothing").is_empty());
    }

    #[test]
    fn path_search_only_matches_the_process_image_and_keeps_numeric_pids_exact() {
        let mut data = attribution();
        data.apps[0].path = Some(r"C:\Parent\x.exe".into());
        data.processes[0].path = data.apps[0].path.clone();
        data.processes[1].path = Some(r"D:\Tést tools\12\x.exe".into());
        data.processes[2].command_line = Some(r"x.exe D:\Tést tools\private".into());
        let source = memory::Source {
            a: &data,
            mode: SharedMode::Fair,
        };
        let list = |query| {
            processes::process_rows(
                &source,
                &Accounts::new(),
                None,
                query,
                Sort::by(Column::Pid),
                RowOptions::default(),
            )
            .rows
        };
        assert_eq!(
            list(r"  TÉST TOOLS\12  "),
            [TableRow::Process { app: 0, process: 1 }]
        );
        assert_eq!(list("parent"), [TableRow::Process { app: 0, process: 0 }]);
        assert_eq!(list("12"), [TableRow::Process { app: 1, process: 2 }]);
        assert!(list("private").is_empty());
    }

    #[test]
    fn process_rows_sort_across_groups_and_filter_by_image_owner_kind_or_pid() {
        let mut data = attribution();
        data.processes[0].name = "z.exe".into();
        data.processes[1].name = "helper.exe".into();
        data.processes[2].name = "service.exe".into();
        data.apps[0].name = "Browser".into();
        let source = memory::Source {
            a: &data,
            mode: SharedMode::Fair,
        };
        let list = |filter, text, sort| {
            processes::process_rows(
                &source,
                &Accounts::new(),
                filter,
                text,
                sort,
                RowOptions::default(),
            )
            .rows
        };
        let first = TableRow::Process { app: 0, process: 0 };
        let second = TableRow::Process { app: 0, process: 1 };
        let service = TableRow::Process { app: 1, process: 2 };
        let by_commit = Sort::by(Column::Commit);
        assert_eq!(list(None, "", by_commit), [service, second, first]);
        let by_type = by_commit.clicked(Column::Kind);
        assert_eq!(list(None, "", by_type), [first, second, service]);
        assert_eq!(
            list(None, "", by_type.clicked(Column::Kind)),
            [service, first, second]
        );
        assert_eq!(list(None, " 11 ", by_commit), [second]);
        assert_eq!(list(None, "HELPER", by_commit), [second]);
        assert_eq!(list(None, "browser", by_commit), [second, first]);
        assert_eq!(list(Some(AppKind::Service), "", by_commit), [service]);
        assert_eq!(
            list(None, "", by_commit.clicked(Column::Name)),
            [second, service, first]
        );
        assert_eq!(
            list(None, "", by_commit.clicked(Column::Pid)),
            [first, second, service]
        );
    }

    #[test]
    fn user_sort_uses_the_live_accounts_in_both_lists() {
        use rwpi_data::collectors::process_control::Account;
        let data = attribution();
        let source = memory::Source {
            a: &data,
            mode: SharedMode::Fair,
        };
        let accounts = ["zoe", "bob", "alice"]
            .into_iter()
            .enumerate()
            .map(|(i, name)| {
                (
                    source.process(i).id(),
                    Account {
                        name: Some(name.into()),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let sort = Sort::by(Column::Cpu).clicked(Column::User);
        let flat =
            processes::process_rows(&source, &accounts, None, "", sort, RowOptions::default());
        let grouped = table_rows(
            &source,
            &accounts,
            None,
            "",
            sort,
            &HashSet::from(["b".into()]),
            RowOptions::default(),
        );
        let first = TableRow::Process { app: 0, process: 0 };
        let second = TableRow::Process { app: 0, process: 1 };
        assert_eq!(
            flat.rows,
            [TableRow::Process { app: 1, process: 2 }, second, first]
        );
        assert_eq!(
            grouped.rows,
            [TableRow::App(1), TableRow::App(0), second, first]
        );
    }

    #[test]
    fn type_sort_keeps_children_with_their_app_in_pid_order() {
        let a = attribution();
        let expanded = HashSet::from(["b".to_owned()]);
        let by_type = Sort::by(Column::Commit).clicked(Column::Kind);
        let app = TableRow::App(0);
        let service = TableRow::App(1);
        let first = TableRow::Process { app: 0, process: 0 };
        let second = TableRow::Process { app: 0, process: 1 };
        assert_eq!(
            rows(&a, None, by_type, &expanded),
            [app, first, second, service]
        );
        assert_eq!(
            rows(&a, None, by_type.clicked(Column::Kind), &expanded),
            [service, app, first, second]
        );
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
        // The filter applies to applications, including a single-process group.
        let all: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_eq!(
            rows(&a, Some(AppKind::Service), sort, &all),
            [TableRow::App(1), TableRow::Process { app: 1, process: 2 }]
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
    fn expanded_child_details_follow_the_visible_process_instance() {
        let mut data = cpu_with_exited(0.1, &[]);
        let expanded = HashSet::from(["app".into()]);
        let selected = Selection::Process(ProcessId {
            pid: 1,
            create_time: 0,
        });
        let list = |cpu: &AppsCpu, expanded: &HashSet<String>, query: &str| {
            table_rows(
                &cpu::Source { cpu },
                &Accounts::new(),
                None,
                query,
                Sort::by(Column::Cpu),
                expanded,
                RowOptions {
                    selected: Some(&selected),
                    ..Default::default()
                },
            )
        };
        let shown = list(&data, &expanded, "");
        assert_eq!(shown.focus, Some(TableRow::Process { app: 0, process: 0 }));
        assert_eq!(shown.selected.as_deref(), Some("app"));
        assert_eq!(list(&data, &HashSet::new(), "").focus, None);
        assert_eq!(list(&data, &expanded, "no-match").focus, None);
        data.processes[0].create_time += 1;
        assert_eq!(list(&data, &expanded, "").focus, None);
    }

    #[test]
    fn totals_name_counts_entries_in_the_current_list() {
        assert_eq!(totals_name(false, 1, 4), "1 application");
        assert_eq!(totals_name(false, 2, 4), "2 applications");
        assert_eq!(totals_name(true, 0, 1), "1 process");
        assert_eq!(totals_name(true, 0, 4), "4 processes");
    }

    #[test]
    fn totals_count_grouped_exits_once_and_respect_process_filters() {
        let cpu = cpu_with_exited(0.25, &[0.125; EXITED_ROWS + 1]);
        let source = cpu::Source { cpu: &cpu };
        let sort = Sort::by(Column::Cpu);
        let expanded = ["app".to_owned()].into();
        let groups = table_rows(
            &source,
            &Accounts::new(),
            None,
            "",
            sort,
            &expanded,
            RowOptions::default(),
        );
        let usage = |rows: &Rows, flat| {
            let indices: Vec<_> = contributors(&cpu.apps, &rows.rows, flat)
                .flat_map(|(_, ids)| ids.iter().copied())
                .collect();
            cpu::usage_of(&cpu, &indices).total()
        };
        assert_eq!(
            usage(&groups, false),
            0.25 + 0.125 * (EXITED_ROWS + 1) as f64
        );
        let filtered = processes::process_rows(
            &source,
            &Accounts::new(),
            None,
            "10",
            sort,
            RowOptions::default(),
        );
        assert_eq!(usage(&filtered, true), 0.125);
    }

    #[test]
    fn flat_rows_keep_exits_distinct_and_selection_never_follows_a_reused_pid() {
        let mut data = cpu_with_exited(0.1, &[0.5, 0.2, 0.4, 0.3]);
        data.processes[0].create_time = 20;
        data.processes[1].pid = 1;
        data.processes[1].create_time = 10;
        let selected = ProcessId {
            pid: 1,
            create_time: 10,
        };
        let list = |cpu: &AppsCpu, query| {
            processes::process_rows(
                &cpu::Source { cpu },
                &Accounts::new(),
                None,
                query,
                Sort::by(Column::Cpu),
                RowOptions {
                    selected: Some(&Selection::Process(selected)),
                    ..Default::default()
                },
            )
        };
        let all = list(&data, "");
        assert_eq!(all.rows.len(), 5);
        assert!(all
            .rows
            .iter()
            .all(|row| matches!(row, TableRow::Process { .. })));
        assert_eq!(all.focus, Some(TableRow::Process { app: 0, process: 1 }));
        assert_eq!(all.selected.as_deref(), Some("app"));
        assert_eq!(list(&data, "1").rows.len(), 2);
        assert!(list(&data, "p1.exe").focus.is_none());
        data.apps[0].processes.remove(1);
        assert!(list(&data, "").focus.is_none());
    }

    #[test]
    fn exited_processes_follow_running_ones_and_many_are_summed_up() {
        let expanded: HashSet<String> = ["app".to_string()].into();
        let sort = Sort::by(Column::Cpu);
        let rows = |cpu: &AppsCpu| {
            table_rows(
                &cpu::Source { cpu },
                &Accounts::new(),
                None,
                "",
                sort,
                &expanded,
                RowOptions::default(),
            )
            .rows
        };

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
    fn power_requests_only_the_selected_energy_readings() {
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
            let expected = match period {
                Period::LastRefresh => elevated,
                Period::SinceClear => Parts {
                    power_period: true,
                    ..Parts::default()
                },
            };
            assert_eq!(needs(Some(Page::Power), period, true, none), expected);
            // Unelevated there is no estimate to share out.
            assert_eq!(
                needs(Some(Page::Power), period, false, none),
                Parts::default()
            );
        }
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
            power_period: false,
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
        let selected = |filter, key: Option<&str>| {
            let selection = key.map(|key| Selection::App(key.into()));
            table_rows(
                &source,
                &Accounts::new(),
                filter,
                "",
                sort,
                &none,
                RowOptions {
                    selected: selection.as_ref(),
                    ..Default::default()
                },
            )
            .selected
        };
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
                    TableRow::Ancestor(_)
                    | TableRow::Totals
                    | TableRow::App(_)
                    | TableRow::Exited { .. } => None,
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
