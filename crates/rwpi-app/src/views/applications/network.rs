//! Network page: what each application receives and sends, and its sockets
//! (connections, listening ports, UDP endpoints). Lists the applications of the
//! CPU sample taken in the same pass, which the network sample is grouped by.
//! Traffic per application is measured only when running as administrator
//! (Windows reports it to no one else); sockets always.

use std::cmp::Ordering;
use std::net::SocketAddr;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use rwpi_data::model::app_cpu::{AppCpu, AppsCpu, ProcessCpu};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::cpu_period::format_period;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{
    format_throughput, AppsNetwork, ProcessNetwork, Socket, TcpState, Throughput,
};
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row,
    process_label, process_row, small_header, small_row, table_rows, AppIdentity, ApplicationsView,
    Column, ColumnSpec, Part, ProcessIdentity, RowCells, Rows, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
};
use crate::{
    components::{
        tooltip,
        widgets::{heading, kv, muted},
    },
    theme,
};

const COL_RATE: f32 = 96.;
const COL_COUNT: f32 = 80.;
/// Sockets listed in the detail panel.
const DETAIL_SOCKETS: usize = 30;

/// As in the Network view.
const RECEIVED_COLOR: u32 = theme::SERIES[0];
const SENT_COLOR: u32 = theme::SERIES[1];

pub(super) const NETWORK_TOOLTIP: &str = "Data received and sent per second over the \
                                          last update, TCP and UDP, loopback included.";
const RECEIVED_TOOLTIP: &str = "Data received per second over the last update.";
const SENT_TOOLTIP: &str = "Data sent per second over the last update.";
const CONNECTIONS_TOOLTIP: &str = "Open TCP connections, including those being set \
                                   up or closed.";
const LISTENING_TOOLTIP: &str = "TCP ports it accepts connections on.";
const UDP_TOOLTIP: &str = "UDP endpoints: sockets it sends or receives datagrams on \
                           (DNS, QUIC, streaming, discovery).";

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// The network use of `processes` (indices into `cpu.processes`).
pub(super) fn use_of(cpu: &AppsCpu, network: &AppsNetwork, processes: &[usize]) -> ProcessNetwork {
    let ids: Vec<ProcessId> = processes
        .iter()
        .map(|&i| instance(&cpu.processes[i]))
        .collect();
    network.sum(&ids)
}

/// Compares two uses by `column`, smallest first.
fn compare(a: &ProcessNetwork, b: &ProcessNetwork, column: Column) -> Ordering {
    let rate = |n: &ProcessNetwork, f: fn(Throughput) -> f64| n.throughput.map_or(0., f);
    match column {
        Column::Received => rate(a, |t| t.received).total_cmp(&rate(b, |t| t.received)),
        Column::Sent => rate(a, |t| t.sent).total_cmp(&rate(b, |t| t.sent)),
        Column::Listening => a.counts.listening.cmp(&b.counts.listening),
        Column::Udp => a.counts.udp.cmp(&b.counts.udp),
        Column::Connections => a.counts.connections.cmp(&b.counts.connections),
        _ => rate(a, Throughput::total)
            .total_cmp(&rate(b, Throughput::total))
            .then(a.counts.connections.cmp(&b.counts.connections)),
    }
}

/// The CPU sample's applications with the network sample of the same pass.
struct Source<'a> {
    cpu: &'a AppsCpu,
    /// Network use of each application, in `cpu.apps` order.
    apps: Vec<ProcessNetwork>,
    /// Network use of each process, in `cpu.processes` order.
    processes: Vec<ProcessNetwork>,
}

