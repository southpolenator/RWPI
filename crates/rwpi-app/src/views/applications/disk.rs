//! Disk page: what each application reads and writes. File I/O (bytes moved by
//! read and write operations: files with cache hits, pipes, devices) comes from
//! the process list, for every process and unelevated. Physical disk I/O comes
//! from the disk event trace (elevated) and is charged to the process that
//! issued it; what the kernel writes back from the cache on its own goes to
//! System.

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{AppsCpu, CpuUse, ProcessCpu};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::disk::{format_rate, AppsDisk, DiskBytes};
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

pub(super) const COL_RATE: f32 = 96.;

/// As in the Disk view.
pub(super) const READ_COLOR: u32 = theme::SERIES[2];
pub(super) const WRITE_COLOR: u32 = theme::SERIES[3];

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// Physical disk I/O of `processes` (indices into `cpu.processes`).
pub(super) fn disk_of(cpu: &AppsCpu, disk: &AppsDisk, processes: &[usize]) -> DiskBytes {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&cpu.processes[i]))
        .collect();
    disk.sum(&ids)
}

/// One application's or process's figures, per second.
#[derive(Clone, Copy, Default)]
struct Rates {
    /// Physical disk, when measured.
    disk: Option<(f64, f64)>,
    file: (f64, f64),
}

impl Rates {
    fn of(usage: &CpuUse, disk: Option<(&AppsDisk, DiskBytes)>) -> Self {
        Self {
            disk: disk.map(|(d, b)| (d.rate(b.read), d.rate(b.written))),
            file: (usage.read_bytes, usage.write_bytes),
        }
    }

    fn disk_total(self) -> f64 {
        self.disk.map_or(0., |(r, w)| r + w)
    }

    fn file_total(self) -> f64 {
        self.file.0 + self.file.1
    }

    /// What the bar shows: physical I/O where measured, else file I/O.
    fn shown(self) -> (f64, f64) {
        self.disk.unwrap_or(self.file)
    }
}

fn compare(a: Rates, b: Rates, column: Column) -> Ordering {
    let by = |f: fn(Rates) -> f64| f(a).total_cmp(&f(b));
    match column {
        Column::Disk => by(Rates::disk_total),
        Column::DiskRead => by(|r| r.disk.map_or(0., |d| d.0)),
        Column::DiskWrite => by(|r| r.disk.map_or(0., |d| d.1)),
        Column::FileRead => by(|r| r.file.0),
        Column::FileWrite => by(|r| r.file.1),
        _ => by(Rates::file_total),
    }
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    apps: Vec<Rates>,
    processes: Vec<Rates>,
}

impl<'a> Source<'a> {
    fn new(cpu: &'a AppsCpu, disk: Option<&AppsDisk>) -> Self {
        Self {
            cpu,
            apps: cpu
                .apps
                .iter()
                .map(|app| {
                    Rates::of(
                        &app.usage,
                        disk.map(|d| (d, disk_of(cpu, d, &app.processes))),
                    )
                })
                .collect(),
            processes: (0..cpu.processes.len())
                .map(|i| {
                    Rates::of(
                        &cpu.processes[i].usage,
                        disk.map(|d| (d, disk_of(cpu, d, &[i]))),
                    )
                })
                .collect(),
        }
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
            column => compare(self.apps[a], self.apps[b], column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(self.processes[a], self.processes[b], column)
    }
}

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let cpu = view.cpu.as_ref()?;
    Some(view.table_rows(&Source::new(cpu, view.disk.as_deref())))
}

pub(super) fn columns(view: &ApplicationsView) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![col(Column::Processes, tr::proc(), super::COL_PROCESSES)];
    if view.disk.is_some() {
        columns.extend([
            col(Column::Disk, tr::disk(), COL_RATE).tip(tr::disk_tip()),
            col(Column::DiskRead, tr::disk_read(), COL_RATE),
            col(Column::DiskWrite, tr::disk_write(), COL_RATE),
        ]);
    }
    columns.extend([
        col(Column::FileIo, tr::file_i_o(), COL_RATE).tip(tr::file_tip()),
        col(Column::FileRead, tr::file_read(), COL_RATE),
        col(Column::FileWrite, tr::file_write(), COL_RATE),
    ]);
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some(cpu) = &view.cpu else {
        return lines;
    };
    let total = cpu.processes_total();
    let mut line = tr::file_io_interval(
        format_period(cpu.interval),
        format_rate(total.read_bytes),
        format_rate(total.write_bytes),
    );
    let mut short = tr::file_io_totals(
        format_rate(total.read_bytes),
        format_rate(total.write_bytes),
    );
    if let Some(disk) = &view.disk {
        let all: Vec<usize> = (0..cpu.processes.len()).collect();
        let b = disk_of(cpu, disk, &all);
        let (read, written) = (
            format_rate(disk.rate(b.read)),
            format_rate(disk.rate(b.written)),
        );
        line.push_str(&tr::disk_details_suffix(&read, &written));
        short = tr::disk_totals(&read, &written);
        if !disk.unattributed.is_empty() {
            line.push_str(&tr::by_processes_that_exited_unseen(format_rate(
                disk.rate(disk.unattributed.total()),
            )));
        }
        line.push('.');
    }
    lines.push(Note::info(line, short));
    if view.disk.is_none() {
        lines.push(if view.elevated {
            let text = tr::disk_unavailable();
            Note::warning(muted(text), text, tr::disk_i_o_not_counted())
        } else {
            view.restart_note(
                tr::disk_admin_note().into(),
                tr::show_app_disk(),
                tr::disk_needs_admin(),
                cx,
            )
        });
    }
    lines.push(Note::legend(&[
        (tr::read(), READ_COLOR),
        (tr::write(), WRITE_COLOR),
    ]));
    lines
}

