//! NPU page: how much of the NPUs' time each application's work took since the
//! refresh before, and the NPU memory it holds. From the graphics kernel's
//! running time per process and engine (PDH's GPU counters, narrowed to the
//! NPUs), for every process, unelevated.

use std::cmp::Ordering;

use gpui::{div, prelude::*, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::npu::{format_busy, AppsNpu, NpuProcess};
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, big_number, cell, exited_row, process_label, process_row, small_header, small_row,
    table_rows, AppIdentity, ApplicationsView, Column, ColumnSpec, ProcessIdentity, RowCells, Rows,
    Sort, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, kv, muted};

pub(super) const COL_NPU: f32 = 88.;
const COL_MEMORY: f32 = 104.;

pub(super) const NPU_TOOLTIP: &str = "Share of the NPU's time its engines ran the \
                                      application's work over the last update, \
                                      averaged over the engines, as Task Manager \
                                      shows it.";
const MEMORY_TOOLTIP: &str = "NPU memory the application's processes hold: system \
                              memory shared with the NPU, and the NPU's own if it has \
                              any.";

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

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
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
    Some(table_rows(
        &source,
        view.filter,
        &view.query,
        sort,
        &view.expanded,
        selected,
    ))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Npu, "NPU", COL_NPU).tip(NPU_TOOLTIP),
        col(Column::DeviceMemory, "NPU memory", COL_MEMORY).tip(MEMORY_TOOLTIP),
    ]
}

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some((_, npu)) = data(view) else {
        return lines;
    };
    let total = npu.total();
    let holding = npu.processes.values().filter(|p| p.memory > 0).count();
    let mut line = format!(
        "NPU over the {} since the refresh before: busy {} of the time ({} of engine \
         time). {holding} processes hold NPU memory, {} in all.",
        format_period(npu.interval),
        format_share(npu.share(total.busy)),
        format_busy(total.busy),
        format_bytes(total.memory),
    );
    if !npu.unattributed.busy.is_zero() {
        line.push_str(&format!(
            " {} ran for processes that started and exited unseen.",
            format_busy(npu.unattributed.busy)
        ));
    }
    let short = format!(
        "NPU busy {}, {} of memory",
        format_share(npu.share(total.busy)),
        format_bytes(total.memory)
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
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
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
                div()
                    .flex()
                    .gap_8()
                    .child(big_number("NPU", format_share(npu.share(u.busy))))
                    .child(big_number("NPU memory", format_bytes(u.memory))),
            )
            .child(kv(
                "NPU time",
                format!(
                    "{} over the {} since the refresh before",
                    format_busy(u.busy),
                    format_period(npu.interval)
                ),
            ))
            .when(!uses_npu, |d| {
                d.child(muted(
                    "No process of this application has an NPU open: Windows counts NPU \
                     use only for processes that opened one.",
                ))
            })
            .child(heading("Processes"))
            .child(small_header("Process", ["NPU", "Memory", "NPU time"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            }),
    )
}
