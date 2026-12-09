//! Applications: what each application, service, Windows component and kernel
//! group uses. Three pages share the table, kind filter, expanded rows and
//! selection: Summary (RAM freed if closed, CPU), CPU and Memory.

mod cpu;
mod memory;
mod period;
mod summary;

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, rgba, svg, uniform_list, AnyElement, Context, Div, ElementId,
    EventEmitter, HighlightStyle, InteractiveText, SharedString, Stateful, StyledText, Task,
    UnderlineStyle, Window,
};
use rwpi_collectors::app_cpu::AppCpuCollector;
use rwpi_collectors::elevation;
use rwpi_collectors::power::{self, ClockTime, PowerSource};
use rwpi_collectors::working_set::{ScanDetail, WorkingSetCollector};
use rwpi_core::app_cpu::{AppCpu, AppsCpu, ExitInfo, ProcessCpu};
use rwpi_core::apps::{service_name, AppKind, Service};
use rwpi_core::attribution::{
    attribute, AppAttribution, Attribution, ProcessAttribution, SharedMode,
};
use rwpi_core::cpu_period::CpuPeriod;
use rwpi_core::roles::MAIN_ROLE;

use crate::{
    assets::{
        CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON, KIND_APP_ICON, KIND_KERNEL_ICON, KIND_SERVICE_ICON,
        KIND_WINDOWS_ICON, REFRESH_ICON,
    },
    components::{
        scrollbar::{scroll_table, scroll_y, ScrollState},
        tooltip,
        widgets::{muted, segment, segmented, swatch},
    },
    sampler::{self, SamplerControl, Schedule},
    settings::Settings,
    theme,
};

use memory::Breakdown;
use summary::Values;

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
/// Height of every table row; a `uniform_list` needs rows of one height.
const ROW_HEIGHT: f32 = 32.;
const DETAIL_WIDTH: f32 = 360.;

/// Text of the link in the access notice that restarts the app elevated.
const RESTART_LINK: &str = "Restart as administrator";

/// A page of the Applications view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    /// RAM freed if closed and CPU use, side by side.
    Summary,
    Cpu,
    Memory,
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
    /// The selected application if it is listed, else the first listed.
    selected: Option<String>,
}

/// The applications of kind `filter` (all when `None`) sorted by `sort`, each
/// followed by its processes when its key is in `expanded` and it has more than
/// one: running ones first, then exited ones (summed up in one row when there are
/// more than `EXITED_ROWS`). Ties are ordered by name (applications) or PID
/// (processes), so rows keep their places across samples.
fn table_rows(
    s: &impl TableSource,
    filter: Option<AppKind>,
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
    let mut apps: Vec<usize> = (0..s.app_count())
        .filter(|&i| filter.is_none_or(|kind| s.app(i).kind == kind))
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
        .map(str::to_string)
        .or_else(|| apps.first().map(|&i| s.app(i).key.to_string()));
    Rows { rows, selected }
}

/// Data a refresh collects.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Parts {
    memory: bool,
    /// CPU use since the refresh before.
    cpu: bool,
    /// CPU use since the period started (the app started, or Clear).
    period: bool,
}

impl Parts {
    fn any(self) -> bool {
        self.memory || self.cpu || self.period
    }

    fn or(self, other: Parts) -> Parts {
        Parts {
            memory: self.memory || other.memory,
            cpu: self.cpu || other.cpu,
            period: self.period || other.period,
        }
    }
}

/// What refreshes collect, set by the view and read by the sampler before each
/// refresh.
#[derive(Debug, Clone, Default)]
struct Wanted {
    /// What the shown page needs: collected by scheduled refreshes.
    parts: Parts,
    /// Collected by the next refresh instead, once: data a page newly needs.
    once: Option<Parts>,
    /// Start the period afresh at the next refresh.
    reset_period: bool,
    /// The application whose threads the CPU sample describes: the one in the
    /// CPU page's detail panel.
    inspect: Option<String>,
    recheck: Option<Duration>,
    detail: ScanDetail,
}