fn parts((read, write): (f64, f64)) -> [Part; 2] {
    [
        Part {
            color: READ_COLOR,
            amount: read,
        },
        Part {
            color: WRITE_COLOR,
            amount: write,
        },
    ]
}

fn cells(row: RowCells, r: Rates, height: f32) -> RowCells {
    row.when_some(r.disk, |row, (read, write)| {
        row.child(cell(format_rate(read + write)).font_weight(FontWeight::SEMIBOLD))
            .child(cell(format_rate(read)))
            .child(cell(format_rate(write)))
    })
    .child(
        cell(format_rate(r.file_total()))
            .when(r.disk.is_none(), |d| d.font_weight(FontWeight::SEMIBOLD)),
    )
    .child(cell(format_rate(r.file.0)))
    .child(cell(format_rate(r.file.1)))
    .child(bar_cell(parts(r.shown()), px(height)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let cpu = view.cpu.as_ref()?;
    let disk = view.disk.as_deref();
    let rates = |usage: &CpuUse, processes: &[usize]| {
        Rates::of(usage, disk.map(|d| (d, disk_of(cpu, d, processes))))
    };
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&cpu.apps);
            cells(row, rates(&super::cpu::usage_of(cpu, &ids), &ids), 8.)
        }
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            cells(
                view.app_row(i, a.into(), cx),
                rates(&a.usage, &a.processes),
                8.,
            )
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = view.process_row(i, p.into(), cpu.apps.get(app)?.into());
            cells(row, rates(&p.usage, &[process]), 6.)
        }
        TableRow::Exited { app } => {
            let (images, usage) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            let exited: Vec<usize> = cpu.apps[app]
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            cells(exited_row(i, &images), rates(&usage, &exited), 6.)
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let cpu = view.cpu.as_ref()?;
    let app = cpu.app(key)?;
    let disk = view.disk.as_deref();
    let rates = |usage: &CpuUse, processes: &[usize]| {
        Rates::of(usage, disk.map(|d| (d, disk_of(cpu, d, processes))))
    };
    let r = rates(&app.usage, &app.processes);

    let mut processes: Vec<(&ProcessCpu, Rates)> = app
        .processes
        .iter()
        .map(|&i| (&cpu.processes[i], rates(&cpu.processes[i].usage, &[i])))
        .collect();
    processes.sort_by(|a, b| {
        compare(
            b.1,
            a.1,
            if disk.is_some() {
                Column::Disk
            } else {
                Column::FileIo
            },
        )
    });
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, r)| {
            let (read, write) = r.shown();
            small_row(
                process_label(&(*p).into()),
                [
                    format_rate(read),
                    format_rate(write),
                    format_rate(r.file_total()),
                ],
            )
        })
        .collect();
    let (read, write) = r.shown();
    let rate = |label: &'static str, color: u32, amount: f64| {
        (label, Part { color, amount }, format_rate(amount))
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
                    .child(big_number(
                        if r.disk.is_some() {
                            tr::disk_read()
                        } else {
                            tr::file_read()
                        },
                        format_rate(read),
                    ))
                    .child(big_number(
                        if r.disk.is_some() {
                            tr::disk_write()
                        } else {
                            tr::file_write()
                        },
                        format_rate(write),
                    )),
            )
            .child(heading(if r.disk.is_some() {
                tr::physical_disk_read_and_write()
            } else {
                tr::file_io_read_write()
            }))
            .child(breakdown_detail(
                &[
                    rate(tr::read(), READ_COLOR, read),
                    rate(tr::write(), WRITE_COLOR, write),
                ],
                read + write,
            ))
            .when(r.disk.is_some(), |d| {
                d.child(kv(
                    tr::file_i_o(),
                    tr::read_written(format_rate(r.file.0), format_rate(r.file.1)),
                ))
                .child(muted(tr::file_io_note()))
            })
            .child(kv(
                tr::operations_s(),
                tr::reads_writes(
                    rwpi_data::model::app_cpu::format_rate(app.usage.reads),
                    rwpi_data::model::app_cpu::format_rate(app.usage.writes),
                ),
            ))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [
                    if r.disk.is_some() {
                        tr::disk_read()
                    } else {
                        tr::read()
                    },
                    if r.disk.is_some() {
                        tr::disk_write()
                    } else {
                        tr::write()
                    },
                    tr::file_i_o(),
                ],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(tr::system_writes_note()))
            }),
    )
}

/// Bytes per second read and written by `processes` (indices into
/// `cpu.processes`, using `usage` together): physical disk I/O where measured,
/// else file I/O. Summary's Disk column.
pub(super) fn io_rate(
    cpu: &AppsCpu,
    disk: Option<&AppsDisk>,
    usage: &CpuUse,
    processes: &[usize],
) -> f64 {
    match disk {
        Some(d) => d.rate(disk_of(cpu, d, processes).total()),
        None => usage.read_bytes + usage.write_bytes,
    }
}
