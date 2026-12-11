//! Summary page, "since clear": the applications seen during the period (exited
//! ones included), RAM freed if closed from the latest memory scan (RAM in use is
//! a state, not a use over time), CPU as the average over the period and,
//! elevated, the data received and sent since the clear.

use std::cmp::Ordering;

use gpui::{div, prelude::*, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu_period::{CpuPeriod, ProcessTotals};
use rwpi_data::model::disk::DiskPeriod;
use rwpi_data::model::gpu::GpuPeriod;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{NetworkPeriod, Traffic};
use rwpi_data::model::npu::NpuPeriod;
use rwpi_data::model::process_map::ProcessId;

use super::summary::{
    disk_column, page_link, ram_of_app, ram_of_process, Units, Values, COL_CPU, COL_DISK, COL_GPU,
    COL_NETWORK, COL_NPU, COL_RAM, UNKNOWN,
};
use super::{
    app_header, big_number, cell, exited_row, process_label, process_row, small_header, small_row,
    table_rows, AppIdentity, ApplicationsView, Column, ColumnSpec, MemoryData, Page,
    ProcessIdentity, Rows, Sort, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, muted},
    settings::Settings,
};

const AVERAGE_TOOLTIP: &str = "Average processor use since the clear, user mode and \
                               kernel together: processor time used, divided by the \
                               time measured.";
const DATA_TOOLTIP: &str = "Data received and sent since the clear, TCP and UDP, \
                            loopback included.";

/// The process instance a period row describes.
pub(super) fn instance(p: &ProcessTotals) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// The traffic of `processes` (indices into `period.processes`).
pub(super) fn traffic_of(
    period: &CpuPeriod,
    network: &NetworkPeriod,
    processes: &[usize],
) -> Traffic {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&period.processes[i]))
        .collect();
    network.sum(&ids)
}

fn total(t: Traffic) -> u64 {
    t.received + t.sent
}

struct Source<'a> {
    period: &'a CpuPeriod,
    memory: Option<&'a MemoryData>,
    /// Only where traffic is counted (elevated).
    network: Option<&'a NetworkPeriod>,
    /// Physical disk I/O (elevated); file I/O is used without it.
    disk: Option<&'a DiskPeriod>,
    /// GPU running time per engine, on a machine with a GPU.
    gpu: Option<&'a GpuPeriod>,
    /// NPU running time, on a machine with an NPU.
    npu: Option<&'a NpuPeriod>,
}

impl Source<'_> {
    fn app_freed(&self, i: usize) -> Option<u64> {
        let app = &self.period.apps[i];
        if app.ended() {
            return None;
        }
        Some(self.memory?.app(&app.key)?.freed_if_closed())
    }

    fn process_freed(&self, i: usize) -> Option<u64> {
        let p = &self.period.processes[i];
        if p.exit.is_some() {
            return None;
        }
        Some(self.memory?.process(instance(p))?.freed_if_ended())
    }

    fn io(&self, processes: &[usize]) -> u64 {
        io_bytes(self.period, self.disk, processes)
    }

    /// The busiest GPU engine's average share over the period; zero without a
    /// GPU.
    fn gpu_average(&self, processes: &[usize]) -> f64 {
        self.gpu.map_or(0., |g| {
            super::gpu_period::average(
                self.period,
                &super::gpu_period::busy_of(self.period, g, processes),
            )
        })
    }

    fn npu_busy(&self, processes: &[usize]) -> std::time::Duration {
        self.npu
            .map(|n| super::npu_period::busy_of(self.period, n, processes))
            .unwrap_or_default()
    }

    fn traffic(&self, processes: &[usize]) -> u64 {
        self.network
            .map_or(0, |n| total(traffic_of(self.period, n, processes)))
    }
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.period.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.period.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.period.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (x, y) = (&self.period.apps[a], &self.period.apps[b]);
        match column {
            Column::Processes => x.processes.len().cmp(&y.processes.len()),
            Column::Cpu => x.totals.time().total_cmp(&y.totals.time()),
            Column::Network => self.traffic(&x.processes).cmp(&self.traffic(&y.processes)),
            Column::Disk | Column::FileIo => self.io(&x.processes).cmp(&self.io(&y.processes)),
            Column::Gpu => self
                .gpu_average(&x.processes)
                .total_cmp(&self.gpu_average(&y.processes)),
            Column::Npu => self
                .npu_busy(&x.processes)
                .cmp(&self.npu_busy(&y.processes)),
            _ => self.app_freed(a).cmp(&self.app_freed(b)),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (x, y) = (&self.period.processes[a], &self.period.processes[b]);
        match column {
            Column::Cpu => x.totals.time().total_cmp(&y.totals.time()),
            Column::Network => self.traffic(&[a]).cmp(&self.traffic(&[b])),
            Column::Disk | Column::FileIo => self.io(&[a]).cmp(&self.io(&[b])),
            Column::Gpu => self.gpu_average(&[a]).total_cmp(&self.gpu_average(&[b])),
            Column::Npu => self.npu_busy(&[a]).cmp(&self.npu_busy(&[b])),
            _ => self.process_freed(a).cmp(&self.process_freed(b)),
        }
    }
}

