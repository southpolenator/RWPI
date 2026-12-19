//! Network page, "since clear": data each application received and sent since
//! the clear, exited processes included. Traffic per application is counted
//! only when running as administrator; unelevated the page says so instead.

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu_period::{format_period, CpuPeriod, ProcessTotals};
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{format_throughput, NetworkPeriod, Traffic};

use super::network::COL_LOOPBACK;
use super::summary_period::traffic_of;
use super::Note;
use super::{
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, exited_row, notice,
    process_label, small_header, small_row, AppIdentity, ApplicationsView, Column, ColumnSpec,
    Part, ProcessIdentity, RowCells, Rows, TableRow, TableSource, DETAIL_PROCESSES,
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

/// Compares two amounts by `column`, smallest first.
fn compare(a: Traffic, b: Traffic, column: Column) -> Ordering {
    match column {
        Column::Received => a.external_received().cmp(&b.external_received()),
        Column::Sent => a.external_sent().cmp(&b.external_sent()),
        Column::LoopbackReceived => a.loopback_received.cmp(&b.loopback_received),
        Column::LoopbackSent => a.loopback_sent.cmp(&b.loopback_sent),
        _ => a.external_bytes().cmp(&b.external_bytes()),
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let (period, network) = data(view)?;
    Some(view.table_rows(&Source::new(period, network)))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Network, tr::total(), COL_BYTES).tip(tr::period_traffic_tip()),
        col(Column::Received, tr::received(), COL_BYTES),
        col(Column::Sent, tr::sent(), COL_BYTES),
        col(
            Column::LoopbackReceived,
            tr::loopback_received(),
            COL_LOOPBACK,
        )
        .tip(tr::loopback_received_tip()),
        col(Column::LoopbackSent, tr::loopback_sent(), COL_LOOPBACK).tip(tr::loopback_sent_tip()),
        col(Column::Average, tr::avg_rate(), COL_RATE).tip(tr::average_traffic_tip()),
    ]
}

/// What the page shows instead of the table where traffic is not counted:
/// unelevated, how to get it; elevated, that the trace failed.
pub(super) fn unavailable(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    if view.elevated {
        notice(tr::traffic_count_failed())
    } else {
        view.restart_notice(tr::traffic_count_note().into(), tr::to_count_it(), cx)
    }
}

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    lines.extend(super::period::lines(view, true));
    if let Some((_, network)) = data(view) {
        let all = network.total();
        let (received, sent) = (
            format_bytes(all.external_received()),
            format_bytes(all.external_sent()),
        );
        let mut line = tr::traffic_counted(&received, &sent, format_period(network.covered));
        line.push_str(tr::loopback_note());
        lines.push(Note::info(line, tr::in_received_out_sent(&received, &sent)));
    }
    lines.push(Note::legend(&[
        (tr::received(), RECEIVED_COLOR),
        (tr::sent(), SENT_COLOR),
    ]));
    lines
}

/// Bytes per second over the time traffic was counted.
fn average(t: Traffic, network: &NetworkPeriod) -> String {
    let seconds = network.covered.as_secs_f64();
    if seconds > 0. {
        format_throughput(t.external_bytes() as f64 / seconds)
    } else {
        "–".into()
    }
}

fn parts(t: Traffic) -> [Part; 2] {
    [
        Part {
            color: RECEIVED_COLOR,
            amount: t.external_received() as f64,
        },
        Part {
            color: SENT_COLOR,
            amount: t.external_sent() as f64,
        },
    ]
}

fn cells(row: RowCells, t: Traffic, network: &NetworkPeriod, height: f32) -> RowCells {
    row.child(cell(format_bytes(t.external_bytes())).font_weight(FontWeight::SEMIBOLD))
        .child(cell(format_bytes(t.external_received())))
        .child(cell(format_bytes(t.external_sent())))
        .child(cell(format_bytes(t.loopback_received)))
        .child(cell(format_bytes(t.loopback_sent)))
        .child(cell(average(t, network)))
        .child(bar_cell(parts(t), px(height)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (period, network) = data(view)?;
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&period.apps);
            cells(row, traffic_of(period, network, &ids), network, 8.)
        }
        TableRow::App(app) => {
            let a = period.apps.get(app)?;
            let t = traffic_of(period, network, &a.processes);
            cells(view.app_row(i, a.into(), cx), t, network, 8.)
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = view.process_row(i, p.into(), period.apps.get(app)?.into());
            cells(row, traffic_of(period, network, &[process]), network, 6.)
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
            cells(exited_row(i, &images), t, network, 6.)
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
    processes.sort_by_key(|p| std::cmp::Reverse(p.1.external_bytes()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, t)| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_bytes(t.external_received()),
                    format_bytes(t.external_sent()),
                    format_bytes(t.external_bytes()),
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
                big_numbers()
                    .child(big_number(
                        tr::received(),
                        format_bytes(t.external_received()),
                    ))
                    .child(big_number(tr::sent(), format_bytes(t.external_sent()))),
            )
            .child(heading(tr::received_and_sent()))
            .child(breakdown_detail(
                &[
                    bytes(tr::received(), RECEIVED_COLOR, t.external_received()),
                    bytes(tr::sent(), SENT_COLOR, t.external_sent()),
                ],
                t.external_bytes() as f64,
            ))
            .child(kv(
                tr::loopback_received(),
                format_bytes(t.loopback_received),
            ))
            .child(kv(tr::loopback_sent(), format_bytes(t.loopback_sent)))
            .child(kv(tr::average_rate(), average(t, network)))
            .child(kv(
                tr::processes(),
                tr::seen_started_exited(app.processes.len(), app.started, app.exited),
            ))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [tr::received(), tr::sent(), tr::total()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .child(muted(tr::connections_interval_note()))
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(tr::smb_note()))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_transfers_do_not_raise_the_average_or_external_sort_order() {
        let local = Traffic {
            received: 475069,
            sent: 475069,
            loopback_received: 475069,
            loopback_sent: 475069,
        };
        let mixed = Traffic {
            received: 150,
            sent: 125,
            loopback_received: 50,
            loopback_sent: 25,
        };
        let period = NetworkPeriod {
            covered: std::time::Duration::from_secs(2),
            ..Default::default()
        };
        assert_eq!(average(local, &period), "0 bps");
        assert_eq!(average(mixed, &period), "800 bps");
        assert_eq!(parts(local).map(|part| part.amount), [0., 0.]);
        assert_eq!(parts(mixed).map(|part| part.amount), [100., 100.]);
        for column in [
            Column::Network,
            Column::Received,
            Column::Sent,
            Column::Average,
        ] {
            assert_eq!(compare(local, mixed, column), Ordering::Less);
        }
        for column in [Column::LoopbackReceived, Column::LoopbackSent] {
            assert_eq!(compare(local, mixed, column), Ordering::Greater);
        }
    }
}
