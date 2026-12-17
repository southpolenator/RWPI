//! Summary page: what closing each application would free in RAM, next to its
//! processor use and (elevated) network traffic. Lists the applications of the
//! latest CPU sample (taken every refresh); RAM comes from the latest memory scan,
//! matched by application key and process ID; network use from the network sample
//! of the CPU sample's pass.

use std::cmp::Ordering;

use gpui::{div, prelude::*, Context, Div};
use rwpi_data::model::app_cpu::{format_cores, format_share, AppCpu, AppsCpu, CpuUse, ProcessCpu};
use rwpi_data::model::app_energy::AppsEnergy;
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::attribution::{Noticeable, SharedMode};
use rwpi_data::model::disk::{format_rate, AppsDisk};
use rwpi_data::model::gpu::AppsGpu;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{format_throughput, AppsNetwork};
use rwpi_data::model::npu::AppsNpu;
use rwpi_data::model::power::format_watts;
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, exited_row, process_label, process_row, small_header, small_row, table_rows,
    AppIdentity, ApplicationsView, Column, ColumnSpec, MemoryData, Page, ProcessIdentity, RowCells,
    Rows, ShowPage, Sort, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, muted},
    settings::Settings,
    theme,
};

pub(super) const COL_RAM: f32 = 104.;
pub(super) const COL_CPU: f32 = 104.;
pub(super) const COL_NETWORK: f32 = 104.;
pub(super) const COL_DISK: f32 = 104.;
pub(super) const COL_GPU: f32 = 88.;
pub(super) const COL_NPU: f32 = 88.;
pub(super) const COL_POWER: f32 = 88.;

/// Not scanned yet: the application or process is newer than the memory scan.
pub(super) const UNKNOWN: &str = "–";

const POWER_TOOLTIP: &str = "Windows' own estimate of the power used, averaged over the \
                             minute its latest estimate covers: processor and graphics \
                             (the energy counters shared out by processor time), display \
                             (charged to the application in front), network and disk. \
                             \"–\": not in that estimate (started since, or too little).";

const RAM_TOOLTIP: &str = "Freed if closed, from the latest memory scan: memory released \
                           when every process of the application exits (private pages, \
                           pages no other application uses, and GPU and NPU memory in no \
                           working set). \"–\": started or exited since the scan. * marks \
                           values that could be noticeably off because the sharers of some \
                           shared memory are inferred (thresholds in Settings). For a \
                           process: memory released if only it exits.";

const NETWORK_TOOLTIP: &str = "Data received and sent per second over the last update, in \
                               bits per second: TCP and UDP, loopback included.";

pub(super) const CORES_TOOLTIP: &str = "Processor time per second over the last update, in \
                             cores: 1 core is one logical processor busy all the \
                             time, user mode and kernel together.";

/// How the page shows amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Values {
    /// RAM in bytes ("3.7 GB"), CPU in cores ("0.92 cores").
    Exact,
    /// Shares of usable RAM and of all logical processors ("11.5%").
    Percent,
}

/// Formats amounts as `values` asks.
#[derive(Debug, Clone, Copy)]
pub(super) struct Units {
    values: Values,
    /// RAM Windows can use, the base of RAM shares; bytes are shown without it.
    usable_ram: Option<u64>,
    logical_processors: usize,
}

impl Units {
    fn of(view: &ApplicationsView, cpu: &AppsCpu) -> Self {
        Self::with(view, cpu.logical_processors)
    }

    /// The view's choice, with CPU shares of `logical_processors`.
    pub(super) fn with(view: &ApplicationsView, logical_processors: usize) -> Self {
        Self {
            values: view.values,
            usable_ram: view.usable_ram,
            logical_processors,
        }
    }

    pub(super) fn ram(self, bytes: u64) -> String {
        match (self.values, self.usable_ram) {
            (Values::Percent, Some(total)) if total > 0 => {
                format_share(bytes as f64 / total as f64)
            }
            _ => format_bytes(bytes),
        }
    }

    /// `share` of all logical processors' time.
    pub(super) fn cpu(self, share: f64) -> String {
        match self.values {
            Values::Percent => format_share(share),
            Values::Exact => format_cores(share * self.logical_processors as f64),
        }
    }
}

/// Header of CPU figures: in cores the unit is named once, not in every row.
pub(super) fn units_label(values: Values) -> &'static str {
    match values {
        Values::Exact => "CPU (cores)",
        Values::Percent => "CPU",
    }
}