impl Wanted {
    fn scan_settings(&mut self, settings: &Settings) {
        self.recheck = settings.recheck.every();
        self.detail = settings.scan_detail();
    }
}

/// The collectors, on the sampler thread. The memory one is made when first
/// needed: making it enables a privilege and prepares a scan.
struct Collectors {
    cpu: AppCpuCollector,
    memory: Option<WorkingSetCollector>,
}

/// One refresh: what was asked for at the time.
struct Refresh {
    memory: Option<Attribution>,
    cpu: Option<AppsCpu>,
    /// CPU use over the period, and its start (FILETIME units); `None` when not
    /// asked for or the period has a single reading yet.
    period: Option<(AppsCpu, u64)>,
    /// The period was started afresh.
    reset: bool,
}

/// Collects what `wanted` asks for: the CPU sample first (cheap; it ends the
/// interval), then the memory scan.
fn collect(collectors: &mut Collectors, wanted: &Mutex<Wanted>) -> anyhow::Result<Refresh> {
    let (parts, reset, wanted) = {
        let mut wanted = wanted.lock().unwrap_or_else(PoisonError::into_inner);
        let parts = wanted.once.take().unwrap_or(wanted.parts);
        let reset = std::mem::take(&mut wanted.reset_period);
        (parts, reset, wanted.clone())
    };
    let cpu = if parts.cpu || parts.period || reset {
        Some(collectors.cpu.sample(wanted.inspect.as_deref())?)
    } else {
        // Not sampled for now: the next sample measures rates afresh.
        collectors.cpu.pause();
        None
    };
    if reset {
        collectors.cpu.reset_period();
    }
    let period = if parts.period {
        collectors.cpu.period()
    } else {
        None
    };
    let memory = if parts.memory {
        let collector = match &mut collectors.memory {
            Some(collector) => collector,
            None => collectors.memory.insert(WorkingSetCollector::new()?),
        };
        collector.set_recheck_interval(wanted.recheck);
        collector.set_detail(wanted.detail);
        Some(attribute(&collector.scan()?))
    } else {
        None
    };
    Ok(Refresh {
        memory,
        cpu,
        period,
        reset,
    })
}

/// The latest memory scan with lookups by application key and PID, which the
/// Summary page joins with the CPU sample.
struct MemoryData {
    attribution: Attribution,
    app_by_key: HashMap<String, usize>,
    process_by_pid: HashMap<u32, usize>,
}

impl MemoryData {
    fn new(attribution: Attribution) -> Self {
        Self {
            app_by_key: attribution
                .apps
                .iter()
                .enumerate()
                .map(|(i, app)| (app.key.clone(), i))
                .collect(),
            process_by_pid: attribution
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| (p.pid, i))
                .collect(),
            attribution,
        }
    }

    fn app(&self, key: &str) -> Option<&AppAttribution> {
        self.app_by_key.get(key).map(|&i| &self.attribution.apps[i])
    }

    fn process(&self, pid: u32) -> Option<&ProcessAttribution> {
        self.process_by_pid
            .get(&pid)
            .map(|&i| &self.attribution.processes[i])
    }
}

/// What refreshes collect with page `shown` on screen (`None`: the view is
/// hidden) and the CPU page set to `period`.
fn needs(shown: Option<Page>, period: Period) -> Parts {
    match shown {
        Some(Page::Summary) => Parts {
            memory: true,
            cpu: true,
            period: false,
        },
        Some(Page::Cpu) => Parts {
            memory: false,
            cpu: period == Period::LastRefresh,
            period: period == Period::SinceClear,
        },
        Some(Page::Memory) => Parts {
            memory: true,
            ..Parts::default()
        },
        None => Parts::default(),
    }
}

/// Whether data collected `age` ago (`None`: never) should be refreshed now, on
/// `schedule`: when missing, or older than the refresh interval.
fn stale(age: Option<Duration>, schedule: Schedule) -> bool {
    match (age, schedule) {
        (None, _) => true,
        (Some(age), Schedule::Every(interval)) => age >= interval,
        (Some(_), Schedule::Manual) => false,
    }
}

