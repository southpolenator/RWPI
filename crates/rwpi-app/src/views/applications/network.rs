//! Network page: what each application receives and sends, and its sockets
//! (connections, listening ports, UDP endpoints). Lists the applications of the
//! CPU sample taken in the same pass, which the network sample is grouped by.
//! Traffic per application is measured only when running as administrator
//! (Windows reports it to no one else); sockets always.

use crate::i18n as tr;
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
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, composition_bar,
    exited_row, process_label, small_header, small_row, AppIdentity, ApplicationsView, Column,
    ColumnSpec, Part, ProcessIdentity, RowCells, Rows, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::{
        tooltip,
        widgets::{heading, kv, muted},
    },
    theme,
};

const COL_RATE: f32 = 96.;
pub(super) const COL_LOOPBACK: f32 = 108.;
const COL_COUNT: f32 = 80.;
/// Sockets listed in the detail panel.
const DETAIL_SOCKETS: usize = 30;

/// As in the Network view.
const RECEIVED_COLOR: u32 = theme::SERIES[0];
const SENT_COLOR: u32 = theme::SERIES[1];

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
        // Every process in this sample has the same interval.
        Column::LoopbackReceived => a
            .traffic
            .loopback_received
            .cmp(&b.traffic.loopback_received),
        Column::LoopbackSent => a.traffic.loopback_sent.cmp(&b.traffic.loopback_sent),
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let (cpu, network) = (view.cpu.as_ref()?, view.network.as_ref()?);
    Some(view.table_rows(&Source::new(cpu, network)))
}

