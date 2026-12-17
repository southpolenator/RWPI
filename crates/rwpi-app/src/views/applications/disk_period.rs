//! Disk page, "since clear": what each application read and wrote since the
//! clear, exited processes included. File I/O comes from the process list's
//! running totals (unelevated too); physical disk I/O from what the disk event
//! trace counted (elevated).

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::cpu_period::{CpuPeriod, CpuTotals, ProcessTotals};
use rwpi_data::model::disk::{DiskBytes, DiskPeriod};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::process_map::ProcessId;

use super::disk::{READ_COLOR, WRITE_COLOR};
use super::summary_period::instance;
use super::Note;
use super::{
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, composition_bar,
    exited_row, process_label, process_row, small_header, small_row, table_rows, AppIdentity,
    ApplicationsView, Column, ColumnSpec, Part, ProcessIdentity, RowCells, Rows, Sort, TableRow,
    TableSource, DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, kv, muted};

const COL_BYTES: f32 = 96.;

/// The period and, where counted, its physical disk I/O.
fn data(view: &ApplicationsView) -> Option<(&CpuPeriod, Option<&DiskPeriod>)> {
    let p = view.period_data.as_ref()?;
    Some((&p.cpu, p.disk.as_ref()))
}

/// One application's or process's totals, in bytes.
#[derive(Clone, Copy, Default)]
struct Totals {
    disk: Option<DiskBytes>,
    file: (u64, u64),
}

impl Totals {
    fn of(
        period: &CpuPeriod,
        disk: Option<&DiskPeriod>,
        t: &CpuTotals,
        processes: &[usize],
    ) -> Self {
        let ids: Vec<ProcessId> = processes
            .iter()
            .map(|&i| instance(&period.processes[i]))
            .collect();
        Self {
            disk: disk.map(|d| d.sum(&ids)),
            file: (t.read_bytes.round() as u64, t.write_bytes.round() as u64),
        }
    }

    fn file_total(self) -> u64 {
        self.file.0 + self.file.1
    }

    fn shown(self) -> (u64, u64) {
        self.disk.map_or(self.file, |d| (d.read, d.written))
    }
}

fn compare(a: Totals, b: Totals, column: Column) -> Ordering {
    let disk = |t: Totals, f: fn(DiskBytes) -> u64| t.disk.map_or(0, f);
    match column {
        Column::Disk => disk(a, DiskBytes::total).cmp(&disk(b, DiskBytes::total)),
        Column::DiskRead => disk(a, |d| d.read).cmp(&disk(b, |d| d.read)),
        Column::DiskWrite => disk(a, |d| d.written).cmp(&disk(b, |d| d.written)),
        Column::FileRead => a.file.0.cmp(&b.file.0),
        Column::FileWrite => a.file.1.cmp(&b.file.1),
        _ => a.file_total().cmp(&b.file_total()),
    }
}

/// The totals of `processes` (indices into `period.processes`).
fn totals(period: &CpuPeriod, disk: Option<&DiskPeriod>, processes: &[usize]) -> Totals {
    let mut t = CpuTotals::default();
    for &i in processes {
        t.sum(&period.processes[i].totals);
    }
    Totals::of(period, disk, &t, processes)
}