/// What the CPU page's figures cover.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Period {
    /// Since the refresh before: rates and shares now.
    LastRefresh,
    /// Since the app started, or since the user cleared.
    SinceClear,
}

/// When each part of the data was last refreshed.
#[derive(Debug, Clone, Copy, Default)]
struct Freshness {
    memory: Option<Instant>,
    cpu: Option<Instant>,
    period: Option<Instant>,
}

pub struct ApplicationsView {
    memory: Option<MemoryData>,
    cpu: Option<AppsCpu>,
    /// CPU use since the period started, and when it started (FILETIME units).
    period_data: Option<(CpuPeriod, u64)>,
    fresh: Freshness,
    page: Page,
    /// The page on screen; `None` while the view is hidden.
    shown: Option<Page>,
    /// The application the table highlights and the detail panel shows, by key,
    /// so it survives samples and pages. When it is not listed (filtered out,
    /// exited, or nothing chosen yet) the first listed takes its place and stays:
    /// on the CPU page the first row changes with every sample.
    selected: Option<String>,
    /// `selected` was clicked, or chosen as the default once the page had all
    /// its data; until then each render picks the first row anew.
    selection_pinned: bool,
    /// Applications whose processes are listed under them, by key.
    expanded: HashSet<String>,
    /// Only applications of this kind are listed; `None` lists all.
    filter: Option<AppKind>,
    mode: SharedMode,
    breakdown: Breakdown,
    /// Per page, in `Page` order.
    sorts: [Sort; 3],
    /// What the CPU page shows.
    period: Period,
    /// The period's first reading, taken at startup, has not arrived yet.
    awaiting_baseline: bool,
    /// One sampler refreshes everything, on the schedule from the settings;
    /// each refresh collects only what `wanted` asks for.
    control: SamplerControl,
    wanted: Arc<Mutex<Wanted>>,
    schedule: Schedule,
    power: PowerSource,
    /// A refresh was asked for and its result has not arrived yet.
    refreshing: bool,
    /// Wall-clock time of the latest refresh.
    updated_at: Option<ClockTime>,
    table_scroll: ScrollState,
    /// Horizontal scroll of the table, when the window is too narrow for it.
    table_scroll_x: ScrollState,
    detail_scroll: ScrollState,
    /// Running as administrator; changes what the "could not be read" notices say.
    elevated: bool,
    /// How the Summary page shows amounts.
    values: Values,
    /// RAM Windows can use, the base of the Summary page's RAM shares.
    usable_ram: Option<u64>,
    _poll: Task<()>,
    _power_watch: Task<()>,
}