/// The "Values: Exact / Percent" switch.
pub(super) fn controls(
    view: &ApplicationsView,
    compact: bool,
    cx: &mut Context<ApplicationsView>,
) -> Div {
    super::choice(
        "values",
        "Values",
        &[(Values::Exact, "Exact"), (Values::Percent, "Percent")],
        view.values,
        compact,
        cx,
        |this, values, cx| {
            this.values = values;
            cx.notify();
        },
    )
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    memory: Option<&'a MemoryData>,
    /// Only with traffic per process (elevated).
    network: Option<&'a AppsNetwork>,
    /// Physical disk I/O per process (elevated); file I/O is used without it.
    disk: Option<&'a AppsDisk>,
    /// GPU use per process, on a machine with a GPU.
    gpu: Option<&'a AppsGpu>,
    /// NPU use per process, on a machine with an NPU.
    npu: Option<&'a AppsNpu>,
    /// Windows' energy estimate per process (elevated).
    energy: Option<&'a AppsEnergy>,
}

/// The power of `processes` (indices into `cpu`'s) in `energy`; `None` when
/// the estimate names none of them.
fn power_of(cpu: &AppsCpu, energy: Option<&AppsEnergy>, processes: &[usize]) -> Option<f64> {
    energy?.of(processes.iter().map(|&p| instance(&cpu.processes[p])))
}

impl Source<'_> {
    /// Bytes received and sent per second by `processes`; 0 without traffic.
    fn traffic(&self, processes: &[usize]) -> f64 {
        self.network
            .and_then(|n| super::network::use_of(self.cpu, n, processes).throughput)
            .map_or(0., |t| t.total())
    }

    /// Disk (or file) bytes per second of application `app`.
    fn app_io(&self, app: usize) -> f64 {
        let a = &self.cpu.apps[app];
        super::disk::io_rate(self.cpu, self.disk, &a.usage, &a.processes)
    }

    fn process_io(&self, p: usize) -> f64 {
        super::disk::io_rate(self.cpu, self.disk, &self.cpu.processes[p].usage, &[p])
    }

    /// The busiest GPU engine's share of the interval for `processes`; zero
    /// without a GPU.
    fn gpu_share(&self, processes: &[usize]) -> f64 {
        self.gpu.map_or(0., |g| {
            super::gpu::share(g, &super::gpu::gpu_of(self.cpu, g, processes))
        })
    }

    /// NPU running time of `processes`; zero without an NPU.
    fn npu_busy(&self, processes: &[usize]) -> std::time::Duration {
        self.npu
            .map(|n| super::npu::npu_of(self.cpu, n, processes).busy)
            .unwrap_or_default()
    }

    /// Power of `processes` for sorting; those the estimate does not name below
    /// any it does.
    fn power(&self, processes: &[usize]) -> f64 {
        power_of(self.cpu, self.energy, processes).unwrap_or(-1.)
    }

    fn app_freed(&self, app: usize) -> Option<u64> {
        let app = self.memory?.app(&self.cpu.apps[app].key)?;
        Some(app.freed_if_closed())
    }

    fn process_freed(&self, process: usize) -> Option<u64> {
        let p = self
            .memory?
            .process(instance(&self.cpu.processes[process]))?;
        Some(p.freed_if_ended())
    }
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.cpu.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.cpu.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.cpu.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        match column {
            Column::Processes => self.cpu.apps[a]
                .processes
                .len()
                .cmp(&self.cpu.apps[b].processes.len()),
            Column::Cpu => self.cpu.apps[a]
                .usage
                .total()
                .total_cmp(&self.cpu.apps[b].usage.total()),
            Column::Network => self
                .traffic(&self.cpu.apps[a].processes)
                .total_cmp(&self.traffic(&self.cpu.apps[b].processes)),
            Column::Disk | Column::FileIo => self.app_io(a).total_cmp(&self.app_io(b)),
            Column::Gpu => self
                .gpu_share(&self.cpu.apps[a].processes)
                .total_cmp(&self.gpu_share(&self.cpu.apps[b].processes)),
            Column::Npu => self
                .npu_busy(&self.cpu.apps[a].processes)
                .cmp(&self.npu_busy(&self.cpu.apps[b].processes)),
            Column::Power => self
                .power(&self.cpu.apps[a].processes)
                .total_cmp(&self.power(&self.cpu.apps[b].processes)),
            _ => self.app_freed(a).cmp(&self.app_freed(b)),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        match column {
            Column::Cpu => self.cpu.processes[a]
                .usage
                .total()
                .total_cmp(&self.cpu.processes[b].usage.total()),
            Column::Network => self.traffic(&[a]).total_cmp(&self.traffic(&[b])),
            Column::Disk | Column::FileIo => self.process_io(a).total_cmp(&self.process_io(b)),
            Column::Gpu => self.gpu_share(&[a]).total_cmp(&self.gpu_share(&[b])),
            Column::Npu => self.npu_busy(&[a]).cmp(&self.npu_busy(&[b])),
            Column::Power => self.power(&[a]).total_cmp(&self.power(&[b])),
            _ => self.process_freed(a).cmp(&self.process_freed(b)),
        }
    }
}

