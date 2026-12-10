//! GPU page: how much of the GPU each application used since the refresh before,
//! as its busiest engine's share of the time (Task Manager's per-process GPU
//! figure), which engine that was, what kinds of engines its work ran on, and the
//! GPU memory it holds. From the graphics kernel's running time per process and
//! engine (PDH's GPU counters), for every process, unelevated.
//!
//! GPU memory per process overlaps across processes: Windows counts a surface
//! shared between processes (a window's contents, for one) in each of them. It is
//! shown as Windows reports it, never added into totals.

use std::cmp::Ordering;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_core::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_core::cpu_period::format_period;
use rwpi_core::gpu::{AppsGpu, EngineKind, GpuProcess};
use rwpi_core::memory::format_bytes;
use rwpi_core::process_map::ProcessId;

use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row, legend,
    process_label, process_row, small_header, small_row, table_rows, AppIdentity, ApplicationsView,
    Column, ColumnSpec, Part, ProcessIdentity, Rows, Sort, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, kv, muted},
    theme,
};

pub(super) const COL_GPU: f32 = 80.;
const COL_ENGINE: f32 = 120.;
const COL_MEMORY: f32 = 96.;

pub(super) const GPU_TOOLTIP: &str = "The busiest GPU engine's share of the time the \
                                      application's work ran on it over the last update, \
                                      as Task Manager shows GPU use per process.";
const MEMORY_TOOLTIP: &str = "GPU memory the application's processes hold, as Windows \
                              reports it per process: a surface shared between \
                              processes (a window's contents, for one) counts in each, \
                              so these overlap and do not add up.";

/// Kinds of GPU work the usage bars show, with their colours.
const GROUPS: [(&str, u32); 5] = [
    ("3D", theme::SERIES[0]),
    ("Video", theme::SERIES[2]),
    ("Copy", theme::SERIES[3]),
    ("Compute", theme::SERIES[6]),
    ("Other", theme::SERIES[4]),
];

/// The bar group of an engine (index into [`GROUPS`]).
fn group((name, kind): &(String, EngineKind)) -> usize {
    match kind {
        EngineKind::ThreeD => 0,
        EngineKind::VideoDecode | EngineKind::VideoEncode | EngineKind::VideoProcessing => 1,
        EngineKind::Copy => 2,
        _ if name.ends_with("Compute") => 3,
        _ => 4,
    }
}

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// GPU use of `processes` (indices into `cpu.processes`).
pub(super) fn gpu_of(cpu: &AppsCpu, gpu: &AppsGpu, processes: &[usize]) -> GpuProcess {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&cpu.processes[i]))
        .collect();
    gpu.sum(&ids)
}

/// The busiest engine's share (0–1) of `u` over the interval; 0 when idle.
pub(super) fn share(gpu: &AppsGpu, u: &GpuProcess) -> f64 {
    gpu.busiest(u).map_or(0., |(_, share)| share)
}

fn compare(gpu: &AppsGpu, a: &GpuProcess, b: &GpuProcess, column: Column) -> Ordering {
    match column {
        Column::GpuDedicated => a.dedicated.cmp(&b.dedicated),
        Column::GpuShared => a.shared.cmp(&b.shared),
        _ => share(gpu, a)
            .total_cmp(&share(gpu, b))
            .then(a.shared.cmp(&b.shared)),
    }
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    gpu: &'a AppsGpu,
    apps: Vec<GpuProcess>,
    processes: Vec<GpuProcess>,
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
            column => compare(self.gpu, &self.apps[a], &self.apps[b], column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(self.gpu, &self.processes[a], &self.processes[b], column)
    }
}

/// The CPU sample and the GPU use resolved by it.
fn data(view: &ApplicationsView) -> Option<(&AppsCpu, &AppsGpu)> {
    Some((view.cpu.as_deref()?, view.gpu.as_deref()?))
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (cpu, gpu) = data(view)?;
    let source = Source {
        cpu,
        gpu,
        apps: cpu
            .apps
            .iter()
            .map(|a| gpu_of(cpu, gpu, &a.processes))
            .collect(),
        processes: (0..cpu.processes.len())
            .map(|i| gpu_of(cpu, gpu, &[i]))
            .collect(),
    };
    Some(table_rows(
        &source,
        view.filter,
        sort,
        &view.expanded,
        selected,
    ))
}

/// The columns; dedicated memory only with a discrete GPU (an integrated one's is
/// always empty).
pub(super) fn columns(discrete: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Gpu, "GPU", COL_GPU).tip(GPU_TOOLTIP),
        col(Column::GpuEngine, "Engine", COL_ENGINE),
    ];
    if discrete {
        columns.push(col(Column::GpuDedicated, "Dedicated", COL_MEMORY).tip(MEMORY_TOOLTIP));
    }
    columns.push(col(Column::GpuShared, "Shared", COL_MEMORY).tip(MEMORY_TOOLTIP));
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    let Some((_, gpu)) = data(view) else {
        return lines;
    };
    lines.push(muted(format!(
        "GPU: each application's busiest engine over the {} since the refresh before, \
         as Task Manager shows it; the bar shows on which kinds of engines its work ran. \
         GPU memory is as Windows reports it per process: memory shared between \
         processes counts in each.",
        format_period(gpu.interval),
    )));
    lines.push(legend(&GROUPS));
    lines
}