impl ApplicationsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<Settings>();
        let power = power::power_source();
        let schedule = settings.applications_schedule(power);
        let mut wanted = Wanted {
            // The period starts with the app: its first reading is taken now,
            // whatever is shown.
            once: Some(Parts {
                cpu: true,
                ..Parts::default()
            }),
            ..Wanted::default()
        };
        wanted.scan_settings(settings);
        let wanted = Arc::new(Mutex::new(wanted));
        let shared = wanted.clone();
        let (rx, control) = sampler::spawn_pausable(
            "applications",
            schedule,
            true,
            || {
                Ok(Collectors {
                    cpu: AppCpuCollector::new()?,
                    memory: None,
                })
            },
            move |collectors| collect(collectors, &shared),
            |collectors: &mut Collectors| collectors.cpu.pause(),
        );
        // Refresh settings change the schedule; the "*" thresholds the rendering.
        cx.observe_global::<Settings>(|view, cx| {
            view.apply_settings(cx);
            cx.notify();
        })
        .detach();
        let poll = sampler::forward_all(cx, rx, Self::receive);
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
            period_data: None,
            fresh: Freshness::default(),
            page: Page::Summary,
            shown: None,
            selected: None,
            selection_pinned: false,
            expanded: HashSet::new(),
            filter: None,
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
            // What closing an application gives back is what the user acts on.
            sorts: [
                Sort::by(Column::Freed),
                Sort::by(Column::Cpu),
                Sort::by(Column::Freed),
            ],
            period: Period::LastRefresh,
            awaiting_baseline: true,
            control,
            wanted,
            schedule,
            power,
            refreshing: false,
            updated_at: None,
            table_scroll: ScrollState::default(),
            table_scroll_x: ScrollState::default(),
            detail_scroll: ScrollState::default(),
            elevated: elevation::is_elevated(),
            values: Values::Exact,
            // Static; read once.
            usable_ram: rwpi_collectors::system::usable_memory()
                .inspect_err(|e| tracing::warn!("cannot read the usable RAM: {e:#}"))
                .ok(),
            _poll: poll,
            _power_watch: power_watch,
        }
    }

    fn receive(&mut self, refresh: Refresh) {
        let now = Instant::now();
        if let Some(attribution) = refresh.memory {
            self.memory = Some(MemoryData::new(attribution));
            self.fresh.memory = Some(now);
        }
        if let Some(cpu) = refresh.cpu {
            self.cpu = Some(cpu);
            self.fresh.cpu = Some(now);
        }
        if refresh.reset {
            self.period_data = None;
            self.fresh.period = None;
        }
        if let Some((span, since)) = refresh.period {
            self.period_data = Some((CpuPeriod::of(&span, since), since));
            self.fresh.period = Some(now);
        }
        self.refreshing = false;
        self.updated_at = Some(power::local_time());
        if self.awaiting_baseline {
            self.awaiting_baseline = false;
        }
        // After a clear the period has one reading; its page needs a second.
        self.update_sampling();
    }

    fn wanted(&self) -> std::sync::MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Applies the refresh settings for the current power source.
    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        self.schedule = settings.applications_schedule(self.power);
        self.control.set_schedule(self.schedule);
        self.wanted().scan_settings(settings);
    }

    /// Shows `page`, or with `None` hides the view.
    pub fn show(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        self.shown = page;
        if let Some(page) = page {
            self.page = page;
        }
        self.update_sampling();
        cx.notify();
    }

    /// Collects only what the shown page needs: the memory scan is expensive,
    /// and any periodic wake-up costs battery. Data the page needs that is
    /// missing, or older than the refresh interval, is refreshed at once (only
    /// that part); nothing is sampled while the view is hidden.
    fn update_sampling(&mut self) {
        let parts = needs(self.shown, self.period);
        let now = Instant::now();
        let age = |at: Option<Instant>| at.map(|at| now.duration_since(at));
        let due = Parts {
            memory: parts.memory && stale(age(self.fresh.memory), self.schedule),
            cpu: parts.cpu && stale(age(self.fresh.cpu), self.schedule),
            period: parts.period && stale(age(self.fresh.period), self.schedule),
        };
        {
            let mut wanted = self.wanted();
            wanted.parts = parts;
            if due.any() {
                wanted.once = Some(wanted.once.map_or(due, |once| once.or(due)));
            }
        }
        self.control
            .set_active(parts.any() || self.awaiting_baseline);
        if due.any() {
            self.control.refresh();
        }
    }

    /// Refreshes what the page shows now, whatever the schedule.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refreshing = true;
        let parts = needs(self.shown, self.period);
        self.wanted().once = Some(parts);
        self.control.refresh();
        cx.notify();
    }

    /// Shows CPU use since the last refresh or since the period started.
    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.update_sampling();
        cx.notify();
    }

    /// Starts the period afresh: the next refresh, at once, is its first
    /// reading, and the one after it gives the first figures.
    fn clear(&mut self, cx: &mut Context<Self>) {
        self.period_data = None;
        self.fresh.period = None;
        {
            let mut wanted = self.wanted();
            wanted.reset_period = true;
            wanted.once = Some(Parts {
                cpu: true,
                ..Parts::default()
            });
        }
        self.control.refresh();
        cx.notify();
    }

    /// Selects an application the user clicked. On the CPU page it is sampled at
    /// once, so its threads are described without waiting for the next refresh.
    fn select(&mut self, key: String, cx: &mut Context<Self>) {
        if self.page == Page::Cpu && self.period == Period::LastRefresh && self.inspect(Some(&key))
        {
            self.wanted().once = Some(Parts {
                cpu: true,
                ..Parts::default()
            });
            self.control.refresh();
        }
        self.selected = Some(key);
        self.selection_pinned = true;
        cx.notify();
    }

    /// Has the CPU sample describe the threads of `key`'s application from the
    /// next refresh on; returns whether that changed.
    fn inspect(&self, key: Option<&str>) -> bool {
        let mut wanted = self.wanted();
        let changed = wanted.inspect.as_deref() != key;
        if changed {
            wanted.inspect = key.map(str::to_string);
        }
        changed
    }

    fn sort(&self) -> Sort {
        self.sorts[self.page as usize]
    }

    /// Explains unreadable processes and what would make them readable; when not
    /// elevated, offers the elevated restart as a link.
    fn access_notice(&self, a: &Attribution, cx: &mut Context<Self>) -> Div {
        let unreadable = format!(
            "{} of {} processes could not be read",
            a.inaccessible_processes,
            a.processes.len()
        );
        let effect = "only their private memory is known, so shared and total figures \
                      marked \"≥\" are lower bounds (\"–\": unknown).";
        if self.elevated {
            return notice(format!("{unreadable} (protected processes); {effect}"));
        }
        self.restart_notice(
            format!(
                "{unreadable} (other users' processes, services, protected processes); \
                 {effect} Windows also hides from non-administrators how many processes \
                 share memory without a file, so those sharers and fair shares are \
                 estimated (*). "
            ),
            "to read most processes and get exact share counts.",
            cx,
        )
    }

    /// A notice ending in the restart link followed by `after`.
    fn restart_notice(&self, text: String, after: &str, cx: &mut Context<Self>) -> Div {
        let link_start = text.len();
        let text = format!("{text}{RESTART_LINK} {after}");
        let link = link_start..link_start + RESTART_LINK.len();
        let accent = rgb(theme::ACCENT).into();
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

    /// A refresh button, when the shown memory data is from and when the next
    /// scan is.
    fn refresh_row(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>();
        let schedule = match settings.applications_schedule(self.power) {
            Schedule::Every(interval) if interval.as_secs() >= 60 => {
                format!("refreshes every {} min", interval.as_secs() / 60)
            }
            Schedule::Every(interval) => format!("refreshes every {} s", interval.as_secs()),
            Schedule::Manual if self.power == PowerSource::Battery => {
                "on battery: refreshes only when asked (Settings)".into()
            }
            Schedule::Manual => "refreshes only when asked (Settings)".into(),
        };
        let updated = self
            .updated_at
            .map_or_else(String::new, |t| format!("Updated {t} · "));
        let tooltip = if self.refreshing {
            "Refreshing…"
        } else {
            "Refresh now"
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("refresh")
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .tooltip(tooltip::text(tooltip))
                    .map(|d| {
                        if self.refreshing {
                            d.opacity(0.5)
                        } else {
                            d.cursor_pointer()
                                .hover(|s| s.bg(rgb(theme::CHROME)))
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                        }
                    })
                    .child(
                        svg()
                            .path(REFRESH_ICON)
                            .size(px(16.))
                            .text_color(rgb(theme::TEXT)),
                    ),
            )
            .child(muted(format!("{updated}{schedule}")))
    }

    fn controls(&self, cx: &mut Context<Self>) -> Div {
        let filter = |kind: Option<AppKind>, label: &'static str| {
            segment(
                ("filter", kind.map_or(0, |k| k as usize + 1)),
                label,
                self.filter == kind,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = kind;
                cx.notify();
            }))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_6()
            .gap_y_2()
            .child(labeled_toggle(
                "Show",
                [
                    filter(None, "All"),
                    filter(Some(AppKind::Application), "Apps"),
                    filter(Some(AppKind::Service), "Services"),
                    filter(Some(AppKind::Windows), "Windows"),
                    filter(Some(AppKind::Kernel), "Kernel"),
                ],
            ))
            .when(self.page == Page::Summary, |d| {
                d.child(summary::controls(self, cx))
            })
            .when(self.page == Page::Cpu, |d| d.child(cpu::controls(self, cx)))
            .when(self.page == Page::Memory, |d| {
                d.children(memory::controls(self, cx))
            })
    }

    /// A row of the shown page's table; `i` is its index.
    fn table_row(&self, i: usize, row: TableRow, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.page {
            Page::Summary => summary::row(self, i, row, cx),
            Page::Cpu if self.period == Period::SinceClear => period::row(self, i, row, cx),
            Page::Cpu => cpu::row(self, i, row, cx),
            Page::Memory => memory::row(self, i, row, cx),
        }
    }

    fn table(
        &self,
        rows: Vec<TableRow>,
        columns: &[ColumnSpec],
        bar: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        // Only the rows in view are built and laid out; the table is redrawn on
        // every hover change, so building all of them costs CPU time.
        let list = uniform_list(
            "app-table",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                range
                    .filter_map(|i| this.table_row(i, *rows.get(i)?, cx))
                    .collect::<Vec<AnyElement>>()
            }),
        );
        let sort = self.sort();
        let header_cell = |column: Column, label: &'static str, base: Div| {
            let sorted = (sort.column == column).then_some(sort.descending);
            let arrow = match sorted {
                Some(true) => " ▾",
                Some(false) => " ▴",
                None => "",
            };
            base.id(("sort", column as usize))
                .py_1()
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(theme::TEXT)))
                .when(sorted.is_some(), |d| d.text_color(rgb(theme::TEXT)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let page = this.page as usize;
                    this.sorts[page] = this.sorts[page].clicked(column);
                    cx.notify();
                }))
                .child(format!("{label}{arrow}"))
        };
        let header = div()
            .flex()
            .text_xs()
            .text_color(rgb(theme::TEXT_MUTED))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(header_cell(Column::Name, "Name", name_cell()))
            .children(columns.iter().map(|c| {
                header_cell(c.column, c.label, numeric_cell(c.width))
                    .when_some(c.tooltip, |d, tip| d.tooltip(tooltip::text(tip)))
            }))
            .when(bar, |d| d.child(div().w(px(COL_BAR)).flex_none()));
        let min_width = NAME_MIN
            + columns.iter().map(|c| c.width).sum::<f32>()
            + if bar { COL_BAR } else { 0. };

        crate::components::widgets::panel()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .gap_0()
            .p_2()
            .child(
                scroll_table(
                    "app-table-x",
                    &self.table_scroll_x,
                    &self.table_scroll,
                    header,
                    list,
                    px(min_width),
                )
                .flex_1(),
            )
    }

    /// The row of an application: selectable, with an expander when it has
    /// several processes, its kind icon and name. The caller adds the values.
    fn app_row(&self, i: usize, app: AppIdentity, cx: &mut Context<Self>) -> Stateful<Div> {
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
                    .hover(|s| s.bg(rgb(theme::BORDER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&key) {
                            this.expanded.insert(key.clone());
                        }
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
                            .text_color(rgb(theme::TEXT_MUTED)),
                    )
            });
        table_row(i)
            .cursor_pointer()
            .map(|d| {
                if is_selected {
                    d.bg(rgb(theme::SELECTED))
                } else {
                    d.hover(|s| s.bg(rgb(theme::CHROME)))
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| this.select(key.clone(), cx)))
            .child(
                name_cell()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(expander)
                    .child(kind_icon(("app-kind", i), app.kind))
                    .child(div().min_w(px(0.)).truncate().child(app.name.to_string())),
            )
            .child(cell(COL_PROCESSES, app.processes.len().to_string()))
            .when(app.exited, |d| d.opacity(EXITED_OPACITY))
    }
}

