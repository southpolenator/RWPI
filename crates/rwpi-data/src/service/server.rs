//! The service's side: serves [`Privileged`] calls to UIs over the pipe, each
//! client on its own thread with its own [`HostClient`] (its own process
//! handles and share of every trace) and its own shared section for answers.
//!
//! Who is served is decided from each client's token ([`Access`]); a client
//! that sends anything but a valid request is disconnected. A client that stops
//! reading holds up only its own thread.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};

use super::history::HistoryKeeper;
use super::protocol::{
    decode, encode, other_version, read_hello, Answer, Call, Reply, BUILD, VERSION,
};
use crate::collectors::pipe::{ClientIdentity, Connection, Listener};
use crate::collectors::privileged::{Host, HostClient, Privileged};
use crate::collectors::service_control;
use crate::collectors::shm;

/// Clients served at once; more are refused.
pub const MAX_CLIENTS: usize = 4;
/// A client's first shared section; it grows when an answer does not fit.
const INITIAL_SECTION: usize = 1 << 20;
/// A client asks for a memory scan at most this often; sooner requests wait.
/// Scans cost hundreds of milliseconds of CPU, and every client could ask.
const MIN_SCAN_INTERVAL: Duration = Duration::from_secs(1);

/// Whom the service serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Access {
    /// Members of Administrators, elevated or not: they could read the same
    /// data by running RWPI as administrator. Nobody else, whoever installed
    /// the service.
    Administrators,
    /// This user only, administrator or not: for tests, independent of the
    /// account running them.
    #[cfg(test)]
    User(String),
}

impl Access {
    pub fn admits(&self, client: &ClientIdentity) -> bool {
        match self {
            Access::Administrators => client.administrator,
            #[cfg(test)]
            Access::User(user) => *user == client.user,
        }
    }
}

/// Serves clients on `listener` until accepting fails; `history` keeps the
/// charts' history at the background speeds.
pub fn serve(
    mut listener: Listener,
    access: Access,
    host: Host,
    history: Arc<HistoryKeeper>,
) -> anyhow::Result<()> {
    let access = Arc::new(access);
    let active = Arc::new(AtomicUsize::new(0));
    loop {
        let Some(connection) = listener.accept()? else {
            continue;
        };
        let (access, host, active, history) = (
            access.clone(),
            host.clone(),
            active.clone(),
            history.clone(),
        );
        let pid = connection.pid;
        let spawned = std::thread::Builder::new()
            .name(format!("client-{pid}"))
            .spawn(
                move || match serve_client(connection, &access, &host, &active, &history) {
                    Ok(()) => tracing::info!("client {pid} left"),
                    Err(e) => tracing::warn!("client {pid} dropped: {e:#}"),
                },
            );
        if let Err(e) = spawned {
            tracing::error!("cannot serve client {pid}: {e}");
        }
    }
}

/// Counts a served client while alive.
struct Active<'a>(&'a AtomicUsize);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve_client(
    mut connection: Connection,
    access: &Access,
    host: &Host,
    active: &AtomicUsize,
    history: &HistoryKeeper,
) -> anyhow::Result<()> {
    let hello = connection
        .reader
        .read()?
        .context("closed before the handshake")?;
    let version = read_hello(hello).context("not a hello")?;
    if version != VERSION {
        // Told in the handshake's fixed format, so a UI of any version reads it.
        connection.writer.write(&other_version(VERSION))?;
        bail!("refused: protocol version {version}, this service speaks {VERSION}");
    }
    let client = connection.identify()?;
    let mut refuse = |reason: String| -> anyhow::Result<()> {
        connection.writer.write(&encode(&Reply::Refused {
            reason: reason.clone(),
        })?)?;
        bail!("refused: {reason}")
    };
    if !access.admits(&client) {
        return refuse(format!("user {} may not use the RWPI service", client.user));
    }
    if active.fetch_add(1, Ordering::SeqCst) >= MAX_CLIENTS {
        active.fetch_sub(1, Ordering::SeqCst);
        return refuse(format!("{MAX_CLIENTS} clients are connected already"));
    }
    let _active = Active(active);
    tracing::info!(
        "client {} connected (user {}{})",
        client.pid,
        client.user,
        if client.administrator {
            ", administrator"
        } else {
            ""
        }
    );

    let mut section = shm::Writer::create(INITIAL_SECTION)?;
    connection.writer.write(&encode(&Reply::Welcome {
        elevated: host.elevated(),
        build: BUILD.to_string(),
        section: section.share_with(client.pid)?,
        capacity: section.capacity() as u64,
    })?)?;
    let mut privileged = host.client();
    let mut last_scan: Option<Instant> = None;
    while let Some(message) = connection.reader.read()? {
        let call = decode::<Call>(message)?;
        let reply = match answer(&mut privileged, history, &client, call, &mut last_scan) {
            Ok(answer) => {
                let bytes = encode(&answer)?;
                let replaced = if bytes.len() > section.capacity() {
                    section = shm::Writer::create(bytes.len().next_power_of_two())?;
                    Some((section.share_with(client.pid)?, section.capacity() as u64))
                } else {
                    None
                };
                let len = section.write(&[&bytes])?;
                Reply::Answer {
                    len: len as u64,
                    section: replaced,
                }
            }
            Err(e) => Reply::Failed {
                message: format!("{e:#}"),
            },
        };
        connection.writer.write(&encode(&reply)?)?;
    }
    Ok(())
}

