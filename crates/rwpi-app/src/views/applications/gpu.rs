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

use crate::i18n as tr;
use std::cmp::Ordering;
use std::collections::HashMap;

use gpui::{prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::gpu::{
    split, AppsGpu, EngineKind, GpuAllocation, GpuInfo, GpuMemoryShare, GpuProcess,
};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, exited_row,
    process_label, small_header, small_row, AppIdentity, ApplicationsView, Column, ColumnSpec,
    Part, ProcessIdentity, RowCells, Rows, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, kv, muted},
    theme,
};

pub(super) const COL_GPU: f32 = 80.;
const COL_ENGINE: f32 = 120.;
const COL_MEMORY: f32 = 96.;

/// Kinds of GPU work the usage bars show, with their colours.
fn groups() -> [(&'static str, u32); 5] {
    [
        ("3D", theme::SERIES[0]),
        (tr::video(), theme::SERIES[2]),
        (tr::copy(), theme::SERIES[3]),
        (tr::compute(), theme::SERIES[6]),
        (tr::other(), theme::SERIES[4]),
    ]
}

/// The bar group of an engine (index into [`groups()`]).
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
    pinned: HashMap<u32, GpuMemoryShare>,
    only: HashMap<u32, GpuMemoryShare>,
    /// What the GPUs hold in RAM, the sum of the resident fair shares.
    total_resident: u64,
}

impl GpuMemoryShares {
    pub(super) fn of(allocations: &[GpuAllocation], gpus: &[GpuInfo]) -> Self {
        let on_gpu = |a: &GpuAllocation| gpus.iter().any(|g| g.id == a.adapter);
        let discrete = |a: &GpuAllocation| gpus.iter().any(|g| g.id == a.adapter && !g.integrated);
        Self {
            resident: split(allocations, |a| on_gpu(a) && a.resident),
            allocated: split(allocations, on_gpu),
            pinned: split(allocations, |a| a.pinned_vram && discrete(a)),
            only: split(allocations, |a| a.vram_only && discrete(a)),
            total_resident: allocations
                .iter()
                .filter(|a| on_gpu(a) && a.resident)
                .map(|a| a.size)
                .sum(),
        }
    }

    fn of_pids(&self, pids: impl Iterator<Item = u32>) -> Memory {
        let mut memory = Memory::default();
        for pid in pids {
            let fair = |m: &HashMap<u32, GpuMemoryShare>| m.get(&pid).map_or(0, |s| s.fair);
            memory.resident += fair(&self.resident);
            memory.allocated += fair(&self.allocated);
            memory.pinned += fair(&self.pinned);
            memory.only += fair(&self.only);
        }
        memory
    }
}

#[derive(Clone, Copy, Default)]
struct Memory {
    resident: u64,
    allocated: u64,
    pinned: u64,
    only: u64,
}

/// One row's figures: its GPU use and, from an allocation trace, its GPU memory
/// (in RAM, allocated).
struct Figures {
    use_: GpuProcess,
    memory: Option<Memory>,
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
        Column::GpuMemory => memory(a).resident.cmp(&memory(b).resident),
        Column::GpuAllocated => memory(a).allocated.cmp(&memory(b).allocated),
        Column::GpuPinned => memory(a).pinned.cmp(&memory(b).pinned),
        Column::GpuVramOnly => memory(a).only.cmp(&memory(b).only),
        Column::GpuDedicated => a.use_.dedicated.cmp(&b.use_.dedicated),
        Column::GpuShared => a.use_.shared.cmp(&b.use_.shared),
        _ => share(gpu, &a.use_)
            .total_cmp(&share(gpu, &b.use_))
            .then(memory(a).resident.cmp(&memory(b).resident))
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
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
    Some(view.table_rows(&source))
}

/// The columns. GPU memory: with an allocation trace (elevated), in RAM and
/// allocated, shared allocations split; else as Windows reports it, dedicated
/// only with a discrete GPU (an integrated one's is always empty).
pub(super) fn columns(discrete: bool, traced: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Gpu, "GPU", COL_GPU).tip(tr::gpu_tip()),
        col(Column::GpuEngine, tr::engine(), COL_ENGINE),
    ];
    if traced {
        columns.push(col(Column::GpuMemory, tr::memory(), COL_MEMORY).tip(tr::gpu_traced_tip()));
        columns.push(
            col(Column::GpuAllocated, tr::allocated(), COL_MEMORY).tip(tr::gpu_allocated_tip()),
        );
        if discrete {
            columns.push(col(Column::GpuVramOnly, tr::vram_only(), 116.).tip(tr::vram_only_tip()));
            columns
                .push(col(Column::GpuPinned, tr::pinned_vram(), 124.).tip(tr::pinned_vram_tip()));
        }
        return columns;
    }
    if discrete {
        columns
            .push(col(Column::GpuDedicated, tr::dedicated(), COL_MEMORY).tip(tr::gpu_memory_tip()));
    }
    columns.push(col(Column::GpuShared, tr::used(), COL_MEMORY).tip(tr::gpu_memory_tip()));
    columns
}

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some((_, gpu)) = data(view) else {
        return lines;
    };
    let period = format_period(gpu.interval);
    lines.push(Note::info(
        tr::gpu_status(&period),
        tr::busiest_engine_over_the_period(&period),
    ));
    lines.push(match &view.gpu_memory {
        Some(m) => {
            let total = format_bytes(m.total_resident);
            Note::info(
                tr::gpu_split_note(&total),
                tr::memory_split_by_use_total(&total),
            )
        }
        None if view.elevated => Note::info(tr::listing_allocations(), tr::listing_gpu_memory()),
        None => Note::info(
            tr::gpu_overlap_note(),
            tr::gpu_memory_overlaps_between_processes(),
        ),
    });
    lines.push(Note::legend(&groups()));
    lines
}