impl Render for ApplicationsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .size_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(self.controls(cx));

        let sort = self.sort();
        let selected = self.selected.as_deref().filter(|_| self.selection_pinned);
        let rows = match self.page {
            Page::Summary => summary::rows(self, sort, selected),
            Page::Cpu if self.period == Period::SinceClear => period::rows(self, sort, selected),
            Page::Cpu => cpu::rows(self, sort, selected),
            Page::Memory => memory::rows(self, sort, selected),
        };
        let Some(Rows { rows, selected }) = rows else {
            return root.child(muted(match self.page {
                Page::Memory => "Scanning the working sets of all processes…",
                Page::Cpu if self.period == Period::SinceClear => {
                    "Measuring CPU use since the start…"
                }
                Page::Summary | Page::Cpu => "Measuring processor use…",
            }));
        };
        self.inspect(
            selected
                .as_deref()
                .filter(|_| self.page == Page::Cpu && self.period == Period::LastRefresh),
        );
        self.selected = selected.clone();
        // A default chosen before the page has all its data (the Summary page
        // lists applications by name until the memory scan arrives) is not kept.
        self.selection_pinned |= self.page != Page::Summary || self.memory.is_some();

        let (status, columns, bar) = match self.page {
            Page::Summary => (
                summary::status(self, cx),
                summary::columns(self.values),
                false,
            ),
            Page::Cpu if self.period == Period::SinceClear => {
                (period::status(self, cx), period::columns(), true)
            }
            Page::Cpu => (cpu::status(self, cx), cpu::columns(), true),
            Page::Memory => (memory::status(self, cx), memory::columns(self.mode), true),
        };
        let detail = selected.and_then(|key| match self.page {
            Page::Summary => summary::detail(self, &key, cx),
            Page::Cpu if self.period == Period::SinceClear => period::detail(self, &key, cx),
            Page::Cpu => cpu::detail(self, &key, cx),
            Page::Memory => memory::detail(self, &key, cx),
        });
        root.children(status).child(
            div()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .gap_4()
                .child(self.table(rows, &columns, bar, cx))
                .children(detail.map(|panel| {
                    scroll_y("app-detail", &self.detail_scroll, panel)
                        .w(px(DETAIL_WIDTH))
                        .flex_none()
                        .h_full()
                })),
        )
    }
}