struct Source<'a> {
    period: &'a CpuPeriod,
    apps: Vec<Totals>,
    processes: Vec<Totals>,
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
        match column {
            Column::Processes => self.period.apps[a]
                .processes
                .len()
                .cmp(&self.period.apps[b].processes.len()),
            column => compare(self.apps[a], self.apps[b], column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(self.processes[a], self.processes[b], column)
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (period, disk) = data(view)?;
    let source = Source {
        period,
        apps: period
            .apps
            .iter()
            .map(|a| Totals::of(period, disk, &a.totals, &a.processes))
            .collect(),
        processes: (0..period.processes.len())
            .map(|i| totals(period, disk, &[i]))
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

pub(super) fn columns(view: &ApplicationsView) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![col(Column::Processes, tr::proc(), super::COL_PROCESSES)];
    if data(view).is_some_and(|(_, d)| d.is_some()) {
        columns.extend([
            col(Column::Disk, tr::disk(), COL_BYTES).tip(tr::period_disk_tip()),
            col(Column::DiskRead, tr::disk_read(), COL_BYTES),
            col(Column::DiskWrite, tr::disk_written(), COL_BYTES),
        ]);
    }
    columns.extend([
        col(Column::FileIo, tr::file_i_o(), COL_BYTES).tip(tr::period_file_tip()),
        col(Column::FileRead, tr::file_read(), COL_BYTES),
        col(Column::FileWrite, tr::file_written(), COL_BYTES),
    ]);
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    lines.extend(super::period::lines(view, false));
    if let Some((_, disk)) = data(view) {
        match disk {
            Some(disk) => {
                let all = disk.total();
                let (read, written) = (format_bytes(all.read), format_bytes(all.written));
                let mut text = tr::counted_disk(&read, &written);
                let mut short = tr::disk_totals(&read, &written);
                if disk.covered + std::time::Duration::from_secs(5)
                    < data(view).map_or(disk.covered, |(p, _)| p.measured)
                {
                    let covered = rwpi_data::model::cpu_period::format_period(disk.covered);
                    text.push_str(&tr::disk_coverage_note(&covered));
                    short.push_str(&tr::coverage_suffix(&covered));
                }
                lines.push(Note::info(text, short));
            }
            None if !view.elevated => lines.push(view.restart_note(
                tr::period_disk_note().into(),
                tr::to_count_disk_i_o(),
                tr::disk_needs_admin(),
                cx,
            )),
            None => {}
        }
    }
    lines.push(Note::legend(&[
        (tr::read(), READ_COLOR),
        (tr::write(), WRITE_COLOR),
    ]));
    lines
}

fn parts((read, write): (u64, u64)) -> [Part; 2] {
    [
        Part {
            color: READ_COLOR,
            amount: read as f64,
        },
        Part {
            color: WRITE_COLOR,
            amount: write as f64,
        },
    ]
}

fn cells(row: RowCells, t: Totals, height: f32) -> RowCells {
    row.when_some(t.disk, |row, d| {
        row.child(cell(format_bytes(d.total())).font_weight(FontWeight::SEMIBOLD))
            .child(cell(format_bytes(d.read)))
            .child(cell(format_bytes(d.written)))
    })
    .child(
        cell(format_bytes(t.file_total()))
            .when(t.disk.is_none(), |d| d.font_weight(FontWeight::SEMIBOLD)),
    )
    .child(cell(format_bytes(t.file.0)))
    .child(cell(format_bytes(t.file.1)))
    .child(bar_cell(composition_bar(&parts(t.shown()), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (period, disk) = data(view)?;
    Some(match row {
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            let t = Totals::of(period, disk, &a.totals, &a.processes);
            cells(view.app_row(i, a.into(), cx), t, 8.)
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            cells(row, totals(period, disk, &[process]), 6.)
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
            cells(exited_row(i, &images), totals(period, disk, &exited), 6.)
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (period, disk) = data(view)?;
    let app = period.app(key)?;
    let t = Totals::of(period, disk, &app.totals, &app.processes);
    let mut processes: Vec<(usize, &ProcessTotals, Totals)> = app
        .processes
        .iter()
        .map(|&i| (i, &period.processes[i], totals(period, disk, &[i])))
        .collect();
    let column = if disk.is_some() {
        Column::Disk
    } else {
        Column::FileIo
    };
    processes.sort_by(|a, b| compare(b.2, a.2, column));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(_, p, t)| {
            let (read, write) = t.shown();
            small_row(
                process_label(&(*p).into()),
                [
                    format_bytes(read),
                    format_bytes(write),
                    format_bytes(t.file_total()),
                ],
            )
        })
        .collect();
    let (read, write) = t.shown();
    let disk_shown = t.disk.is_some();
    let bytes = |label: &'static str, color: u32, amount: u64| {
        (
            label,
            Part {
                color,
                amount: amount as f64,
            },
            format_bytes(amount),
        )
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
                        if disk_shown {
                            tr::disk_read()
                        } else {
                            tr::file_read()
                        },
                        format_bytes(read),
                    ))
                    .child(big_number(
                        if disk_shown {
                            tr::disk_written()
                        } else {
                            tr::file_written()
                        },
                        format_bytes(write),
                    )),
            )
            .child(heading(if disk_shown {
                tr::physical_disk_since_the_clear()
            } else {
                tr::file_since_clear()
            }))
            .child(breakdown_detail(
                &[
                    bytes(tr::read(), READ_COLOR, read),
                    bytes(tr::written(), WRITE_COLOR, write),
                ],
                (read + write) as f64,
            ))
            .when(disk_shown, |d| {
                d.child(kv(
                    tr::file_i_o(),
                    tr::read_written(format_bytes(t.file.0), format_bytes(t.file.1)),
                ))
            })
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                if disk_shown {
                    [tr::disk_read(), tr::disk_written(), tr::file_i_o()]
                } else {
                    [tr::read(), tr::written(), tr::file_i_o()]
                },
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            }),
    )
}