/// The network data, if it has traffic per process.
fn traffic_data(view: &ApplicationsView) -> Option<&AppsNetwork> {
    view.network.as_deref().filter(|n| n.traffic)
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let source = Source {
        cpu: view.cpu.as_ref()?,
        memory: view.memory.as_ref(),
        network: traffic_data(view),
        disk: view.disk.as_deref(),
        gpu: view.gpu.as_deref(),
        npu: view.npu.as_deref(),
        energy: view.energy.as_deref(),
    };
    Some(table_rows(
        &source,
        view.filter,
        &view.query,
        sort,
        &view.expanded,
        selected,
    ))
}

/// The columns; network only where traffic per process is measured (elevated),
/// GPU and NPU only on a machine with them, power only where Windows' energy
/// estimate can be read (elevated).
pub(super) fn columns(
    values: Values,
    traffic: bool,
    disk: bool,
    gpu: bool,
    npu: bool,
    power: bool,
) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Freed, "RAM", COL_RAM).tip(RAM_TOOLTIP),
        col(Column::Cpu, units_label(values), COL_CPU).tip(match values {
            Values::Exact => CORES_TOOLTIP,
            Values::Percent => super::cpu::CPU_TOOLTIP,
        }),
    ];
    if traffic {
        columns.push(col(Column::Network, "Network", COL_NETWORK).tip(NETWORK_TOOLTIP));
    }
    columns.push(disk_column(disk, COL_DISK));
    if gpu {
        columns.push(col(Column::Gpu, "GPU", COL_GPU).tip(super::gpu::GPU_TOOLTIP));
    }
    if npu {
        columns.push(col(Column::Npu, "NPU", COL_NPU).tip(super::npu::NPU_TOOLTIP));
    }
    if power {
        columns.push(col(Column::Power, "Power", COL_POWER).tip(POWER_TOOLTIP));
    }
    columns
}

/// Summary's disk column: physical disk I/O where it is measured (elevated),
/// else file I/O, which every process has.
pub(super) fn disk_column(disk: bool, width: f32) -> ColumnSpec {
    use super::col;
    if disk {
        col(Column::Disk, "Disk", width).tip(super::disk::DISK_TOOLTIP)
    } else {
        col(Column::FileIo, "File I/O", width).tip(super::disk::FILE_TOOLTIP)
    }
}