/// A row of an applications table, `row` its index; all rows have one height.
fn table_row(row: usize) -> Stateful<Div> {
    div()
        .id(("row", row))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .items_center()
        .text_sm()
        .border_b_1()
        .border_color(rgb(theme::BORDER))
}

/// The row of a process of an expanded application, indented under the
/// application's name; `row` is its index in the table. The caller adds the
/// values; the name takes the process-count column too.
fn process_row(row: usize, p: ProcessIdentity, app_image: Option<&str>) -> Stateful<Div> {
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
    let exited = p.exit.is_some();
    table_row(row)
        .hover(|s| s.bg(rgb(theme::CHROME)))
        .when(exited, |d| d.opacity(EXITED_OPACITY))
        .child(
            div()
                .flex_1()
                .min_w(px(NAME_MIN + COL_PROCESSES))
                .px_2()
                .id(("process-name", row))
                .flex()
                .items_center()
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
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(p.pid.to_string()),
                )
                .children(label.map(|label| div().flex_1().min_w(px(0.)).truncate().child(label)))
                // The other windows are listed in the tooltip.
                .children(suffix.map(|suffix| {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(suffix)
                })),
        )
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
    match rwpi_collectors::power::clock_time_of(exit.time) {
        Some(at) => format!("exited {at}"),
        None => "exited".into(),
    }
}