/// Whether `client` gets command lines: other users' can hold passwords and
/// tokens, and any program an administrator runs, unelevated, can connect.
/// So only elevated clients do, unless the administrators allowed it for the
/// others (`allowed_unelevated`, [`service_control::COMMAND_LINES_UNELEVATED`]).
/// A client that is not elevated reads its own user's itself.
fn gets_command_lines(client: &ClientIdentity, allowed_unelevated: bool) -> bool {
    client.elevated || allowed_unelevated
}

/// Runs `call` for one client.
fn answer(
    privileged: &mut HostClient,
    history: &HistoryKeeper,
    client: &ClientIdentity,
    call: Call,
    last_scan: &mut Option<Instant>,
) -> anyhow::Result<Answer> {
    Ok(match call {
        Call::OpenProcesses(ids) => Answer::Opened(privileged.open_processes(&ids)?),
        Call::ProcessEnds(ids) => Answer::Ends(privileged.process_ends(&ids)?),
        Call::CloseProcesses(ids) => {
            privileged.close_processes(&ids)?;
            Answer::Done
        }
        Call::SetTrace(trace, on) => Answer::Trace(privileged.set_trace(trace, on)?),
        Call::ProcessEvents => Answer::Events(privileged.process_events()?),
        Call::NetworkTraffic => Answer::Traffic(privileged.network_traffic()?),
        Call::DiskIo => Answer::Disk(privileged.disk_io()?),
        Call::EnergyEvents => Answer::Energy(privileged.energy_events()?),
        Call::GpuAllocations => Answer::Allocations(privileged.gpu_allocations()?),
        Call::KernelMemory => {
            let mut memory = privileged.kernel_memory()?;
            memory.drivers.hide_addresses();
            Answer::KernelMemory(Box::new(memory))
        }
        Call::ThreadDetails(threads) => Answer::Threads(privileged.thread_details(&threads)?),
        Call::CommandLines(ids) => Answer::CommandLines(
            if gets_command_lines(client, service_control::command_lines_unelevated()) {
                privileged.command_lines(&ids)?
            } else {
                vec![None; ids.len()]
            },
        ),
        Call::Scan(request) => {
            if let Some(wait) = last_scan.and_then(|at| MIN_SCAN_INTERVAL.checked_sub(at.elapsed()))
            {
                std::thread::sleep(wait);
            }
            *last_scan = Some(Instant::now());
            Answer::Scan(Box::new(privileged.scan(&request)?))
        }
        Call::ChartHistory => Answer::History(Box::new(history.history())),
        Call::SetBackground(background) => {
            history.set(background)?;
            tracing::info!("background speeds {background:?}");
            Answer::Done
        }
        Call::Settings => Answer::Settings {
            background: history.background(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::{gets_command_lines, Access};
    use crate::collectors::pipe::ClientIdentity;

    fn client(administrator: bool, elevated: bool) -> ClientIdentity {
        ClientIdentity {
            pid: 1,
            user: "S-1-5-21-1-2-3-1001".into(),
            administrator,
            elevated,
        }
    }

    /// Administrators are served, elevated or not; anyone else is refused,
    /// whoever installed the service.
    #[test]
    fn only_administrators_are_served() {
        assert!(Access::Administrators.admits(&client(true, false)));
        assert!(Access::Administrators.admits(&client(true, true)));
        assert!(!Access::Administrators.admits(&client(false, false)));
    }

    /// Command lines go to elevated clients; to the others only when the
    /// administrators allowed it.
    #[test]
    fn command_lines_go_to_elevated_clients_unless_allowed_for_all() {
        assert!(gets_command_lines(&client(true, true), false));
        assert!(!gets_command_lines(&client(true, false), false));
        assert!(gets_command_lines(&client(true, false), true));
    }
}