/// Unelevated: that network use per application needs administrator rights
/// (Windows counts it for no one else).
pub(super) fn network_note(view: &ApplicationsView) -> Option<Note> {
    (!view.elevated).then(|| {
        let text = "Network use and power per application need administrator rights: \
                    restart as administrator (the shield in the toolbar), or install the \
                    RWPI service (Settings › Service), to see them here.";
        Note::warning(muted(text), text, "Network and power need admin rights")
    })
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    if let Some(cpu) = &view.cpu {
        let base = match (view.values, view.usable_ram) {
            (Values::Percent, Some(total)) => format!(
                " Percentages of the {} of RAM Windows can use and of all {} logical \
                 processors.",
                format_bytes(total),
                cpu.logical_processors
            ),
            (Values::Percent, None) => format!(
                " CPU as a percentage of all {} logical processors; RAM in bytes (the \
                 usable RAM is unknown).",
                cpu.logical_processors
            ),
            (Values::Exact, _) => String::new(),
        };
        let period = rwpi_data::model::cpu_period::format_period(cpu.interval);
        lines.push(Note::info(
            format!("CPU: the average over the {period} since the refresh before.{base}"),
            format!("CPU over the {period}"),
        ));
        lines.push(super::cpu::system_line(cpu));
    }
    if view.elevated {
        lines.push(match view.energy.as_deref() {
            None => Note::info(
                "Power: waiting for Windows' energy estimate (it makes one about once a \
                 minute).",
                "Power: waiting for Windows' estimate",
            ),
            Some(energy) => Note::info(
                format!(
                    "Power: Windows' latest energy estimate, over {} s; {} of the {} it \
                     estimated is of no running process (exited since, or interrupts).",
                    energy.duration_ms / 1000,
                    format_watts(energy.unmatched),
                    format_watts(energy.total)
                ),
                format!("Power: {} estimated", format_watts(energy.total)),
            ),
        });
    }
    lines.extend(super::summary::network_note(view));
    if let Some(memory) = view
        .memory
        .as_ref()
        .filter(|m| m.attribution.inaccessible_processes > 0)
    {
        lines.push(view.access_notice(&memory.attribution, cx));
    }
    lines
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let cpu = view.cpu.as_ref()?;
    let source = source(view)?;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::of(view, cpu);
    let figures = |ram: Fig, usage: &CpuUse, processes: &[usize]| {
        figures_of(view, &source, units, ram, usage, processes)
    };
    // Without shading, no cell is shaded: nothing to scale against.
    let scale = view
        .summary_totals
        .as_ref()
        .filter(|_| cx.global::<Settings>().shading.is_on());
    Some(match row {
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            let ram = Fig {
                text: app_ram(memory, app, marks, units),
                amount: app_freed(memory, app).map(|b| b as f64),
            };
            cells(
                view.app_row(i, app.into(), cx),
                figures(ram, &app.usage, &app.processes),
                scale,
            )
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            let ram = Fig {
                text: process_ram(memory, p, units),
                amount: process_freed(memory, p).map(|b| b as f64),
            };
            cells(row, figures(ram, &p.usage, &[process]), scale)
        }
        TableRow::Exited { app } => {
            let app = cpu.apps.get(app)?;
            let (images, usage) = super::cpu::exited_of(cpu, app);
            let exited: Vec<usize> = app
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            cells(
                exited_row(i, &images),
                figures(Fig::unknown(), &usage, &exited),
                scale,
            )
        }
    })
}

/// The figures of an application or process using `usage` with `processes`,
/// as the table and the detail panel show them; `ram` is the caller's.
fn figures_of(
    view: &ApplicationsView,
    source: &Source,
    units: Units,
    ram: Fig,
    usage: &CpuUse,
    processes: &[usize],
) -> Figures {
    let cpu = source.cpu;
    Figures {
        ram,
        cpu: Fig::of(units.cpu(usage.total()), usage.total()),
        network: source.network.map(|_| {
            let bytes = source.traffic(processes);
            Fig::of(format_throughput(bytes), bytes)
        }),
        io: {
            let rate = super::disk::io_rate(cpu, source.disk, usage, processes);
            Fig::of(format_rate(rate), rate)
        },
        gpu: source.gpu.map(|_| {
            let share = source.gpu_share(processes);
            Fig::of(format_share(share), share)
        }),
        npu: source.npu.map(|n| {
            let share = n.share(source.npu_busy(processes));
            Fig::of(format_share(share), share)
        }),
        // Windows' estimate, where it can be read; "–" where it names none of
        // the processes (or has not arrived yet).
        power: view
            .elevated
            .then(|| match power_of(cpu, source.energy, processes) {
                Some(watts) => Fig::of(format_watts(watts), watts),
                None => Fig::unknown(),
            }),
    }
}

/// The page's data as a [`TableSource`]; `None` before the first CPU sample.
fn source(view: &ApplicationsView) -> Option<Source<'_>> {
    Some(Source {
        cpu: view.cpu.as_ref()?,
        memory: view.memory.as_ref(),
        network: traffic_data(view),
        disk: view.disk.as_deref(),
        gpu: view.gpu.as_deref(),
        npu: view.npu.as_deref(),
        energy: view.energy.as_deref(),
    })
}

/// One column's figures over the listed applications: their total, and the
/// largest, which the cells' shading is relative to.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Span {
    pub(super) total: f64,
    pub(super) max: f64,
}

impl Span {
    fn add(&mut self, amount: f64) {
        self.total += amount;
        self.max = self.max.max(amount);
    }
}