/// The columns; traffic only where it is measured (elevated).
pub(super) fn columns(traffic: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![col(Column::Processes, tr::proc(), super::COL_PROCESSES)];
    if traffic {
        columns.extend([
            col(Column::Network, tr::total(), COL_RATE).tip(tr::network_tip()),
            col(Column::Received, tr::received(), COL_RATE).tip(tr::received_tip()),
            col(Column::Sent, tr::sent(), COL_RATE).tip(tr::sent_tip()),
            col(
                Column::LoopbackReceived,
                tr::loopback_received(),
                COL_LOOPBACK,
            )
            .tip(tr::loopback_received_tip()),
            col(Column::LoopbackSent, tr::loopback_sent(), COL_LOOPBACK)
                .tip(tr::loopback_sent_tip()),
        ]);
    }
    columns.extend([
        col(Column::Connections, tr::tcp_conn(), COL_COUNT).tip(tr::connections_tip()),
        col(Column::Listening, tr::listening(), COL_COUNT).tip(tr::listening_tip()),
        col(Column::Udp, "UDP", COL_COUNT).tip(tr::udp_tip()),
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
    let mut summary = tr::socket_totals(
        format_count(counts.connections.into()),
        format_count(counts.established.into()),
        format_count(counts.listening.into()),
        format_count(counts.udp.into()),
    );
    if network.orphaned > 0 {
        summary.push_str(&tr::closed_connections(format_count(
            network.orphaned.into(),
        )));
    }
    let short = tr::tcp_connections_udp_endpoints(
        format_count(counts.connections.into()),
        format_count(counts.udp.into()),
    );
    lines.push(Note::info(summary, short));
    match total.throughput {
        Some(t) => {
            let mut line = tr::process_traffic(
                format_throughput(t.received),
                format_throughput(t.sent),
                format_period(network.interval),
            );
            let unseen = network.unattributed.total();
            if unseen > 0. {
                line.push_str(&tr::unseen_traffic(format_throughput(unseen)));
            }
            line.push_str(tr::loopback_note());
            let short = tr::in_out(format_throughput(t.received), format_throughput(t.sent));
            lines.push(Note::info(line, short));
            lines.push(Note::legend(&[
                (tr::received(), RECEIVED_COLOR),
                (tr::sent(), SENT_COLOR),
            ]));
        }
        None if view.elevated => {
            let text = tr::traffic_unavailable();
            lines.push(Note::warning(muted(text), text, tr::traffic_not_measured()));
        }
        None => lines.push(view.restart_note(
            tr::traffic_admin_note().into(),
            tr::to_see_traffic_per_application(),
            tr::traffic_needs_administrator_rights(),
            cx,
        )),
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

fn cells(row: RowCells, n: &ProcessNetwork, network: &AppsNetwork, height: f32) -> RowCells {
    let traffic = network.traffic;
    let c = n.counts;
    row.when(traffic, |row| {
        let local = n.traffic.loopback_rate(network.interval);
        row.child(cell(rate(n, Throughput::total)).font_weight(FontWeight::SEMIBOLD))
            .child(cell(rate(n, |t| t.received)))
            .child(cell(rate(n, |t| t.sent)))
            .child(cell(format_throughput(local.received)))
            .child(cell(format_throughput(local.sent)))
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
    Some(match row {
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&cpu.apps);
            cells(row, &use_of(cpu, network, &ids), network, 8.)
        }
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            let n = use_of(cpu, network, &app.processes);
            cells(view.app_row(i, app.into(), cx), &n, network, 8.)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = view.process_row(i, p.into(), cpu.apps.get(app)?.into());
            let n = network.sum(&[instance(p)]);
            cells(row, &n, network, 6.)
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
            cells(exited_row(i, &images), &n, network, 6.)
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
            Socket::Tcp { state, .. } => tr::tcp_state(state),
            Socket::Udp { .. } => tr::open(),
        }
    }

    fn tooltip(&self) -> String {
        let local = self.socket.local();
        let what = match self.socket {
            Socket::Tcp { remote, state, .. } if state != TcpState::Listen => format!(
                "TCP {} → {} · {}",
                endpoint(local),
                endpoint(remote),
                tr::tcp_state(state)
            ),
            Socket::Tcp { .. } => tr::tcp_listening_on(endpoint(local)),
            Socket::Udp { .. } => tr::udp_on(endpoint(local)),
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
        Some(t) => big_numbers()
            .child(big_number(tr::received(), format_throughput(t.received)))
            .child(big_number(tr::sent(), format_throughput(t.sent))),
        None => big_numbers()
            .child(big_number(
                tr::tcp_connections(),
                format_count(c.connections.into()),
            ))
            .child(big_number(
                tr::listening(),
                format_count(c.listening.into()),
            )),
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
                let local = n.traffic.loopback_rate(network.interval);
                d.child(heading(tr::received_and_sent()))
                    .child(breakdown_detail(
                        &[
                            share(tr::received(), RECEIVED_COLOR, t.received),
                            share(tr::sent(), SENT_COLOR, t.sent),
                        ],
                        t.total(),
                    ))
                    .child(kv(
                        tr::loopback_received(),
                        format_throughput(local.received),
                    ))
                    .child(kv(tr::loopback_sent(), format_throughput(local.sent)))
                    .child(muted(tr::traffic_interval(
                        format_bytes(n.traffic.external_received()),
                        format_bytes(n.traffic.external_sent()),
                        format_period(network.interval),
                    )))
            })
            .child(heading(tr::sockets()))
            .child(kv(
                tr::tcp_connections(),
                tr::established(
                    format_count(c.connections.into()),
                    format_count(c.established.into()),
                ),
            ))
            .child(kv(
                tr::listening_tcp_ports(),
                format_count(c.listening.into()),
            ))
            .child(kv(tr::udp_endpoints(), format_count(c.udp.into())))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                if network.traffic {
                    [tr::received(), tr::sent(), tr::sockets()]
                } else {
                    [tr::tcp_conn(), tr::listening(), "UDP"]
                },
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .child(heading(tr::connections_and_ports()))
            .child(small_header(
                tr::remote_end_or_local_port(),
                [tr::state(), "PID", ""],
            ))
            .children(socket_rows)
            .when(sockets.is_empty(), |d| {
                d.child(muted(tr::no_open_sockets()))
            })
            .when(more_sockets > 0, |d| {
                d.child(muted(tr::more_sockets(more_sockets)))
            })
            .child(muted(tr::remote_addresses_note()))
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(tr::smb_note()))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::network::{apps_network, Traffic};

    #[test]
    fn a_transfer_between_two_processes_in_one_app_only_appears_in_loopback_columns() {
        let bytes = 158_000;
        let traffic = [
            (
                1,
                Traffic {
                    sent: bytes,
                    loopback_sent: bytes,
                    ..Traffic::default()
                },
            ),
            (
                2,
                Traffic {
                    received: bytes,
                    loopback_received: bytes,
                    ..Traffic::default()
                },
            ),
        ]
        .into();
        let id = |pid| ProcessId {
            pid,
            create_time: 1,
        };
        let sample = apps_network(
            |pid| Some(id(pid)),
            &[],
            Some(&traffic),
            std::time::Duration::from_secs(5),
        );
        let app = sample.sum(&[id(1), id(2)]);
        assert_eq!(rate(&app, Throughput::total), "0 bps");
        assert_eq!(rate(&app, |t| t.received), "0 bps");
        assert_eq!(rate(&app, |t| t.sent), "0 bps");
        let local = app.traffic.loopback_rate(sample.interval);
        assert_eq!(format_throughput(local.received), "253 Kbps");
        assert_eq!(format_throughput(local.sent), "253 Kbps");
        assert_eq!(parts(&app).map(|part| part.amount), [0., 0.]);
        let sender = sample.sum(&[id(1)]);
        let receiver = sample.sum(&[id(2)]);
        assert_eq!(
            compare(&sender, &receiver, Column::LoopbackSent),
            Ordering::Greater
        );
        assert_eq!(
            compare(&sender, &receiver, Column::LoopbackReceived),
            Ordering::Less
        );
    }
}
