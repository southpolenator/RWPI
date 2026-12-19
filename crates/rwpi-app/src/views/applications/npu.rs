//! NPU page: how much of the NPUs' time each application's work took since the
//! refresh before, and the NPU memory it holds. From the graphics kernel's
//! running time per process and engine (PDH's GPU counters, narrowed to the
//! NPUs), for every process, unelevated.

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{prelude::*, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::npu::{format_busy, AppsNpu, NpuProcess};
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, big_number, big_numbers, cell, exited_row, process_label, small_header, small_row,
    AppIdentity, ApplicationsView, Column, ColumnSpec, ProcessIdentity, RowCells, Rows, TableRow,
    TableSource, DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, kv, muted};

pub(super) const COL_NPU: f32 = 88.;
const COL_MEMORY: f32 = 104.;

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// NPU use of `processes` (indices into `cpu.processes`).
pub(super) fn npu_of(cpu: &AppsCpu, npu: &AppsNpu, processes: &[usize]) -> NpuProcess {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&cpu.processes[i]))
        .collect();
    npu.sum(&ids)
}

fn compare(a: NpuProcess, b: NpuProcess, column: Column) -> Ordering {
    match column {
        Column::DeviceMemory => a.memory.cmp(&b.memory),
        _ => a.busy.cmp(&b.busy).then(a.memory.cmp(&b.memory)),
    }
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    apps: Vec<NpuProcess>,
    processes: Vec<NpuProcess>,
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
            column => compare(self.apps[a], self.apps[b], column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(self.processes[a], self.processes[b], column)
    }
}

/// The CPU sample and the NPU use resolved by it.
fn data(view: &ApplicationsView) -> Option<(&AppsCpu, &AppsNpu)> {
    Some((view.cpu.as_deref()?, view.npu.as_deref()?))
}

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let (cpu, npu) = data(view)?;
    let source = Source {
        cpu,
        apps: cpu
            .apps
            .iter()
            .map(|a| npu_of(cpu, npu, &a.processes))
            .collect(),
        processes: (0..cpu.processes.len())
            .map(|i| npu_of(cpu, npu, &[i]))
            .collect(),
    };
    Some(view.table_rows(&source))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Npu, "NPU", COL_NPU).tip(tr::npu_tip()),
        col(Column::DeviceMemory, tr::npu_memory(), COL_MEMORY).tip(tr::npu_memory_tip()),
    ]
}

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some((_, npu)) = data(view) else {
        return lines;
    };
    let total = npu.total();
    let holding = npu.processes.values().filter(|p| p.memory > 0).count();
    let mut line = tr::npu_status(
        holding,
        format_period(npu.interval),
        format_share(npu.share(total.busy)),
        format_busy(total.busy),
        format_bytes(total.memory),
    );
    if !npu.unattributed.busy.is_zero() {
        line.push_str(&tr::npu_unseen(format_busy(npu.unattributed.busy)));
    }
    let short = tr::npu_busy_of_memory(
        format_share(npu.share(total.busy)),
        format_bytes(total.memory),
    );
    lines.push(Note::info(line, short));
    lines
}

fn cells(row: RowCells, npu: &AppsNpu, u: NpuProcess) -> RowCells {
    row.child(cell(format_share(npu.share(u.busy))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(format_bytes(u.memory)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (cpu, npu) = data(view)?;
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&cpu.apps);
            cells(row, npu, npu_of(cpu, npu, &ids))
        }
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            cells(
                view.app_row(i, a.into(), cx),
                npu,
                npu_of(cpu, npu, &a.processes),
            )
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = view.process_row(i, p.into(), cpu.apps.get(app)?.into());
            cells(row, npu, npu_of(cpu, npu, &[process]))
        }
        TableRow::Exited { app } => {
            let (images, _) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            let exited: Vec<usize> = cpu.apps[app]
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            cells(exited_row(i, &images), npu, npu_of(cpu, npu, &exited))
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (cpu, npu) = data(view)?;
    let app = cpu.app(key)?;
    let u = npu_of(cpu, npu, &app.processes);
    let mut processes: Vec<(&ProcessCpu, NpuProcess)> = app
        .processes
        .iter()
        .map(|&i| (&cpu.processes[i], npu_of(cpu, npu, &[i])))
        .collect();
    processes.sort_by(|a, b| compare(b.1, a.1, Column::Npu));
    let uses_npu = processes
        .iter()
        .any(|(p, _)| npu.processes.contains_key(&instance(p)));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, u)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_share(npu.share(u.busy)),
                    format_bytes(u.memory),
                    format_busy(u.busy),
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
                big_numbers()
                    .child(big_number("NPU", format_share(npu.share(u.busy))))
                    .child(big_number(tr::npu_memory(), format_bytes(u.memory))),
            )
            .child(kv(
                tr::npu_time(),
                tr::npu_interval(format_busy(u.busy), format_period(npu.interval)),
            ))
            .when(!uses_npu, |d| d.child(muted(tr::npu_inactive())))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                ["NPU", tr::memory(), tr::npu_time()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            }),
    )
}