/// The listed applications' figures, for the totals row and the shading.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Totals {
    applications: usize,
    processes: usize,
    /// The largest "freed if closed", for the shading; and what the listed
    /// applications hold with shared pages split fairly, which adds up
    /// (freed if closed does not: a page two applications share is freed by
    /// neither). `None` before the first scan.
    ram: Option<(Span, u64)>,
    cpu: Span,
    network: Option<Span>,
    io: Span,
    /// The busiest engine of all the listed applications' work together.
    gpu: Option<(Span, f64)>,
    npu: Option<Span>,
    power: Option<Span>,
}

/// The totals of the applications in `rows`.
pub(super) fn totals(view: &ApplicationsView, rows: &[TableRow]) -> Option<Totals> {
    let source = source(view)?;
    let cpu = source.cpu;
    let apps: Vec<&AppCpu> = rows
        .iter()
        .filter_map(|row| match *row {
            TableRow::App(i) => cpu.apps.get(i),
            _ => None,
        })
        .collect();
    let all: Vec<usize> = apps
        .iter()
        .flat_map(|a| a.processes.iter().copied())
        .collect();
    let mut t = Totals {
        applications: apps.len(),
        processes: all.len(),
        ram: view.memory.as_ref().map(|_| (Span::default(), 0)),
        network: source.network.map(|_| Span::default()),
        gpu: source
            .gpu
            .map(|_| (Span::default(), source.gpu_share(&all))),
        npu: source.npu.map(|_| Span::default()),
        power: view.elevated.then(Span::default),
        ..Totals::default()
    };
    for app in &apps {
        if let Some((span, fair)) = &mut t.ram {
            if let Some(a) = view
                .memory
                .as_ref()
                .filter(|_| !app.exited)
                .and_then(|m| m.app(&app.key))
            {
                span.add(a.freed_if_closed() as f64);
                *fair += a.total(SharedMode::Fair);
            }
        }
        t.cpu.add(app.usage.total());
        if let Some(span) = &mut t.network {
            span.add(source.traffic(&app.processes));
        }
        t.io.add(super::disk::io_rate(
            cpu,
            source.disk,
            &app.usage,
            &app.processes,
        ));
        if let Some((span, _)) = &mut t.gpu {
            span.add(source.gpu_share(&app.processes));
        }
        if let (Some(span), Some(n)) = (&mut t.npu, source.npu) {
            span.add(n.share(source.npu_busy(&app.processes)));
        }
        if let Some(span) = &mut t.power {
            span.add(power_of(cpu, source.energy, &app.processes).unwrap_or(0.));
        }
    }
    Some(t)
}

/// The totals row, frozen under the header: what the listed applications
/// use together.
pub(super) fn totals_row(view: &ApplicationsView) -> Option<RowCells> {
    let t = view.summary_totals.as_ref()?;
    let cpu = view.cpu.as_ref()?;
    let units = Units::of(view, cpu);
    let total = |text: String| super::total_cell(text);
    let row = RowCells::new()
        .child(super::total_name_cell(
            if view.filter.is_none() && view.query.trim().is_empty() {
                "All applications".to_string()
            } else {
                format!("{} listed applications", t.applications)
            },
        ))
        .child(total(t.processes.to_string()))
        .child(match t.ram {
            Some((_, fair)) => total(units.ram(fair))
                .id("total-ram")
                .tooltip(crate::components::tooltip::text(RAM_TOTAL_TOOLTIP))
                .into_any_element(),
            None => total(UNKNOWN.into()).into_any_element(),
        })
        .child(total(units.cpu(t.cpu.total)))
        .children(t.network.map(|s| total(format_throughput(s.total))))
        .child(total(format_rate(t.io.total)))
        .children(t.gpu.map(|(_, all)| {
            total(format_share(all))
                .id("total-gpu")
                .tooltip(crate::components::tooltip::text(GPU_TOTAL_TOOLTIP))
        }))
        .children(t.npu.map(|s| total(format_share(s.total))))
        .children(t.power.map(|s| total(format_watts(s.total))));
    Some(row)
}

const RAM_TOTAL_TOOLTIP: &str = "RAM the listed applications hold, shared pages split \
                                 fairly between them. Their \"freed if closed\" figures \
                                 do not add up: a page two applications share is freed \
                                 by neither alone.";
const GPU_TOTAL_TOOLTIP: &str = "The busiest engine's share for all the listed \
                                 applications' work together: applications busy on \
                                 different engines do not add up.";