/// The usage bar's parts: running time per kind of engine.
fn parts(view: &ApplicationsView, u: &GpuProcess) -> Vec<Part> {
    let mut amounts = [0f64; GROUPS.len()];
    for (busy, engine) in u.busy.iter().zip(&view.gpu_engines) {
        amounts[group(engine)] += busy.as_secs_f64();
    }
    GROUPS
        .iter()
        .zip(amounts)
        .map(|(&(_, color), amount)| Part { color, amount })
        .collect()
}

/// The busiest engine's name; empty when idle.
fn engine_name(view: &ApplicationsView, gpu: &AppsGpu, u: &GpuProcess) -> String {
    gpu.busiest(u)
        .and_then(|(i, _)| view.gpu_engines.get(i))
        .map_or_else(String::new, |(name, _)| name.clone())
}

fn cells(
    view: &ApplicationsView,
    row: Stateful<Div>,
    gpu: &AppsGpu,
    u: &GpuProcess,
    height: f32,
) -> Stateful<Div> {
    row.child(cell(COL_GPU, format_share(share(gpu, u))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_ENGINE, engine_name(view, gpu, u)))
        .when(view.discrete_gpu, |row| {
            row.child(cell(COL_MEMORY, format_bytes(u.dedicated)))
        })
        .child(cell(COL_MEMORY, format_bytes(u.shared)))
        .child(bar_cell(composition_bar(&parts(view, u), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let (cpu, gpu) = data(view)?;
    Some(match row {
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            let u = gpu_of(cpu, gpu, &a.processes);
            cells(view, view.app_row(i, a.into(), cx), gpu, &u, 8.).into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            cells(view, row, gpu, &gpu_of(cpu, gpu, &[process]), 6.).into_any_element()
        }
        TableRow::Exited { app } => {
            let (images, _) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            let exited: Vec<usize> = cpu.apps[app]
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            let u = gpu_of(cpu, gpu, &exited);
            cells(view, exited_row(i, &images), gpu, &u, 6.).into_any_element()
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (cpu, gpu) = data(view)?;
    let app = cpu.app(key)?;
    let u = gpu_of(cpu, gpu, &app.processes);
    let seconds = gpu.interval.as_secs_f64().max(f64::EPSILON);
    // Each engine the application's work ran on, busiest first.
    let mut engines: Vec<(usize, f64)> = u
        .busy
        .iter()
        .enumerate()
        .filter(|(_, t)| !t.is_zero())
        .map(|(i, t)| (i, (t.as_secs_f64() / seconds).min(1.)))
        .collect();
    engines.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut processes: Vec<(&ProcessCpu, GpuProcess)> = app
        .processes
        .iter()
        .map(|&i| (&cpu.processes[i], gpu_of(cpu, gpu, &[i])))
        .collect();
    processes.sort_by(|a, b| compare(gpu, &b.1, &a.1, Column::Gpu));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, u)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_share(share(gpu, u)),
                    engine_name(view, gpu, u),
                    format_bytes(u.shared),
                ],
            )
        })
        .collect();
    let kinds: Vec<(&'static str, Part, String)> = GROUPS
        .iter()
        .zip(parts(view, &u))
        .filter(|(_, part)| part.amount > 0.)
        .map(|(&(label, _), part)| {
            let share = part.amount / seconds;
            (label, part, format_share(share))
        })
        .collect();
    let total: f64 = kinds.iter().map(|(_, p, _)| p.amount).sum();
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
                    .child(big_number("GPU", format_share(share(gpu, &u))))
                    .child(big_number("Busiest engine", {
                        let name = engine_name(view, gpu, &u);
                        if name.is_empty() {
                            "–".into()
                        } else {
                            name
                        }
                    })),
            )
            .child(heading("Engines"))
            .children(engines.iter().map(|&(i, share)| {
                let name = view
                    .gpu_engines
                    .get(i)
                    .map_or_else(|| format!("Engine {i}"), |(n, _)| n.clone());
                small_row(name, [format_share(share), String::new(), String::new()])
            }))
            .when(engines.is_empty(), |d| {
                d.child(muted("Its work did not run on the GPU in this interval."))
            })
            .when(!kinds.is_empty(), |d| {
                d.child(heading("By kind of work"))
                    .child(breakdown_detail(&kinds, total))
            })
            .child(kv(
                "GPU memory",
                if view.discrete_gpu {
                    format!(
                        "{} dedicated, {} shared",
                        format_bytes(u.dedicated),
                        format_bytes(u.shared)
                    )
                } else {
                    format!("{} shared", format_bytes(u.shared))
                },
            ))
            .child(muted(
                "GPU memory as Windows reports it for the application's processes; \
                 memory shared with other processes (window contents, for one) counts \
                 in each of them.",
            ))
            .child(heading("Processes"))
            .child(small_header("Process", ["GPU", "Engine", "Shared"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedicated_memory_is_listed_only_with_a_discrete_gpu() {
        let has = |discrete| {
            columns(discrete)
                .iter()
                .any(|c| c.column == Column::GpuDedicated)
        };
        assert!(!has(false) && has(true));
    }

    #[test]
    fn groups_engines_into_kinds_of_work() {
        let e = |name: &str, kind| (name.to_string(), kind);
        assert_eq!(group(&e("3D", EngineKind::ThreeD)), 0);
        assert_eq!(group(&e("Video decode", EngineKind::VideoDecode)), 1);
        assert_eq!(group(&e("Copy 2", EngineKind::Copy)), 2);
        assert_eq!(group(&e("Compute", EngineKind::Other)), 3);
        assert_eq!(group(&e("GPU 1 · Compute", EngineKind::Other)), 3);
        assert_eq!(group(&e("Engine 8", EngineKind::Other)), 4);
    }
}
