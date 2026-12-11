//! NPU page, "since clear": how long the NPUs ran each application's work since
//! the clear, exited processes included, and the average share of the NPUs'
//! time. The kernel's running time per process is a running total, so the period
//! needs nothing running in between; what a process ran after the last reading
//! before it exited is lost with it.

use std::cmp::Ordering;
use std::time::Duration;

use gpui::{div, prelude::*, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::cpu_period::{format_period, CpuPeriod, ProcessTotals};
use rwpi_data::model::npu::{format_busy, NpuPeriod};
use rwpi_data::model::process_map::ProcessId;

use super::npu::COL_NPU;
use super::summary_period::instance;
use super::{
    app_header, big_number, cell, exited_row, process_label, process_row, small_header, small_row,
    table_rows, AppIdentity, ApplicationsView, Column, ColumnSpec, ProcessIdentity, Rows, Sort,
    TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, kv, muted};

const COL_TIME: f32 = 96.;

const TIME_TOOLTIP: &str = "Time the NPU's engines ran the application's work since \
                            the clear, over all engines.";
pub(super) const AVERAGE_TOOLTIP: &str = "Average share of the NPU's time since the \
                                          clear: NPU time divided by the time measured \
                                          and the number of engines.";

/// The period and its NPU running time.
fn data(view: &ApplicationsView) -> Option<(&CpuPeriod, &NpuPeriod)> {
    let p = view.period_data.as_ref()?;
    Some((&p.cpu, p.npu.as_ref()?))
}

/// NPU running time of `processes` (indices into `period.processes`).
pub(super) fn busy_of(period: &CpuPeriod, npu: &NpuPeriod, processes: &[usize]) -> Duration {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&period.processes[i]))
        .collect();
    npu.sum(&ids)
}

struct Source<'a> {
    period: &'a CpuPeriod,
    apps: Vec<Duration>,
    processes: Vec<Duration>,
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
            _ => self.apps[a].cmp(&self.apps[b]),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, _column: Column) -> Ordering {
        self.processes[a].cmp(&self.processes[b])
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (period, npu) = data(view)?;
    let source = Source {
        period,
        apps: period
            .apps
            .iter()
            .map(|a| busy_of(period, npu, &a.processes))
            .collect(),
        processes: (0..period.processes.len())
            .map(|i| busy_of(period, npu, &[i]))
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

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::NpuTime, "NPU time", COL_TIME).tip(TIME_TOOLTIP),
        col(Column::Npu, "Average", COL_NPU).tip(AVERAGE_TOOLTIP),
    ]
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    lines.extend(super::period::lines(view, false));
    if let Some((period, npu)) = data(view) {
        let total = npu.total();
        let mut text = format!(
            "NPU time since the clear: {} ({} of the NPU's time on average).",
            format_busy(total),
            format_share(npu.share(total, period.measured)),
        );
        if !npu.unattributed.is_zero() {
            text.push_str(&format!(
                " {} ran for processes that started and exited unseen.",
                format_busy(npu.unattributed)
            ));
        }
        lines.push(muted(text));
    }
    lines
}

fn cells(row: Stateful<Div>, busy: Duration, average: f64) -> Stateful<Div> {
    row.child(cell(COL_TIME, format_busy(busy)).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_NPU, format_share(average)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let (period, npu) = data(view)?;
    let average = |busy| npu.share(busy, period.measured);
    Some(match row {
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            let busy = busy_of(period, npu, &a.processes);
            cells(view.app_row(i, a.into(), cx), busy, average(busy)).into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            let busy = busy_of(period, npu, &[process]);
            cells(row, busy, average(busy)).into_any_element()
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
            let busy = busy_of(period, npu, &exited);
            cells(exited_row(i, &images), busy, average(busy)).into_any_element()
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (period, npu) = data(view)?;
    let app = period.app(key)?;
    let busy = busy_of(period, npu, &app.processes);
    let mut processes: Vec<(&ProcessTotals, Duration)> = app
        .processes
        .iter()
        .map(|&i| (&period.processes[i], busy_of(period, npu, &[i])))
        .collect();
    processes.sort_by_key(|p| std::cmp::Reverse(p.1));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, busy)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_busy(*busy),
                    format_share(npu.share(*busy, period.measured)),
                    p.exit.map_or_else(String::new, |_| "exited".into()),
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
                    .child(big_number("NPU time", format_busy(busy)))
                    .child(big_number(
                        "Average",
                        format_share(npu.share(busy, period.measured)),
                    )),
            )
            .child(kv("Period", format_period(period.measured)))
            .child(heading("Processes"))
            .child(small_header("Process", ["NPU time", "Average", ""]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            }),
    )
}