/// "Freed if closed" from the latest memory scan; "–" when the application is
/// newer than it, or has exited (an older scan's figure would be stale).
fn app_ram(
    memory: Option<&MemoryData>,
    app: &AppCpu,
    marks: Option<Noticeable>,
    units: Units,
) -> String {
    ram_of_app(memory, &app.key, app.exited, marks, units)
}

/// "Freed if closed" of the application with `key`; see [`app_ram`].
pub(super) fn ram_of_app(
    memory: Option<&MemoryData>,
    key: &str,
    ended: bool,
    marks: Option<Noticeable>,
    units: Units,
) -> String {
    memory
        .filter(|_| !ended)
        .and_then(|m| m.app(key))
        .map_or_else(
            || UNKNOWN.to_string(),
            |app| super::memory::freed_as(app, marks, |bytes| units.ram(bytes)),
        )
}

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// What ending only `p` frees, from the latest memory scan; "–" as for
/// applications.
fn process_ram(memory: Option<&MemoryData>, p: &ProcessCpu, units: Units) -> String {
    ram_of_process(memory, instance(p), p.exit.is_some(), units)
}

/// What ending only process `id` frees; see [`process_ram`].
pub(super) fn ram_of_process(
    memory: Option<&MemoryData>,
    id: ProcessId,
    exited: bool,
    units: Units,
) -> String {
    memory
        .filter(|_| !exited)
        .and_then(|m| m.process(id))
        .map_or_else(
            || UNKNOWN.to_string(),
            |p| super::memory::process_freed_as(p, |bytes| units.ram(bytes)),
        )
}

/// An application's "freed if closed" in bytes, where [`app_ram`] shows one.
fn app_freed(memory: Option<&MemoryData>, app: &AppCpu) -> Option<u64> {
    memory
        .filter(|_| !app.exited)
        .and_then(|m| m.app(&app.key))
        .map(|a| a.freed_if_closed())
}

/// What ending only `p` frees in bytes, where [`process_ram`] shows it.
fn process_freed(memory: Option<&MemoryData>, p: &ProcessCpu) -> Option<u64> {
    memory
        .filter(|_| p.exit.is_none())
        .and_then(|m| m.process(instance(p)))
        .map(|p| p.freed_if_ended())
}

/// A figure of a row: its text and the amount behind it, which shades the
/// cell; `None` where there is no amount ("–").
struct Fig {
    text: String,
    amount: Option<f64>,
}

impl Fig {
    fn of(text: String, amount: f64) -> Self {
        Self {
            text,
            amount: Some(amount),
        }
    }

    fn unknown() -> Self {
        Self {
            text: UNKNOWN.into(),
            amount: None,
        }
    }
}

/// A row's figures; the optional columns' are `None` where the column is
/// not shown.
struct Figures {
    ram: Fig,
    cpu: Fig,
    network: Option<Fig>,
    io: Fig,
    gpu: Option<Fig>,
    npu: Option<Fig>,
    power: Option<Fig>,
}

/// Each column's colour, as in the design: a cell is shaded with it by its
/// share of the column's largest figure.
const RAM_COLOR: u32 = theme::SERIES[1];
const CPU_COLOR: u32 = theme::SERIES[0];
const NETWORK_COLOR: u32 = theme::SERIES[2];
const IO_COLOR: u32 = theme::SERIES[3];
const GPU_COLOR: u32 = theme::SERIES[4];
const NPU_COLOR: u32 = theme::SERIES[6];
const POWER_COLOR: u32 = theme::SERIES[5];

fn cells(row: RowCells, figures: Figures, scale: Option<&Totals>) -> RowCells {
    let Figures {
        ram,
        cpu,
        network,
        io,
        gpu,
        npu,
        power,
    } = figures;
    let max = |span: Option<Span>| span.map_or(0., |s| s.max);
    let s = scale.cloned().unwrap_or_default();
    row.child(super::amount_cell(
        ram.text,
        ram.amount,
        max(s.ram.map(|r| r.0)),
        RAM_COLOR,
    ))
    .child(super::amount_cell(
        cpu.text, cpu.amount, s.cpu.max, CPU_COLOR,
    ))
    .children(network.map(|f| super::amount_cell(f.text, f.amount, max(s.network), NETWORK_COLOR)))
    .child(super::amount_cell(io.text, io.amount, s.io.max, IO_COLOR))
    .children(gpu.map(|f| super::amount_cell(f.text, f.amount, max(s.gpu.map(|g| g.0)), GPU_COLOR)))
    .children(npu.map(|f| super::amount_cell(f.text, f.amount, max(s.npu), NPU_COLOR)))
    .children(power.map(|f| super::amount_cell(f.text, f.amount, max(s.power), POWER_COLOR)))
}

