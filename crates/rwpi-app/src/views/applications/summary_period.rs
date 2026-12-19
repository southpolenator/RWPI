//! Summary page, "since clear": the applications seen during the period (exited
//! ones included), RAM freed if closed from the latest memory scan (RAM in use is
//! a state, not a use over time), CPU as the average over the period and,
//! elevated, the data received and sent since the clear.

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{prelude::*, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::attribution::SharedMode;
use rwpi_data::model::cpu_period::{CpuPeriod, ProcessTotals};
use rwpi_data::model::disk::DiskPeriod;
use rwpi_data::model::gpu::GpuPeriod;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{NetworkPeriod, Traffic};
use rwpi_data::model::npu::NpuPeriod;
use rwpi_data::model::process_map::ProcessId;

use super::summary::{
    disk_column, facts, ram_of_app, ram_of_process, Fact, Units, Values, COL_CPU, COL_DISK,
    COL_GPU, COL_NETWORK, COL_NPU, COL_RAM, UNKNOWN,
};
use super::Note;
use super::{
    app_header, cell, exited_row, process_label, small_header, small_row, AppIdentity,
    ApplicationsView, Column, ColumnSpec, MemoryData, Page, ProcessIdentity, RowCells, Rows,
    TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, muted},
    settings::Settings,
};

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
        self.network.map_or(0, |n| {
            traffic_of(self.period, n, processes).external_bytes()
        })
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let source = Source {
        period: &view.period_data.as_ref()?.cpu,
        memory: view.memory.as_ref(),
        network: network(view),
        disk: disk(view),
        gpu: gpu(view),
        npu: npu(view),
    };
    Some(view.table_rows(&source))
}

/// Header of the average CPU: in cores the unit is named once.
fn average_label(view: &ApplicationsView) -> &'static str {
    match view.values {
        Values::Percent => tr::avg_cpu(),
        Values::Exact => tr::avg_cpu_cores(),
    }
}

pub(super) fn columns(view: &ApplicationsView) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Freed, "RAM", COL_RAM).tip(tr::freed_tip()),
        col(Column::Cpu, average_label(view), COL_CPU).tip(tr::summary_cpu_average_tip()),
    ];
    if network(view).is_some() {
        columns.push(col(Column::Network, tr::data(), COL_NETWORK).tip(tr::period_traffic_tip()));
    }
    columns.push(disk_column(disk(view).is_some(), COL_DISK));
    if gpu(view).is_some() {
        columns.push(col(Column::Gpu, tr::avg_gpu(), COL_GPU).tip(tr::gpu_average_tip()));
    }
    if npu(view).is_some() {
        columns.push(col(Column::Npu, tr::avg_npu(), COL_NPU).tip(tr::npu_average_tip()));
    }
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    lines.extend(super::period::lines(view, network(view).is_some()));
    lines.push(Note::info(
        tr::period_ram_note(
            UNKNOWN,
            if network(view).is_some() {
                tr::period_data_note()
            } else {
                ""
            },
        ),
        tr::cpu_averaged_over_the_period(),
    ));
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
    row: RowCells,
    ram: String,
    cpu: String,
    data: Option<String>,
    io: String,
    gpu: Option<String>,
    npu: Option<String>,
) -> RowCells {
    row.child(cell(ram).font_weight(FontWeight::SEMIBOLD))
        .child(cell(cpu).font_weight(FontWeight::SEMIBOLD))
        .children(data.map(|d| cell(d).font_weight(FontWeight::SEMIBOLD)))
        .child(cell(io).font_weight(FontWeight::SEMIBOLD))
        .children(gpu.map(|g| cell(g).font_weight(FontWeight::SEMIBOLD)))
        .children(npu.map(|n| cell(n).font_weight(FontWeight::SEMIBOLD)))
}

