//! The service's side: serves [`Privileged`] calls to UIs over the pipe, each
//! client on its own thread with its own [`HostClient`] (its own process
//! handles and share of every trace) and its own shared section for answers.
//!
//! Who is served is decided from each client's token ([`Access`]); a client
//! that sends anything but a valid request is disconnected. A client that stops
//! reading holds up only its own thread.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};

use super::history::HistoryKeeper;
use super::open_files;
use super::protocol::{
    decode, encode, other_version, read_hello, Answer, Call, Reply, BUILD, VERSION,
};
use crate::collectors::pipe::{ClientIdentity, Connection, Listener};
use crate::collectors::privileged::{Host, HostClient, Privileged};
use crate::collectors::service_control;
use crate::collectors::shm;

/// Client processes (UIs) served at once; a further one is refused.
pub const MAX_CLIENT_PROCESSES: usize = 4;
/// Connections one client process may hold at once; a further one is
/// refused. Applications, process history, kernel memory and a transient
/// settings, history or open files request may all be active together.
pub const MAX_CONNECTIONS_PER_PROCESS: usize = 4;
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
    let admission = Arc::new(Admission::default());
    loop {
        let Some(connection) = listener.accept()? else {
            continue;
        };
        let (access, host, admission, history) = (
            access.clone(),
            host.clone(),
            admission.clone(),
            history.clone(),
        );
        let pid = connection.pid;
        let spawned = std::thread::Builder::new()
            .name(format!("client-{pid}"))
            .spawn(
                move || match serve_client(connection, &access, &host, &admission, &history) {
                    Ok(()) => tracing::info!("client {pid} left"),
                    Err(e) => tracing::warn!("client {pid} dropped: {e:#}"),
                },
            );
        if let Err(e) = spawned {
            tracing::error!("cannot serve client {pid}: {e}");
        }
    }
}

/// The connections served, per client process: at most
/// [`MAX_CLIENT_PROCESSES`] processes with at most
/// [`MAX_CONNECTIONS_PER_PROCESS`] connections each.
#[derive(Default)]
struct Admission {
    connections: Mutex<HashMap<u32, usize>>,
    files: open_files::Queue,
}

impl Admission {
    /// Admits a connection of process `pid`, counted until the result is
    /// dropped; why not, if it is refused.
    fn admit(&self, pid: u32) -> Result<Admitted<'_>, String> {
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        match connections.get(&pid).copied() {
            Some(n) if n >= MAX_CONNECTIONS_PER_PROCESS => {
                return Err(format!(
                    "process {pid} has {MAX_CONNECTIONS_PER_PROCESS} connections already"
                ))
            }
            None if connections.len() >= MAX_CLIENT_PROCESSES => {
                return Err(format!(
                    "{MAX_CLIENT_PROCESSES} client processes are connected already"
                ))
            }
            _ => *connections.entry(pid).or_default() += 1,
        }
        Ok(Admitted {
            admission: self,
            pid,
        })
    }
}

/// A connection counted in its [`Admission`] while alive.
struct Admitted<'a> {
    admission: &'a Admission,
    pid: u32,
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        let mut connections = self
            .admission
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = connections.get_mut(&self.pid) {
            *n -= 1;
            if *n == 0 {
                connections.remove(&self.pid);
            }
        }
    }
}