/// The period's physical disk I/O, if it is counted.
fn disk(view: &ApplicationsView) -> Option<&DiskPeriod> {
    view.period_data.as_ref()?.disk.as_ref()
}

/// Bytes read and written by `processes` (indices into `period.processes`) over
/// the period: physical disk I/O where counted, else file I/O.
fn io_bytes(period: &CpuPeriod, disk: Option<&DiskPeriod>, processes: &[usize]) -> u64 {
    match disk {
        Some(d) => {
            let ids: Vec<ProcessId> = processes
                .iter()
                .map(|&i| instance(&period.processes[i]))
                .collect();
            d.sum(&ids).total()
        }
        None => processes
            .iter()
            .map(|&i| {
                let t = &period.processes[i].totals;
                (t.read_bytes + t.write_bytes).round() as u64
            })
            .sum(),
    }
}

/// The period's GPU running time, on a machine with a GPU.
fn gpu(view: &ApplicationsView) -> Option<&GpuPeriod> {
    view.period_data.as_ref()?.gpu.as_ref()
}

/// The period's NPU running time, on a machine with an NPU.
fn npu(view: &ApplicationsView) -> Option<&NpuPeriod> {
    view.period_data.as_ref()?.npu.as_ref()
}

/// The period's traffic, if it is counted.
fn network(view: &ApplicationsView) -> Option<&NetworkPeriod> {
    view.period_data.as_ref()?.network.as_ref()
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let source = Source {
        period: &view.period_data.as_ref()?.cpu,
        memory: view.memory.as_ref(),
        network: network(view),
        disk: disk(view),
        gpu: gpu(view),
        npu: npu(view),
    };
    Some(table_rows(
        &source,
        view.filter,
        sort,
        &view.expanded,
        selected,
    ))
}

/// Header of the average CPU: in cores the unit is named once.
fn average_label(view: &ApplicationsView) -> &'static str {
    match view.values {
        Values::Percent => "Avg CPU",
        Values::Exact => "Avg CPU (cores)",
    }
}

pub(super) fn columns(view: &ApplicationsView) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Freed, "RAM", COL_RAM).tip(super::memory::FREED_TOOLTIP),
        col(Column::Cpu, average_label(view), COL_CPU).tip(AVERAGE_TOOLTIP),
    ];
    if network(view).is_some() {
        columns.push(col(Column::Network, "Data", COL_NETWORK).tip(DATA_TOOLTIP));
    }
    columns.push(disk_column(disk(view).is_some(), COL_DISK));
    if gpu(view).is_some() {
        columns.push(col(Column::Gpu, "Avg GPU", COL_GPU).tip(super::gpu_period::AVERAGE_TOOLTIP));
    }
    if npu(view).is_some() {
        columns.push(col(Column::Npu, "Avg NPU", COL_NPU).tip(super::npu_period::AVERAGE_TOOLTIP));
    }
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    lines.extend(super::period::lines(view, network(view).is_some()));
    lines.push(muted(format!(
        "RAM: freed if closed, from the latest scan (\"{UNKNOWN}\": exited, or started \
         since the scan). CPU: the average over the period.{}",
        if network(view).is_some() {
            " Data: received and sent since the clear."
        } else {
            ""
        }
    )));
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