impl<'a> Source<'a> {
    fn new(cpu: &'a AppsCpu, network: &AppsNetwork) -> Self {
        Self {
            cpu,
            apps: cpu
                .apps
                .iter()
                .map(|app| use_of(cpu, network, &app.processes))
                .collect(),
            processes: cpu
                .processes
                .iter()
                .map(|p| network.sum(&[instance(p)]))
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
            column => compare(&self.apps[a], &self.apps[b], column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(&self.processes[a], &self.processes[b], column)
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (cpu, network) = (view.cpu.as_ref()?, view.network.as_ref()?);
    Some(table_rows(
        &Source::new(cpu, network),
        view.filter,
        &view.query,
        sort,
        &view.expanded,
        selected,
    ))
}

/// The columns; traffic only where it is measured (elevated).
pub(super) fn columns(traffic: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![col(Column::Processes, "Proc.", super::COL_PROCESSES)];
    if traffic {
        columns.extend([
            col(Column::Network, "Total", COL_RATE).tip(NETWORK_TOOLTIP),
            col(Column::Received, "Received", COL_RATE).tip(RECEIVED_TOOLTIP),
            col(Column::Sent, "Sent", COL_RATE).tip(SENT_TOOLTIP),
        ]);
    }
    columns.extend([
        col(Column::Connections, "TCP conn.", COL_COUNT).tip(CONNECTIONS_TOOLTIP),
        col(Column::Listening, "Listening", COL_COUNT).tip(LISTENING_TOOLTIP),
        col(Column::Udp, "UDP", COL_COUNT).tip(UDP_TOOLTIP),
    ]);
    columns
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    let (Some(cpu), Some(network)) = (&view.cpu, &view.network) else {
        return lines;
    };
    let all: Vec<usize> = (0..cpu.processes.len()).collect();
    let total = use_of(cpu, network, &all);
    let counts = total.counts;
    let mut summary = format!(
        "{} TCP connections ({} established) · {} listening · {} UDP endpoints",
        format_count(counts.connections.into()),
        format_count(counts.established.into()),
        format_count(counts.listening.into()),
        format_count(counts.udp.into()),
    );
    if network.orphaned > 0 {
        summary.push_str(&format!(
            " · {} closed connections owned by no process (waiting out TIME_WAIT)",
            format_count(network.orphaned.into())
        ));
    }
    let short = format!(
        "{} TCP connections · {} UDP endpoints",
        format_count(counts.connections.into()),
        format_count(counts.udp.into()),
    );
    lines.push(Note::info(summary, short));
    match total.throughput {
        Some(t) => {
            let mut line = format!(
                "Processes received {} and sent {} over the {} since the refresh before",
                format_throughput(t.received),
                format_throughput(t.sent),
                format_period(network.interval),
            );
            let unseen = network.unattributed.total();
            if unseen > 0. {
                line.push_str(&format!(
                    "; {} by processes that started and exited between refreshes",
                    format_throughput(unseen)
                ));
            }
            line.push_str(
                ". Loopback traffic is included; the Network view counts only what the \
                 adapters carry.",
            );
            let short = format!(
                "In {}, out {}",
                format_throughput(t.received),
                format_throughput(t.sent),
            );
            lines.push(Note::info(line, short));
            lines.push(Note::legend(&[
                ("Received", RECEIVED_COLOR),
                ("Sent", SENT_COLOR),
            ]));
        }
        None if view.elevated => {
            let text = "Traffic per application could not be measured (the event trace did \
                        not start; see the log).";
            lines.push(Note::warning(muted(text), text, "Traffic not measured"));
        }
        None => lines.push(
            view.restart_note(
                "Windows reports how much each application sends and receives only to \
             administrators, so only sockets are shown. "
                    .into(),
                "to see traffic per application.",
                "Traffic needs administrator rights",
                cx,
            ),
        ),
    }
    lines
}

fn parts(n: &ProcessNetwork) -> [Part; 2] {
    let t = n.throughput.unwrap_or_default();
    [
        Part {
            color: RECEIVED_COLOR,
            amount: t.received,
        },
        Part {
            color: SENT_COLOR,
            amount: t.sent,
        },
    ]
}

/// "–" where traffic is not measured.
fn rate(n: &ProcessNetwork, f: fn(Throughput) -> f64) -> String {
    n.throughput
        .map_or_else(|| "–".into(), |t| format_throughput(f(t)))
}

fn cells(row: RowCells, n: &ProcessNetwork, traffic: bool, height: f32) -> RowCells {
    let c = n.counts;
    row.when(traffic, |row| {
        row.child(cell(rate(n, Throughput::total)).font_weight(FontWeight::SEMIBOLD))
            .child(cell(rate(n, |t| t.received)))
            .child(cell(rate(n, |t| t.sent)))
    })
    .child(
        cell(format_count(c.connections.into()))
            .when(!traffic, |d| d.font_weight(FontWeight::SEMIBOLD)),
    )
    .child(cell(format_count(c.listening.into())))
    .child(cell(format_count(c.udp.into())))
    .when(traffic, |row| {
        row.child(bar_cell(composition_bar(&parts(n), px(height))))
    })
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (cpu, network) = (view.cpu.as_ref()?, view.network.as_ref()?);
    let traffic = network.traffic;
    Some(match row {
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            let n = use_of(cpu, network, &app.processes);
            cells(view.app_row(i, app.into(), cx), &n, traffic, 8.)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            let n = network.sum(&[instance(p)]);
            cells(row, &n, traffic, 6.)
        }
        TableRow::Exited { app } => {
            let app = cpu.apps.get(app)?;
            let exited: Vec<usize> = app
                .processes
                .iter()
                .copied()
                .filter(|&i| cpu.processes[i].exit.is_some())
                .collect();
            let images: Vec<&str> = exited
                .iter()
                .map(|&i| cpu.processes[i].name.as_str())
                .collect();
            let n = use_of(cpu, network, &exited);
            cells(exited_row(i, &images), &n, traffic, 6.)
        }
    })
}

/// "1.2.3.4:443", "[2001:db8::1]:443"; a zero address as "*".
fn endpoint(address: SocketAddr) -> String {
    if address.ip().is_unspecified() {
        format!("*:{}", address.port())
    } else {
        address.to_string()
    }
}

/// A socket in the detail panel: what it is connected to or listens on, its
/// state and the process owning it.
struct SocketRow<'a> {
    socket: Socket,
    process: &'a ProcessCpu,
}

impl SocketRow<'_> {
    /// Established connections first, then others, listeners and UDP last.
    fn rank(&self) -> (u8, String) {
        let rank = match self.socket {
            Socket::Tcp {
                state: TcpState::Established,
                ..
            } => 0,
            Socket::Tcp {
                state: TcpState::Listen,
                ..
            } => 2,
            Socket::Tcp { .. } => 1,
            Socket::Udp { .. } => 3,
        };
        (rank, self.label())
    }

