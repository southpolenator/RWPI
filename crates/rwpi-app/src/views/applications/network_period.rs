//! Network page, "since clear": data each application received and sent since
//! the clear, exited processes included. Traffic per application is counted
//! only when running as administrator; unelevated the page says so instead.

use std::cmp::Ordering;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu_period::{format_period, CpuPeriod, ProcessTotals};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{format_throughput, NetworkPeriod, Traffic};

use super::summary_period::traffic_of;
use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row, legend,
    notice, process_label, process_row, small_header, small_row, table_rows, AppIdentity,
    ApplicationsView, Column, ColumnSpec, Part, ProcessIdentity, Rows, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, kv, muted},
    theme,
};

const COL_BYTES: f32 = 96.;
const COL_RATE: f32 = 104.;

/// As on the Network page's "Last refresh".
const RECEIVED_COLOR: u32 = theme::SERIES[0];
const SENT_COLOR: u32 = theme::SERIES[1];

const TOTAL_TOOLTIP: &str = "Data received and sent since the clear, TCP and UDP, \
                             loopback included.";
const AVERAGE_TOOLTIP: &str = "Average throughput over the time traffic was counted.";

fn total(t: Traffic) -> u64 {
    t.received + t.sent
}

/// Compares two amounts by `column`, smallest first.
fn compare(a: Traffic, b: Traffic, column: Column) -> Ordering {
    match column {
        Column::Received => a.received.cmp(&b.received),
        Column::Sent => a.sent.cmp(&b.sent),
        _ => total(a).cmp(&total(b)),
    }
}

/// The period's applications with their traffic.
struct Source<'a> {
    period: &'a CpuPeriod,
    /// In `period.apps` order.
    apps: Vec<Traffic>,
    /// In `period.processes` order.
    processes: Vec<Traffic>,
}

impl<'a> Source<'a> {
    fn new(period: &'a CpuPeriod, network: &NetworkPeriod) -> Self {
        Self {
            period,
            apps: period
                .apps
                .iter()
                .map(|app| traffic_of(period, network, &app.processes))
                .collect(),
            processes: (0..period.processes.len())
                .map(|i| traffic_of(period, network, &[i]))
                .collect(),
        }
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

/// The period and its traffic, once both are there.
fn data(view: &ApplicationsView) -> Option<(&CpuPeriod, &NetworkPeriod)> {
    let p = view.period_data.as_ref()?;
    Some((&p.cpu, p.network.as_ref()?))
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (period, network) = data(view)?;
    Some(table_rows(
        &Source::new(period, network),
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
        col(Column::Network, "Total", COL_BYTES).tip(TOTAL_TOOLTIP),
        col(Column::Received, "Received", COL_BYTES),
        col(Column::Sent, "Sent", COL_BYTES),
        col(Column::Average, "Avg rate", COL_RATE).tip(AVERAGE_TOOLTIP),
    ]
}

/// What the page shows instead of the table where traffic is not counted:
/// unelevated, how to get it; elevated, that the trace failed.
pub(super) fn unavailable(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    if view.elevated {
        notice(
            "Traffic per application could not be counted: the network event trace did \
             not start (see the log).",
        )
    } else {
        view.restart_notice(
            "Data received and sent per application since the clear is counted by a \
             kernel event trace, which Windows lets only administrators start. "
                .into(),
            "to count it.",
            cx,
        )
    }
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    lines.extend(super::period::lines(view, true));
    if let Some((_, network)) = data(view) {
        let all = network.total();
        lines.push(muted(format!(
            "Counted {} received and {} sent over {}. Loopback traffic is included; the \
             Network view counts only what the adapters carry.",
            format_bytes(all.received),
            format_bytes(all.sent),
            format_period(network.covered),
        )));
    }
    lines.push(legend(&[
        ("Received", RECEIVED_COLOR),
        ("Sent", SENT_COLOR),
    ]));
    lines
}

/// Bytes per second over the time traffic was counted.
fn average(t: Traffic, network: &NetworkPeriod) -> String {
    let seconds = network.covered.as_secs_f64();
    if seconds > 0. {
        format_throughput(total(t) as f64 / seconds)
    } else {
        "–".into()
    }
}

fn parts(t: Traffic) -> [Part; 2] {
    [
        Part {
            color: RECEIVED_COLOR,
            amount: t.received as f64,
        },
        Part {
            color: SENT_COLOR,
            amount: t.sent as f64,
        },
    ]
}

fn cells(row: Stateful<Div>, t: Traffic, network: &NetworkPeriod, height: f32) -> Stateful<Div> {
    row.child(cell(COL_BYTES, format_bytes(total(t))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_BYTES, format_bytes(t.received)))
        .child(cell(COL_BYTES, format_bytes(t.sent)))
        .child(cell(COL_RATE, average(t, network)))
        .child(bar_cell(composition_bar(&parts(t), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let (period, network) = data(view)?;
    Some(match row {
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            let t = traffic_of(period, network, &a.processes);
            cells(view.app_row(i, a.into(), cx), t, network, 8.).into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            cells(row, traffic_of(period, network, &[process]), network, 6.).into_any_element()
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
            let t = traffic_of(period, network, &exited);
            cells(exited_row(i, &images), t, network, 6.).into_any_element()
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (period, network) = data(view)?;
    let app = period.app(key)?;
    let t = traffic_of(period, network, &app.processes);

    let mut processes: Vec<(&ProcessTotals, Traffic)> = app
        .processes
        .iter()
        .map(|&i| (&period.processes[i], traffic_of(period, network, &[i])))
        .collect();
    processes.sort_by_key(|p| std::cmp::Reverse(total(p.1)));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, t)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_bytes(t.received),
                    format_bytes(t.sent),
                    format_bytes(total(*t)),
                ],
            )
        })
        .collect();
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
                div()
                    .flex()
                    .gap_8()
                    .child(big_number("Received", format_bytes(t.received)))
                    .child(big_number("Sent", format_bytes(t.sent))),
            )
            .child(heading("Received and sent"))
            .child(breakdown_detail(
                &[
                    bytes("Received", RECEIVED_COLOR, t.received),
                    bytes("Sent", SENT_COLOR, t.sent),
                ],
                total(t) as f64,
            ))
            .child(kv("Average rate", average(t, network)))
            .child(kv(
                "Processes",
                format!(
                    "{} seen, {} started, {} exited",
                    app.processes.len(),
                    app.started,
                    app.exited
                ),
            ))
            .child(heading("Processes"))
            .child(small_header("Process", ["Received", "Sent", "Total"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .child(muted(
                "Connections and ports are shown for the last refresh: Period › Last \
                 refresh.",
            ))
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(
                    "File sharing (SMB) and other kernel-mode network clients run in \
                     the System process.",
                ))
            }),
    )
}
