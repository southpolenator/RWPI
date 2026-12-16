//! GPU page: how much of the GPU each application used since the refresh before,
//! as its busiest engine's share of the time (Task Manager's per-process GPU
//! figure), which engine that was, what kinds of engines its work ran on, and the
//! GPU memory it holds. From the graphics kernel's running time per process and
//! engine (PDH's GPU counters), for every process, unelevated.
//!
//! GPU memory: elevated, from the graphics kernel's list of allocations and their
//! users (an event trace taken with the refresh), each allocation used by several
//! processes split between them, so the figures add up to what the GPU holds.
//! Unelevated, as Windows reports it per process, where a surface shared between
//! processes (a window's contents, for one) counts in each of them, so it is
//! shown but never added into totals.

use std::cmp::Ordering;
use std::collections::HashMap;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::gpu::{
    split, AppsGpu, EngineKind, GpuAllocation, GpuMemoryShare, GpuProcess,
};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row,
    process_label, process_row, small_header, small_row, table_rows, AppIdentity, ApplicationsView,
    Column, ColumnSpec, Part, ProcessIdentity, RowCells, Rows, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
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
const TRACED_TOOLTIP: &str = "GPU memory in RAM, from the graphics kernel's list of \n                              allocations: one several processes use is split between \n                              them, so these add up to what the GPU holds.";
const ALLOCATED_TOOLTIP: &str = "GPU memory allocated, in RAM or not (never used yet, \n                                 evicted or offered back), shared allocations split \n                                 between their users.";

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

/// GPU memory per PID from an allocation trace, the GPUs' allocations only (not
/// the NPUs'): in RAM (resident) and allocated, shared allocations split between
/// their users.
pub(super) struct GpuMemoryShares {
    resident: HashMap<u32, GpuMemoryShare>,
    allocated: HashMap<u32, GpuMemoryShare>,
    /// What the GPUs hold in RAM, the sum of the resident fair shares.
    total_resident: u64,
}

impl GpuMemoryShares {
    pub(super) fn of(allocations: &[GpuAllocation], gpus: &[u64]) -> Self {
        let on_gpu = |a: &GpuAllocation| gpus.contains(&a.adapter);
        Self {
            resident: split(allocations, |a| on_gpu(a) && a.resident),
            allocated: split(allocations, on_gpu),
            total_resident: allocations
                .iter()
                .filter(|a| on_gpu(a) && a.resident)
                .map(|a| a.size)
                .sum(),
        }
    }

    /// The fair shares of `pids` together: (in RAM, allocated).
    fn of_pids(&self, pids: impl Iterator<Item = u32>) -> (u64, u64) {
        pids.fold((0, 0), |(r, a), pid| {
            let fair = |m: &HashMap<u32, GpuMemoryShare>| m.get(&pid).map_or(0, |s| s.fair);
            (r + fair(&self.resident), a + fair(&self.allocated))
        })
    }
}

/// One row's figures: its GPU use and, from an allocation trace, its GPU memory
/// (in RAM, allocated).
struct Figures {
    use_: GpuProcess,
    memory: Option<(u64, u64)>,
}

/// The figures of `processes` (indices into `cpu.processes`). Only running
/// processes have GPU memory in the trace (an exited one's PID may be reused).
fn figures(view: &ApplicationsView, cpu: &AppsCpu, gpu: &AppsGpu, processes: &[usize]) -> Figures {
    Figures {
        use_: gpu_of(cpu, gpu, processes),
        memory: view.gpu_memory.as_ref().map(|m| {
            m.of_pids(
                processes
                    .iter()
                    .map(|&i| &cpu.processes[i])
                    .filter(|p| p.exit.is_none())
                    .map(|p| p.pid),
            )
        }),
    }
}