fn serve_client(
    mut connection: Connection,
    access: &Access,
    host: &Host,
    admission: &Admission,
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
    // The process the pipe reports, not one the client names: a client cannot
    // spread its connections over other processes' quotas.
    let _admitted = match admission.admit(client.pid) {
        Ok(admitted) => admitted,
        Err(reason) => return refuse(reason),
    };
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
    let mut pending_files = None;
    while let Some(message) = connection.reader.read()? {
        let call = decode::<Call>(message)?;
        let reply = match answer(
            &mut privileged,
            history,
            &client,
            call,
            &mut last_scan,
            || admission.files.poll(&mut pending_files),
        ) {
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
    files: impl FnOnce() -> anyhow::Result<Option<crate::model::open_files::Snapshot>>,
) -> anyhow::Result<Answer> {
    Ok(match call {
        Call::OpenProcesses(ids) => Answer::Opened(privileged.open_processes(&ids)?),
        Call::ProcessAccounts(ids) => Answer::ProcessAccounts(privileged.process_accounts(&ids)?),
        Call::ProcessEnds(ids) => Answer::Ends(privileged.process_ends(&ids)?),
        Call::CloseProcesses(ids) => {
            privileged.close_processes(&ids)?;
            Answer::Done
        }
        Call::SetTrace(trace, on) => Answer::Trace(privileged.set_trace(trace, on)?),
        Call::ProcessEvents => Answer::Events(privileged.process_events()?),
        Call::NetworkTraffic => Answer::Traffic(privileged.network_traffic()?),
        Call::DiskIo => Answer::Disk(privileged.disk_io()?),
        Call::FileIo => Answer::Files(Box::new(privileged.file_io()?)),
        Call::OpenFiles => Answer::OpenFiles(files()?),
        Call::CacheMisses => Answer::CacheMisses(privileged.cache_misses()?),
        Call::EnergyEvents => Answer::Energy(privileged.energy_events()?),
        Call::GpuAllocations => Answer::Allocations(privileged.gpu_allocations()?),
        Call::BeginProfile(id) => {
            privileged.begin_profile(id)?;
            Answer::Done
        }
        Call::EndProfile => Answer::Profile(Box::new(privileged.end_profile()?)),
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
        Call::ProcessHistory(mut ids, application, window) => {
            anyhow::ensure!(ids.len() <= 4096, "too many process instances");
            ids.sort_unstable();
            ids.dedup();
            Answer::ProcessHistory(history.process_history(&ids, application.as_deref(), window))
        }
        Call::SetBackground(background) => {
            anyhow::ensure!(
                client.elevated,
                "changing service settings requires elevation"
            );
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
    use super::{
        gets_command_lines, Access, Admission, Admitted, MAX_CLIENT_PROCESSES,
        MAX_CONNECTIONS_PER_PROCESS,
    };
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

    #[test]
    fn only_elevated_clients_can_change_recording_settings() {
        use super::{answer, Answer, Call, HistoryKeeper, Host};
        use crate::service::history::Background;

        let history = HistoryKeeper::new();
        let mut host = Host::new().client();
        let mut call = |elevated, request| {
            answer(
                &mut host,
                &history,
                &client(true, elevated),
                request,
                &mut None,
                || unreachable!(),
            )
        };
        let settings = Background {
            process_window: crate::model::process_history::Window::Hour,
            ..Background::OFF
        };
        assert!(matches!(
            call(true, Call::SetBackground(settings)),
            Ok(Answer::Done)
        ));
        assert!(call(false, Call::SetBackground(Background::OFF)).is_err());
        assert!(
            matches!(call(false, Call::Settings), Ok(Answer::Settings { background }) if background == settings)
        );
    }

    /// Command lines go to elevated clients; to the others only when the
    /// administrators allowed it.
    #[test]
    fn command_lines_go_to_elevated_clients_unless_allowed_for_all() {
        assert!(gets_command_lines(&client(true, true), false));
        assert!(!gets_command_lines(&client(true, false), false));
        assert!(gets_command_lines(&client(true, false), true));
    }

    /// Up to the limit of processes, each with up to its limit of
    /// connections; a process that left makes room for another.
    #[test]
    fn admits_processes_and_connections_up_to_their_limits() {
        let admission = Admission::default();
        let pids: Vec<u32> = (1..=MAX_CLIENT_PROCESSES as u32).collect();
        let mut held: Vec<Vec<Admitted>> = pids
            .iter()
            .map(|&pid| {
                (0..MAX_CONNECTIONS_PER_PROCESS)
                    .map(|_| admission.admit(pid).expect("within the limits"))
                    .collect()
            })
            .collect();
        assert!(admission.admit(pids[0]).is_err(), "one connection too many");
        let newcomer = 100;
        assert!(admission.admit(newcomer).is_err(), "one process too many");

        held[0].pop();
        assert!(
            admission.admit(newcomer).is_err(),
            "the process is still there"
        );
        let again = admission.admit(pids[0]).expect("its connection's place");
        drop(again);
        held[0].clear();
        let _newcomer = admission.admit(newcomer).expect("the process left");
        assert!(
            admission.admit(pids[0]).is_err(),
            "now that one is too many"
        );
    }
}