/// Match the latest scan just as the individual RAM cells do. A process
/// which has exited can still contribute CPU time but holds no RAM.
fn fair_ram(period: &CpuPeriod, memory: &MemoryData, rows: &[TableRow], flat: bool) -> u64 {
    super::contributors(&period.apps, rows, flat)
        .filter_map(|(app, ids)| {
            if let Some(app) = app {
                let a = memory.app(&app.key).filter(|_| !app.ended())?;
                Some(a.total(SharedMode::Fair))
            } else {
                let p = &period.processes[ids[0]];
                let current = memory.process(instance(p)).filter(|_| p.exit.is_none())?;
                Some(current.usage.total(SharedMode::Fair))
            }
        })
        .sum()
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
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
        network(view).map(|n| format_bytes(traffic_of(period, n, processes).external_bytes()))
    };
    Some(match row {
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&period.apps);
            let time = ids.iter().map(|&i| period.processes[i].totals.time()).sum();
            let ram = memory.map(|m| fair_ram(period, m, &view.rows, view.processes));
            row.child(super::summary::total_ram(ram, units))
                .child(super::total_cell(units.cpu(period.share(time))))
                .children(data(&ids).map(super::total_cell))
                .child(super::total_cell(format_bytes(io_bytes(
                    period,
                    disk(view),
                    &ids,
                ))))
                .children(average_gpu(&ids).map(super::total_cell))
                .children(average_npu(&ids).map(super::total_cell))
        }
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
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = view.process_row(i, p.into(), period.apps.get(app)?.into());
            cells(
                row,
                ram_of_process(memory, instance(p), p.exit.is_some(), units),
                units.cpu(period.share(p.totals.time())),
                data(&[process]),
                format_bytes(io_bytes(period, disk(view), &[process])),
                average_gpu(&[process]),
                average_npu(&[process]),
            )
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
                        |n| format_bytes(traffic_of(period, n, &[i]).external_bytes()),
                    ),
                ],
            )
        })
        .collect();
    // The same figures as the application's row in the table; power has no
    // figure over a period (each estimate covers the minute before it).
    let fact = |label, value, page| Fact { label, value, page };
    let mut lines = vec![
        fact(
            tr::ram_freed_if_closed(),
            ram_of_app(memory, &app.key, app.ended(), marks, units),
            Page::Memory,
        ),
        fact(
            average_label(view),
            units.cpu(period.share(app.totals.time())),
            Page::Cpu,
        ),
        fact(
            tr::data(),
            network.map_or_else(
                || UNKNOWN.to_string(),
                |n| format_bytes(traffic_of(period, n, &app.processes).external_bytes()),
            ),
            Page::Network,
        ),
        fact(
            if disk(view).is_some() {
                tr::disk()
            } else {
                tr::file_i_o()
            },
            format_bytes(io_bytes(period, disk(view), &app.processes)),
            Page::Disk,
        ),
    ];
    if view.present.gpu {
        let value = gpu(view).map_or_else(
            || UNKNOWN.to_string(),
            |g| {
                let busy = super::gpu_period::busy_of(period, g, &app.processes);
                format_share(super::gpu_period::average(period, &busy))
            },
        );
        lines.push(fact(tr::avg_gpu(), value, Page::Gpu));
    }
    if view.present.npu {
        let value = npu(view).map_or_else(
            || UNKNOWN.to_string(),
            |n| {
                let busy = super::npu_period::busy_of(period, n, &app.processes);
                format_share(n.share(busy, period.measured))
            },
        );
        lines.push(fact(tr::avg_npu(), value, Page::Npu));
    }
    lines.push(fact(tr::power(), UNKNOWN.to_string(), Page::Power));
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
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [
                    "RAM",
                    average_label(view),
                    if network.is_some() {
                        tr::data()
                    } else {
                        tr::avg_kernel()
                    },
                ],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(tr::kernel_memory_note()))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::attribution::{Attribution, ProcessAttribution};

    #[test]
    fn period_summary_excludes_loopback_from_exited_processes() {
        let process = ProcessTotals {
            pid: 10,
            exit: Some(Default::default()),
            ..Default::default()
        };
        let traffic = Traffic {
            received: 100,
            sent: 200,
            loopback_received: 100,
            loopback_sent: 150,
        };
        let network = NetworkPeriod {
            processes: [(instance(&process), traffic)].into(),
            ..Default::default()
        };
        let period = CpuPeriod {
            processes: vec![process],
            ..Default::default()
        };
        let source = Source {
            period: &period,
            network: Some(&network),
            memory: None,
            disk: None,
            gpu: None,
            npu: None,
        };
        assert_eq!(source.traffic(&[0]), 50);
        assert_eq!(traffic_of(&period, &network, &[0]), traffic);
    }

    #[test]
    fn period_ram_skips_exits_and_reused_pids() {
        let mut period = CpuPeriod {
            processes: vec![ProcessTotals::default(); 3],
            ..Default::default()
        };
        period.processes[0].pid = 10;
        period.processes[1].pid = 10;
        period.processes[1].create_time = 2;
        period.processes[2].pid = 20;
        period.processes[2].exit = Some(Default::default());
        let mut p = ProcessAttribution {
            pid: 10,
            ..Default::default()
        };
        p.usage.shared_with_other_apps.fair = 2048;
        p.usage.shared_with_other_apps.full = 4096;
        let memory = MemoryData::new(
            Attribution {
                processes: vec![p.clone(), ProcessAttribution { pid: 20, ..p }],
                ..Default::default()
            }
            .into(),
        );
        let rows = [0, 1, 2].map(|process| TableRow::Process { app: 0, process });
        assert_eq!(fair_ram(&period, &memory, &rows, true), 2048);
        assert_eq!(fair_ram(&period, &memory, &rows[1..], true), 0);
    }
}