fn cells(
    row: Stateful<Div>,
    ram: String,
    cpu: String,
    data: Option<String>,
    io: String,
    gpu: Option<String>,
    npu: Option<String>,
) -> Stateful<Div> {
    row.child(cell(COL_RAM, ram).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_CPU, cpu).font_weight(FontWeight::SEMIBOLD))
        .children(data.map(|d| cell(COL_NETWORK, d).font_weight(FontWeight::SEMIBOLD)))
        .child(cell(COL_DISK, io).font_weight(FontWeight::SEMIBOLD))
        .children(gpu.map(|g| cell(COL_GPU, g).font_weight(FontWeight::SEMIBOLD)))
        .children(npu.map(|n| cell(COL_NPU, n).font_weight(FontWeight::SEMIBOLD)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let period = &view.period_data.as_ref()?.cpu;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::with(view, period.logical_processors);
    let average_gpu = |processes: &[usize]| {
        gpu(view).map(|g| {
            let busy = super::gpu_period::busy_of(period, g, processes);
            format_share(super::gpu_period::average(period, &busy))
        })
    };
    let average_npu = |processes: &[usize]| {
        npu(view).map(|n| {
            let busy = super::npu_period::busy_of(period, n, processes);
            format_share(n.share(busy, period.measured))
        })
    };
    let data = |processes: &[usize]| {
        network(view).map(|n| format_bytes(total(traffic_of(period, n, processes))))
    };
    Some(match row {
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            cells(
                view.app_row(i, a.into(), cx),
                ram_of_app(memory, &a.key, a.ended(), marks, units),
                units.cpu(period.share(a.totals.time())),
                data(&a.processes),
                format_bytes(io_bytes(period, disk(view), &a.processes)),
                average_gpu(&a.processes),
                average_npu(&a.processes),
            )
            .into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            cells(
                row,
                ram_of_process(memory, instance(p), p.exit.is_some(), units),
                units.cpu(period.share(p.totals.time())),
                data(&[process]),
                format_bytes(io_bytes(period, disk(view), &[process])),
                average_gpu(&[process]),
                average_npu(&[process]),
            )
            .into_any_element()
        }
        TableRow::Exited { app } => {
            let a = period.apps.get(app)?;
            let exited: Vec<usize> = a
                .processes
                .iter()
                .copied()
                .filter(|&p| period.processes[p].exit.is_some())
                .collect();
            let images: Vec<&str> = exited
                .iter()
                .map(|&p| period.processes[p].name.as_str())
                .collect();
            let time: f64 = exited
                .iter()
                .map(|&p| period.processes[p].totals.time())
                .sum();
            cells(
                exited_row(i, &images),
                UNKNOWN.into(),
                units.cpu(period.share(time)),
                data(&exited),
                format_bytes(io_bytes(period, disk(view), &exited)),
                average_gpu(&exited),
                average_npu(&exited),
            )
            .into_any_element()
        }
    })
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let period = &view.period_data.as_ref()?.cpu;
    let app = period.app(key)?;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::with(view, period.logical_processors);
    let network = network(view);

    let mut processes: Vec<(usize, &ProcessTotals)> = app
        .processes
        .iter()
        .map(|&i| (i, &period.processes[i]))
        .collect();
    processes.sort_by(|a, b| b.1.totals.time().total_cmp(&a.1.totals.time()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|&(i, p)| {
            small_row(
                process_label(&p.into()),
                [
                    ram_of_process(memory, instance(p), p.exit.is_some(), units),
                    units.cpu(period.share(p.totals.time())),
                    network.map_or_else(
                        || format_share(period.share(p.totals.kernel)),
                        |n| format_bytes(total(traffic_of(period, n, &[i]))),
                    ),
                ],
            )
        })
        .collect();
    Some(
        crate::components::widgets::panel()
            .child(app_header(
                &app.name,
                app.kind,
                app.processes.len(),
                app.path.as_deref(),
                &app.services,
            ))
            .child(
                div()
                    .flex()
                    .gap_8()
                    .child(big_number(
                        "RAM freed if closed",
                        ram_of_app(memory, &app.key, app.ended(), marks, units),
                    ))
                    .child(big_number(
                        "Avg CPU",
                        units.cpu_with_unit(period.share(app.totals.time())),
                    ))
                    .children(network.map(|n| {
                        big_number(
                            "Data",
                            format_bytes(total(traffic_of(period, n, &app.processes))),
                        )
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_6()
                    .gap_y_1()
                    .child(page_link("Memory details", Page::Memory, cx))
                    .child(page_link("CPU and kernel time", Page::Cpu, cx))
                    .child(page_link("Network", Page::Network, cx))
                    .child(page_link("Disk", Page::Disk, cx))
                    .when(view.present.gpu, |d| {
                        d.child(page_link("GPU", Page::Gpu, cx))
                    })
                    .when(view.present.npu, |d| {
                        d.child(page_link("NPU", Page::Npu, cx))
                    }),
            )
            .child(heading("Processes"))
            .child(small_header(
                "Process",
                [
                    "RAM",
                    average_label(view),
                    if network.is_some() {
                        "Data"
                    } else {
                        "Avg kernel"
                    },
                ],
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