fn compare(gpu: &AppsGpu, a: &Figures, b: &Figures, column: Column) -> Ordering {
    let memory = |f: &Figures| f.memory.unwrap_or_default();
    match column {
        Column::GpuMemory => memory(a).0.cmp(&memory(b).0),
        Column::GpuAllocated => memory(a).1.cmp(&memory(b).1),
        Column::GpuDedicated => a.use_.dedicated.cmp(&b.use_.dedicated),
        Column::GpuShared => a.use_.shared.cmp(&b.use_.shared),
        _ => share(gpu, &a.use_)
            .total_cmp(&share(gpu, &b.use_))
            .then(memory(a).0.cmp(&memory(b).0))
            .then(a.use_.shared.cmp(&b.use_.shared)),
    }
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    gpu: &'a AppsGpu,
    apps: Vec<Figures>,
    processes: Vec<Figures>,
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
            .map(|a| figures(view, cpu, gpu, &a.processes))
            .collect(),
        processes: (0..cpu.processes.len())
            .map(|i| figures(view, cpu, gpu, &[i]))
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

/// The columns. GPU memory: with an allocation trace (elevated), in RAM and
/// allocated, shared allocations split; else as Windows reports it, dedicated
/// only with a discrete GPU (an integrated one's is always empty).
pub(super) fn columns(discrete: bool, traced: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Gpu, "GPU", COL_GPU).tip(GPU_TOOLTIP),
        col(Column::GpuEngine, "Engine", COL_ENGINE),
    ];
    if traced {
        columns.push(col(Column::GpuMemory, "Memory", COL_MEMORY).tip(TRACED_TOOLTIP));
        columns.push(col(Column::GpuAllocated, "Allocated", COL_MEMORY).tip(ALLOCATED_TOOLTIP));
        return columns;
    }
    if discrete {
        columns.push(col(Column::GpuDedicated, "Dedicated", COL_MEMORY).tip(MEMORY_TOOLTIP));
    }
    columns.push(col(Column::GpuShared, "Used", COL_MEMORY).tip(MEMORY_TOOLTIP));
    columns
}

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some((_, gpu)) = data(view) else {
        return lines;
    };
    let period = format_period(gpu.interval);
    lines.push(Note::info(
        format!(
            "GPU: each application's busiest engine over the {period} since the refresh \
             before, as Task Manager shows it; the bar shows on which kinds of engines \
             its work ran."
        ),
        format!("Busiest engine over the {period}"),
    ));
    lines.push(match &view.gpu_memory {
        Some(m) => {
            let total = format_bytes(m.total_resident);
            Note::info(
                format!(
                    "GPU memory: from the graphics kernel's list of allocations and their \
                     users; an allocation several processes use is split between them, \
                     so Memory adds up to what the GPU holds in RAM ({total})."
                ),
                format!("Memory split by use, {total}"),
            )
        }
        None if view.elevated => Note::info(
            "GPU memory: listing the GPU's allocations…",
            "Listing GPU memory…",
        ),
        None => Note::info(
            "GPU memory is as Windows reports it per process: a surface several processes \
             use (a window's contents, for one) counts in each of them, so the column adds \
             up to more than the GPU holds. Restart as administrator to have it split \
             between them.",
            "GPU memory overlaps between processes",
        ),
    });
    lines.push(Note::legend(&GROUPS));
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
    row: RowCells,
    gpu: &AppsGpu,
    f: &Figures,
    height: f32,
) -> RowCells {
    let u = &f.use_;
    let row = row
        .child(cell(format_share(share(gpu, u))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(engine_name(view, gpu, u)));
    let row = match f.memory {
        Some((resident, allocated)) => row
            .child(cell(format_bytes(resident)))
            .child(cell(format_bytes(allocated))),
        None => row
            .when(view.discrete_gpu, |row| {
                row.child(cell(format_bytes(u.dedicated)))
            })
            .child(cell(format_bytes(u.shared))),
    };
    row.child(bar_cell(composition_bar(&parts(view, u), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (cpu, gpu) = data(view)?;
    Some(match row {
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            let f = figures(view, cpu, gpu, &a.processes);
            cells(view, view.app_row(i, a.into(), cx), gpu, &f, 8.)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            let f = figures(view, cpu, gpu, &[process]);
            cells(view, row, gpu, &f, 6.)
        }
        TableRow::Exited { app } => {
            let (images, _) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            let exited: Vec<usize> = cpu.apps[app]
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            let f = figures(view, cpu, gpu, &exited);
            cells(view, exited_row(i, &images), gpu, &f, 6.)
        }
    })
}

/// A row's GPU memory, for the detail panel's process list.
fn memory_text(view: &ApplicationsView, f: &Figures) -> String {
    match f.memory {
        Some((resident, _)) => format_bytes(resident),
        None if view.discrete_gpu => format_bytes(f.use_.dedicated + f.use_.shared),
        None => format_bytes(f.use_.shared),
    }
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (cpu, gpu) = data(view)?;
    let app = cpu.app(key)?;
    let f = figures(view, cpu, gpu, &app.processes);
    let u = &f.use_;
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
    let mut processes: Vec<(&ProcessCpu, Figures)> = app
        .processes
        .iter()
        .map(|&i| (&cpu.processes[i], figures(view, cpu, gpu, &[i])))
        .collect();
    processes.sort_by(|a, b| compare(gpu, &b.1, &a.1, Column::Gpu));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, f)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_share(share(gpu, &f.use_)),
                    engine_name(view, gpu, &f.use_),
                    memory_text(view, f),
                ],
            )
        })
        .collect();
    let kinds: Vec<(&'static str, Part, String)> = GROUPS
        .iter()
        .zip(parts(view, u))
        .filter(|(_, part)| part.amount > 0.)
        .map(|(&(label, _), part)| {
            let share = part.amount / seconds;
            (label, part, format_share(share))
        })
        .collect();
    let total: f64 = kinds.iter().map(|(_, p, _)| p.amount).sum();
    let (memory_line, memory_note) = match f.memory {
        Some((resident, allocated)) => (
            format!(
                "{} in RAM, {} allocated",
                format_bytes(resident),
                format_bytes(allocated)
            ),
            "From the graphics kernel's list of allocations: an allocation used by \
             several processes is split between them. Allocated memory not in RAM was \
             never used yet, or was evicted or offered back.",
        ),
        None => (
            if view.discrete_gpu {
                format!(
                    "{} dedicated, {} shared",
                    format_bytes(u.dedicated),
                    format_bytes(u.shared)
                )
            } else {
                format!("{} shared", format_bytes(u.shared))
            },
            "As Windows reports it for the application's processes: memory shared with \
             other processes (window contents, for one) counts in each of them.",
        ),
    };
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
                    .child(big_number("GPU", format_share(share(gpu, u))))
                    .child(big_number("Busiest engine", {
                        let name = engine_name(view, gpu, u);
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
            .child(kv("GPU memory", memory_line))
            .child(muted(memory_note))
            .child(heading("Processes"))
            .child(small_header("Process", ["GPU", "Engine", "Memory"]))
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
            columns(discrete, false)
                .iter()
                .any(|c| c.column == Column::GpuDedicated)
        };
        assert!(!has(false) && has(true));
        let traced = columns(false, true);
        assert!(traced.iter().any(|c| c.column == Column::GpuMemory));
        assert!(!traced.iter().any(|c| c.column == Column::GpuShared));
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