/// When and how a process ended, and whether its processor time is estimated.
fn exit_description(exit: &ExitInfo) -> String {
    let mut text = match rwpi_collectors::power::clock_time_of(exit.time) {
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
fn exited_row(row: usize, images: &[&str]) -> Stateful<Div> {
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
    table_row(row)
        .hover(|s| s.bg(rgb(theme::CHROME)))
        .opacity(EXITED_OPACITY)
        .child(
            div()
                .flex_1()
                .min_w(px(NAME_MIN + COL_PROCESSES))
                .px_2()
                .id(("exited-name", row))
                .flex()
                .items_center()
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
}

/// What a process does in its application, e.g. "Renderer".
fn role_badge(role: &str) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .bg(rgb(theme::BORDER))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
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
        AppKind::Application => (KIND_APP_ICON, theme::KIND_APP),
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

fn labeled_toggle(label: &'static str, options: impl IntoIterator<Item = Stateful<Div>>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(muted(label))
        .child(segmented(options))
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
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(theme::CHROME))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text)
}

/// The name column: takes the width the numeric columns leave over, at least
/// `NAME_MIN` (the table then scrolls horizontally).
fn name_cell() -> Div {
    div().flex_1().min_w(px(NAME_MIN)).px_2()
}

/// An empty right-aligned numeric column.
fn numeric_cell(width: f32) -> Div {
    // Fixed width, so the name column absorbs a narrow window and headers stay
    // aligned with values.
    div().w(px(width)).flex_none().px_2().flex().justify_end()
}

fn cell(width: f32, text: impl Into<SharedString>) -> Div {
    numeric_cell(width).child(text.into())
}

/// The bar column of a row.
fn bar_cell(bar: Div) -> Div {
    div().w(px(COL_BAR)).flex_none().px_2().child(bar)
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
                        .text_color(rgb(theme::TEXT_MUTED))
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
        .text_color(rgb(theme::TEXT_MUTED))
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
        .text_color(rgb(theme::TEXT_MUTED))
        .border_b_1()
        .border_color(rgb(theme::BORDER))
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
        table_rows(&source, filter, sort, expanded, None).rows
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
        use rwpi_core::app_cpu::CpuUse;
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
            |cpu: &AppsCpu| table_rows(&cpu::Source { cpu }, None, sort, &expanded, None).rows;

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
    fn refreshes_collect_what_the_shown_page_needs() {
        let parts = |memory, cpu, period| Parts {
            memory,
            cpu,
            period,
        };
        let last = Period::LastRefresh;
        let since = Period::SinceClear;
        assert_eq!(needs(Some(Page::Summary), last), parts(true, true, false));
        assert_eq!(needs(Some(Page::Cpu), last), parts(false, true, false));
        assert_eq!(needs(Some(Page::Cpu), since), parts(false, false, true));
        assert_eq!(needs(Some(Page::Memory), since), parts(true, false, false));
        // Hidden: nothing, whatever the period (it is a difference of readings).
        assert_eq!(needs(None, since), Parts::default());
    }

    #[test]
    fn data_is_refreshed_when_missing_or_older_than_the_interval() {
        let every = Schedule::Every(Duration::from_secs(15));
        assert!(stale(None, every));
        assert!(stale(None, Schedule::Manual));
        assert!(!stale(Some(Duration::from_secs(14)), every));
        assert!(stale(Some(Duration::from_secs(15)), every));
        assert!(!stale(Some(Duration::from_secs(3600)), Schedule::Manual));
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
    fn selection_stays_while_listed_and_falls_back_to_the_first_row() {
        let a = attribution();
        let source = memory::Source {
            a: &a,
            mode: SharedMode::Fair,
        };
        let none = HashSet::new();
        let sort = Sort::by(Column::Commit);
        let selected = |filter, key| table_rows(&source, filter, sort, &none, key).selected;
        assert_eq!(selected(None, Some("b")).as_deref(), Some("b"));
        assert_eq!(selected(None, None).as_deref(), Some("a"));
        assert_eq!(
            selected(Some(AppKind::Service), Some("b")).as_deref(),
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
}