/// A link to `page`, for the selected application.
fn page_link(page: Page, cx: &mut Context<ApplicationsView>) -> impl IntoElement {
    div()
        .id(("page-link", page as usize))
        .text_color(gpui::rgb(theme::accent()))
        .cursor_pointer()
        .hover(|s| s.underline())
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ShowPage(page))))
        .child("Details")
}

/// One line of a detail panel's figures: what it is, its value, and the
/// page that says more about it.
#[derive(Debug, PartialEq)]
pub(super) struct Fact {
    pub label: &'static str,
    pub value: String,
    pub page: Page,
}

/// A detail panel's figures, a line each: the label, the value and a link
/// to its page. The table beside it has the same figures; here they serve
/// as the way to the pages, so they take little room.
pub(super) fn facts(facts: Vec<Fact>, cx: &mut Context<ApplicationsView>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .text_sm()
        .children(facts.into_iter().map(|f| {
            div()
                .flex()
                .items_center()
                .gap_4()
                .child(
                    div()
                        .flex_1()
                        .min_w(gpui::px(0.))
                        .truncate()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(f.label),
                )
                .child(
                    div()
                        .flex_none()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(f.value),
                )
                .child(div().flex_none().child(page_link(f.page, cx)))
        }))
}

/// The detail panel's lines for the last refresh: one for every page the
/// machine has, the value as in the table ("–" where it is not measured).
fn summary_facts(
    figures: Figures,
    cpu_label: &'static str,
    disk_measured: bool,
    present: super::Present,
) -> Vec<Fact> {
    let text = |f: Option<Fig>| f.map_or_else(|| UNKNOWN.to_string(), |f| f.text);
    let fact = |label, value, page| Fact { label, value, page };
    let mut facts = vec![
        fact("RAM freed if closed", figures.ram.text, Page::Memory),
        fact(cpu_label, figures.cpu.text, Page::Cpu),
        fact("Network", text(figures.network), Page::Network),
        fact(
            if disk_measured { "Disk" } else { "File I/O" },
            figures.io.text,
            Page::Disk,
        ),
    ];
    if present.gpu {
        facts.push(fact("GPU", text(figures.gpu), Page::Gpu));
    }
    if present.npu {
        facts.push(fact("NPU", text(figures.npu), Page::Npu));
    }
    facts.push(fact("Power", text(figures.power), Page::Power));
    facts
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let cpu = view.cpu.as_ref()?;
    let app = cpu.app(key)?;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::of(view, cpu);

    let mut processes: Vec<_> = app.processes.iter().map(|&i| &cpu.processes[i]).collect();
    processes.sort_by(|a, b| b.usage.total().total_cmp(&a.usage.total()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|p| {
            small_row(
                process_label(&(*p).into()),
                [
                    process_ram(memory, p, units),
                    units.cpu(p.usage.total()),
                    units.cpu(p.usage.kernel),
                ],
            )
        })
        .collect();
    // The same figures as the application's row in the table.
    let source = source(view)?;
    let ram = Fig {
        text: app_ram(memory, app, marks, units),
        amount: None,
    };
    let figures = figures_of(view, &source, units, ram, &app.usage, &app.processes);
    let lines = summary_facts(
        figures,
        units_label(view.values),
        source.disk.is_some(),
        view.present,
    );
    Some(
        crate::components::widgets::panel()
            .child(app_header(
                &app.name,
                app.kind,
                app.processes.len(),
                app.path.as_deref(),
                &app.services,
            ))
            .child(facts(lines, cx))
            .child(heading("Processes"))
            .child(small_header(
                "Process",
                ["RAM", units_label(view.values), "Kernel"],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(
                    "The kernel's own memory (pools, drivers, file cache) is in no \
                     process; see the RAM view.",
                ))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    /// The detail panel has a line for every page the machine has, with the
    /// table's figure, "–" where it is not measured, and the link to the page.
    #[test]
    fn the_detail_lines_link_every_page_with_the_tables_figures() {
        let figures = |network: Option<Fig>, power: Option<Fig>| Figures {
            ram: Fig::of("540 MB".into(), 0.),
            cpu: Fig::of("0.18".into(), 0.),
            network,
            io: Fig::of("12 KB/s".into(), 0.),
            gpu: Some(Fig::of("4.4%".into(), 0.)),
            npu: None,
            power,
        };
        let pages = |facts: &[Fact]| facts.iter().map(|f| f.page).collect::<Vec<_>>();
        let all = super::super::Present {
            gpu: true,
            npu: true,
            bluetooth: false,
            power: false,
        };
        let facts = summary_facts(
            figures(
                Some(Fig::of("1 Kbps".into(), 0.)),
                Some(Fig::of("855 mW".into(), 0.)),
            ),
            "CPU (cores)",
            true,
            all,
        );
        assert_eq!(
            pages(&facts),
            [
                Page::Memory,
                Page::Cpu,
                Page::Network,
                Page::Disk,
                Page::Gpu,
                Page::Npu,
                Page::Power
            ]
        );
        let values: Vec<_> = facts.iter().map(|f| (f.label, f.value.as_str())).collect();
        assert_eq!(
            values,
            [
                ("RAM freed if closed", "540 MB"),
                ("CPU (cores)", "0.18"),
                ("Network", "1 Kbps"),
                ("Disk", "12 KB/s"),
                ("GPU", "4.4%"),
                // No NPU reading yet.
                ("NPU", UNKNOWN),
                ("Power", "855 mW"),
            ]
        );
        // Unelevated, on a machine without GPU or NPU: file I/O, and the
        // pages without figures still linked.
        let neither = super::super::Present {
            gpu: false,
            npu: false,
            ..all
        };
        let facts = summary_facts(figures(None, None), "CPU", false, neither);
        assert_eq!(
            pages(&facts),
            [
                Page::Memory,
                Page::Cpu,
                Page::Network,
                Page::Disk,
                Page::Power
            ]
        );
        assert_eq!(facts[2].value, UNKNOWN);
        assert_eq!(facts[3].label, "File I/O");
        assert_eq!(facts[4].value, UNKNOWN);
    }

    /// A column's total adds every figure; its largest is what the cells are
    /// shaded against.
    #[test]
    fn a_span_totals_and_keeps_the_largest() {
        let mut span = Span::default();
        for amount in [2., 7., 0., 1.] {
            span.add(amount);
        }
        assert_eq!(
            span,
            Span {
                total: 10.,
                max: 7.
            }
        );
    }

    fn units(values: Values, usable_ram: Option<u64>) -> Units {
        Units {
            values,
            usable_ram,
            logical_processors: 8,
        }
    }

    #[test]
    fn exact_shows_bytes_and_cores_percent_shows_shares() {
        let exact = units(Values::Exact, Some(32 * GB));
        assert_eq!(exact.ram(4 * GB), format_bytes(4 * GB));
        // An eighth of 8 processors is one core.
        assert_eq!(exact.cpu(0.125), "1.00");
        assert_eq!(units_label(Values::Exact), "CPU (cores)");
        let percent = units(Values::Percent, Some(32 * GB));
        assert_eq!(percent.ram(4 * GB), "12.5%");
        assert_eq!(percent.cpu(0.115), "11.5%");
    }

    #[test]
    fn ram_stays_in_bytes_without_the_usable_ram() {
        assert_eq!(units(Values::Percent, None).ram(GB), format_bytes(GB));
    }

    #[test]
    fn optional_columns_only_where_measured() {
        let has =
            |columns: Vec<ColumnSpec>, column: Column| columns.iter().any(|c| c.column == column);
        let all = |traffic, npu| columns(Values::Exact, traffic, false, false, npu, false);
        assert!(!has(all(false, false), Column::Npu));
        assert!(has(all(false, true), Column::Npu));
        let gpu = |gpu| columns(Values::Exact, false, false, gpu, false, false);
        assert!(!has(gpu(false), Column::Gpu));
        assert!(has(gpu(true), Column::Gpu));
        assert!(!has(all(false, false), Column::Network));
        assert!(has(all(true, false), Column::Network));
        let power = |power| columns(Values::Exact, false, false, false, false, power);
        assert!(!has(power(false), Column::Power));
        assert!(has(power(true), Column::Power));
    }
}