/// The usage bar's parts: running time per kind of engine.
fn parts(view: &ApplicationsView, u: &GpuProcess) -> Vec<Part> {
    let mut amounts = [0f64; 5];
    for (busy, engine) in u.busy.iter().zip(&view.gpu_engines) {
        amounts[group(engine)] += busy.as_secs_f64();
    }
    groups()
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
    totals: bool,
) -> RowCells {
    let u = &f.use_;
    let row = row
        .child(cell(format_share(share(gpu, u))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(engine_name(view, gpu, u)));
    let row = match f.memory {
        Some(m) => row
            .child(cell(format_bytes(m.resident)))
            .child(cell(format_bytes(m.allocated)))
            .when(view.discrete_gpu, |row| {
                row.child(cell(format_bytes(m.only)))
                    .child(cell(format_bytes(m.pinned)))
            }),
        // Without a trace the same allocation may be charged to several PIDs.
        None if totals => row
            .when(view.discrete_gpu, |row| row.child(cell("–")))
            .child(cell("–")),
        None => row
            .when(view.discrete_gpu, |row| {
                row.child(cell(format_bytes(u.dedicated)))
            })
            .child(cell(format_bytes(u.shared))),
    };
    row.child(bar_cell(parts(view, u), px(height)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (cpu, gpu) = data(view)?;
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&cpu.apps);
            cells(view, row, gpu, &figures(view, cpu, gpu, &ids), 8., true)
        }
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            let f = figures(view, cpu, gpu, &a.processes);
            cells(view, view.app_row(i, a.into(), cx), gpu, &f, 8., false)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = view.process_row(i, p.into(), cpu.apps.get(app)?.into());
            let f = figures(view, cpu, gpu, &[process]);
            cells(view, row, gpu, &f, 6., false)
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
            cells(view, exited_row(i, &images), gpu, &f, 6., false)
        }
    })
}

/// A row's GPU memory, for the detail panel's process list.
fn memory_text(view: &ApplicationsView, f: &Figures) -> String {
    match f.memory {
        Some(m) => format_bytes(m.resident),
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
    let kinds: Vec<(&'static str, Part, String)> = groups()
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
        Some(m) => (
            tr::in_ram_allocated(format_bytes(m.resident), format_bytes(m.allocated)),
            tr::gpu_allocation_note(),
        ),
        None => (
            if view.discrete_gpu {
                tr::dedicated_shared(format_bytes(u.dedicated), format_bytes(u.shared))
            } else {
                tr::shared_amount(format_bytes(u.shared))
            },
            tr::gpu_reported_note(),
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
                big_numbers()
                    .child(big_number("GPU", format_share(share(gpu, u))))
                    .child(big_number(tr::busiest_engine(), {
                        let name = engine_name(view, gpu, u);
                        if name.is_empty() {
                            "–".into()
                        } else {
                            name
                        }
                    })),
            )
            .child(heading(tr::engines()))
            .children(engines.iter().map(|&(i, share)| {
                let name = view
                    .gpu_engines
                    .get(i)
                    .map_or_else(|| tr::engine_i(i), |(n, _)| n.clone());
                small_row(name, [format_share(share), String::new(), String::new()])
            }))
            .when(engines.is_empty(), |d| {
                d.child(muted(tr::no_gpu_activity()))
            })
            .when(!kinds.is_empty(), |d| {
                d.child(heading(tr::by_kind_of_work()))
                    .child(breakdown_detail(&kinds, total))
            })
            .child(kv(tr::gpu_memory(), memory_line))
            .when_some(f.memory.filter(|_| view.discrete_gpu), |d, m| {
                d.child(kv(tr::vram_only(), format_bytes(m.only)))
                    .child(kv(tr::pinned_vram(), format_bytes(m.pinned)))
            })
            .child(muted(memory_note))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                ["GPU", tr::engine(), tr::memory()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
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
        for column in [Column::GpuPinned, Column::GpuVramOnly] {
            assert!(!traced.iter().any(|c| c.column == column));
            assert!(!columns(true, false).iter().any(|c| c.column == column));
            assert!(columns(true, true).iter().any(|c| c.column == column));
        }
    }

    #[test]
    fn overlapping_vram_is_split_once_per_measure_and_only_on_discrete_gpus() {
        let gpus = [
            GpuInfo {
                id: 1,
                ..Default::default()
            },
            GpuInfo {
                id: 2,
                integrated: true,
                ..Default::default()
            },
        ];
        let allocation = |adapter, size, pinned_vram, vram_only| GpuAllocation {
            adapter,
            size,
            creator: 7,
            users: vec![7, 8],
            resident: true,
            pinned_vram,
            vram_only,
        };
        let shares = GpuMemoryShares::of(
            &[
                allocation(1, 100, true, true),
                allocation(1, 20, true, false),
                allocation(1, 40, false, true),
                allocation(2, 80, true, true),
                allocation(3, 160, true, true),
            ],
            &gpus,
        );
        let one = shares.of_pids([8].into_iter());
        assert_eq!((one.resident, one.pinned, one.only), (120, 60, 70));
        let both = shares.of_pids([7, 8].into_iter());
        assert_eq!((both.resident, both.allocated), (240, 240));
        assert_eq!((both.pinned, both.only), (120, 140));
        assert_eq!(shares.total_resident, both.resident);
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
