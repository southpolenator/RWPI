//! GPU page, "since clear": how long each application's work ran on its busiest
//! GPU engine since the clear, exited processes included, and that engine's
//! average share of the time. The kernel's running time per process and engine
//! is a running total, so the period needs nothing running in between; what a
//! process ran after the last reading before it exited is lost with it.

use std::cmp::Ordering;
use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::cpu_period::{format_period, CpuPeriod, ProcessTotals};
use rwpi_data::model::gpu::GpuPeriod;
use rwpi_data::model::npu::format_busy;
use rwpi_data::model::process_map::ProcessId;

use super::gpu::COL_GPU;
use super::summary_period::instance;
use super::{
    app_header, big_number, cell, exited_row, process_label, process_row, small_header, small_row,
    table_rows, AppIdentity, ApplicationsView, Column, ColumnSpec, ProcessIdentity, Rows, Sort,
    TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, kv, muted};

const COL_TIME: f32 = 96.;
const COL_ENGINE: f32 = 120.;

const TIME_TOOLTIP: &str = "Time the application's work ran on its busiest GPU \
                            engine since the clear.";
pub(super) const AVERAGE_TOOLTIP: &str = "The busiest engine's average share of the \
                                          time since the clear.";

/// The period and its GPU running time.
fn data(view: &ApplicationsView) -> Option<(&CpuPeriod, &GpuPeriod)> {
    let p = view.period_data.as_ref()?;
    Some((&p.cpu, p.gpu.as_ref()?))
}

/// GPU running time per engine of `processes` (indices into `period.processes`).
pub(super) fn busy_of(period: &CpuPeriod, gpu: &GpuPeriod, processes: &[usize]) -> Vec<Duration> {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&period.processes[i]))
        .collect();
    gpu.sum(&ids)
}

/// The busiest engine of `busy` and its running time.
fn busiest(busy: &[Duration]) -> Option<(usize, Duration)> {
    busy.iter()
        .copied()
        .enumerate()
        .filter(|(_, t)| !t.is_zero())
        .max_by_key(|(_, t)| *t)
}

/// The busiest engine's running time; zero when idle.
fn busiest_time(busy: &[Duration]) -> Duration {
    busiest(busy).map_or(Duration::ZERO, |(_, t)| t)
}

/// `busy` as an average share (0–1) of the period.
pub(super) fn average(period: &CpuPeriod, busy: &[Duration]) -> f64 {
    let seconds = period.measured.as_secs_f64();
    if seconds > 0. {
        (busiest_time(busy).as_secs_f64() / seconds).min(1.)
    } else {
        0.
    }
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
    let (period, gpu) = data(view)?;
    let source = Source {
        period,
        apps: period
            .apps
            .iter()
            .map(|a| busiest_time(&busy_of(period, gpu, &a.processes)))
            .collect(),
        processes: (0..period.processes.len())
            .map(|i| busiest_time(&busy_of(period, gpu, &[i])))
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
        col(Column::GpuTime, "GPU time", COL_TIME).tip(TIME_TOOLTIP),
        col(Column::Gpu, "Average", COL_GPU).tip(AVERAGE_TOOLTIP),
        col(Column::GpuEngine, "Engine", COL_ENGINE),
    ]
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    lines.extend(super::period::lines(view, false));
    if data(view).is_some() {
        lines.push(muted(
            "GPU time: how long each application's work ran on its busiest engine since \
             the clear; Average: that engine's share of the time.",
        ));
    }
    lines
}

/// The busiest engine's name; empty when idle.
fn engine_name(view: &ApplicationsView, busy: &[Duration]) -> String {
    busiest(busy)
        .and_then(|(i, _)| view.gpu_engines.get(i))
        .map_or_else(String::new, |(name, _)| name.clone())
}

fn cells(
    view: &ApplicationsView,
    row: Stateful<Div>,
    period: &CpuPeriod,
    busy: &[Duration],
) -> Stateful<Div> {
    row.child(cell(COL_TIME, format_busy(busiest_time(busy))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_GPU, format_share(average(period, busy))))
        .child(cell(COL_ENGINE, engine_name(view, busy)))
        .child(div().w(px(super::COL_BAR)).flex_none())
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let (period, gpu) = data(view)?;
    Some(match row {
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            let busy = busy_of(period, gpu, &a.processes);
            cells(view, view.app_row(i, a.into(), cx), period, &busy).into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            cells(view, row, period, &busy_of(period, gpu, &[process])).into_any_element()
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
            let busy = busy_of(period, gpu, &exited);
            cells(view, exited_row(i, &images), period, &busy).into_any_element()
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (period, gpu) = data(view)?;
    let app = period.app(key)?;
    let busy = busy_of(period, gpu, &app.processes);
    let mut engines: Vec<(usize, Duration)> = busy
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, t)| !t.is_zero())
        .collect();
    engines.sort_by_key(|e| std::cmp::Reverse(e.1));
    let seconds = period.measured.as_secs_f64().max(f64::EPSILON);
    let mut processes: Vec<(&ProcessTotals, Vec<Duration>)> = app
        .processes
        .iter()
        .map(|&i| (&period.processes[i], busy_of(period, gpu, &[i])))
        .collect();
    processes.sort_by_key(|p| std::cmp::Reverse(busiest_time(&p.1)));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, busy)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_busy(busiest_time(busy)),
                    format_share(average(period, busy)),
                    engine_name(view, busy),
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
                    .child(big_number("GPU time", format_busy(busiest_time(&busy))))
                    .child(big_number("Average", format_share(average(period, &busy)))),
            )
            .child(kv("Period", format_period(period.measured)))
            .child(heading("Engines"))
            .children(engines.iter().map(|&(i, t)| {
                let name = view
                    .gpu_engines
                    .get(i)
                    .map_or_else(|| format!("Engine {i}"), |(n, _)| n.clone());
                small_row(
                    name,
                    [
                        format_busy(t),
                        format_share((t.as_secs_f64() / seconds).min(1.)),
                        String::new(),
                    ],
                )
            }))
            .when(engines.is_empty(), |d| {
                d.child(muted("Its work did not run on the GPU since the clear."))
            })
            .child(heading("Processes"))
            .child(small_header("Process", ["GPU time", "Average", "Engine"]))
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
    fn the_busiest_engine_counts() {
        let ms = Duration::from_millis;
        assert_eq!(busiest(&[ms(5), ms(30), ms(10)]), Some((1, ms(30))));
        assert_eq!(busiest(&[Duration::ZERO]), None);
        assert_eq!(busiest_time(&[]), Duration::ZERO);
    }
}