    fn label(&self) -> String {
        match self.socket {
            Socket::Tcp {
                remote,
                state: TcpState::Listen,
                local,
            } if remote.ip().is_unspecified() => format!("TCP {}", endpoint(local)),
            Socket::Tcp { remote, .. } => endpoint(remote),
            Socket::Udp { local } => format!("UDP {}", endpoint(local)),
        }
    }

    fn state(&self) -> &'static str {
        match self.socket {
            Socket::Tcp { state, .. } => state.label(),
            Socket::Udp { .. } => "Open",
        }
    }

    fn tooltip(&self) -> String {
        let local = self.socket.local();
        let what = match self.socket {
            Socket::Tcp { remote, state, .. } if state != TcpState::Listen => format!(
                "TCP {} → {} · {}",
                endpoint(local),
                endpoint(remote),
                state.label()
            ),
            Socket::Tcp { .. } => format!("TCP, listening on {}", endpoint(local)),
            Socket::Udp { .. } => format!("UDP on {}", endpoint(local)),
        };
        format!("{what}\n{} · PID {}", self.process.name, self.process.pid)
    }
}

/// A process's row in the detail panel: its traffic and sockets where traffic is
/// measured, else its sockets by kind.
fn process_figures(n: &ProcessNetwork) -> [String; 3] {
    let c = n.counts;
    match n.throughput {
        Some(_) => [
            rate(n, |t| t.received),
            rate(n, |t| t.sent),
            format_count((c.connections + c.listening + c.udp).into()),
        ],
        None => [c.connections, c.listening, c.udp].map(|count| format_count(count.into())),
    }
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (cpu, network) = (view.cpu.as_ref()?, view.network.as_ref()?);
    let app: &AppCpu = cpu.app(key)?;
    let n = use_of(cpu, network, &app.processes);
    let c = n.counts;

    let mut processes: Vec<(&ProcessCpu, ProcessNetwork)> = app
        .processes
        .iter()
        .map(|&i| {
            let p = &cpu.processes[i];
            (p, network.sum(&[instance(p)]))
        })
        .collect();
    processes.sort_by(|a, b| compare(&b.1, &a.1, Column::Network));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, n)| small_row(process_label(&(*p).into()), process_figures(n)))
        .collect();

    let mut sockets: Vec<SocketRow> = processes
        .iter()
        .flat_map(|(p, _)| {
            network
                .processes
                .get(&instance(p))
                .into_iter()
                .flat_map(|pn| pn.sockets.iter())
                .map(move |&socket| SocketRow { socket, process: p })
        })
        .collect();
    sockets.sort_by_key(SocketRow::rank);
    let more_sockets = sockets.len().saturating_sub(DETAIL_SOCKETS);
    let socket_rows = sockets
        .iter()
        .take(DETAIL_SOCKETS)
        .enumerate()
        .map(|(i, s)| {
            div()
                .id(("socket", i))
                .tooltip(tooltip::text(s.tooltip()))
                .child(small_row(
                    s.label(),
                    [
                        s.state().to_owned(),
                        s.process.pid.to_string(),
                        String::new(),
                    ],
                ))
        });

    let figures = match n.throughput {
        Some(t) => div()
            .flex()
            .gap_8()
            .child(big_number("Received", format_throughput(t.received)))
            .child(big_number("Sent", format_throughput(t.sent))),
        None => div()
            .flex()
            .gap_8()
            .child(big_number(
                "TCP connections",
                format_count(c.connections.into()),
            ))
            .child(big_number("Listening", format_count(c.listening.into()))),
    };
    let share = |label: &'static str, color: u32, amount: f64| {
        (label, Part { color, amount }, format_throughput(amount))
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
            .child(figures)
            .when_some(n.throughput, |d, t| {
                d.child(heading("Received and sent"))
                    .child(breakdown_detail(
                        &[
                            share("Received", RECEIVED_COLOR, t.received),
                            share("Sent", SENT_COLOR, t.sent),
                        ],
                        t.total(),
                    ))
                    .child(muted(format!(
                        "{} received and {} sent over the {} since the refresh before.",
                        format_bytes(n.traffic.received),
                        format_bytes(n.traffic.sent),
                        format_period(network.interval),
                    )))
            })
            .child(heading("Sockets"))
            .child(kv(
                "TCP connections",
                format!(
                    "{} ({} established)",
                    format_count(c.connections.into()),
                    format_count(c.established.into())
                ),
            ))
            .child(kv("Listening TCP ports", format_count(c.listening.into())))
            .child(kv("UDP endpoints", format_count(c.udp.into())))
            .child(heading("Processes"))
            .child(small_header(
                "Process",
                if network.traffic {
                    ["Received", "Sent", "Sockets"]
                } else {
                    ["TCP conn.", "Listening", "UDP"]
                },
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .child(heading("Connections and ports"))
            .child(small_header(
                "Remote end, or local port",
                ["State", "PID", ""],
            ))
            .children(socket_rows)
            .when(sockets.is_empty(), |d| d.child(muted("No open sockets.")))
            .when(more_sockets > 0, |d| {
                d.child(muted(format!("{more_sockets} more sockets")))
            })
            .child(muted(
                "Remote ends are shown as addresses; names would need a DNS lookup \
                 for each.",
            ))
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(
                    "File sharing (SMB) and other kernel-mode network clients run in \
                     the System process.",
                ))
            }),
    )
}
