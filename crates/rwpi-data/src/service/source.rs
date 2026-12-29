//! Where the UI's privileged calls go: the RWPI service when it is installed
//! and answers, else this process (unelevated, unless the UI is). If the
//! service goes away, the calls carry on here; after the user installs,
//! starts or stops it, [`SourceHandle::reconnect`] has the next pass try it
//! again (`Privileged::settle`).
//!
//! Process handles and trace subscriptions live where the calls ran, so a
//! switch changes [`Privileged::generation`]: the collectors open their
//! processes and start their traces again in the new place.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::client::{CallFailed, ServiceClient};
use crate::collectors::pipe::PIPE_NAME;
use crate::collectors::privileged::{
    HostClient, Privileged, ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail, ThreadQuery, Trace,
};
use crate::collectors::service_control::{self, Status};
use crate::model::attribution::Attribution;
use crate::model::disk::DiskBytes;
use crate::model::gpu::GpuAllocation;
use crate::model::kernel::KernelMemory;
use crate::model::network::Traffic;
use crate::model::power::EnergyEvent;
use crate::model::process_map::ProcessId;

/// With this environment variable set, the UI also uses a service it did not
/// find installed: `rwpi-service --console`, run from an administrator
/// terminal while developing. Without it, the pipe's server must be the
/// installed service's process.
pub const CONSOLE_SERVICE_VARIABLE: &str = "RWPI_SERVICE_CONSOLE";

/// Where the calls run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// In this process.
    Local { elevated: bool },
    /// In the RWPI service, process `pid`; with `other_build`, one built from other
    /// code than this UI (usable, but to be updated).
    Service {
        pid: u32,
        elevated: bool,
        other_build: bool,
    },
}

impl Origin {
    /// The calls run with administrator rights.
    pub fn elevated(self) -> bool {
        match self {
            Origin::Local { elevated } | Origin::Service { elevated, .. } => elevated,
        }
    }
}

struct Shared {
    origin: Mutex<Origin>,
    reconnect: AtomicBool,
}

/// What the UI sees of a [`Source`] that runs on a worker thread.
#[derive(Clone)]
pub struct SourceHandle {
    shared: Arc<Shared>,
}

impl Default for SourceHandle {
    fn default() -> Self {
        Self::new()
    }
}

impl SourceHandle {
    /// Calls in this process until a [`Source`] started with this handle has
    /// connected to the service.
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                origin: Mutex::new(Origin::Local {
                    elevated: crate::collectors::elevation::is_elevated(),
                }),
                reconnect: AtomicBool::new(false),
            }),
        }
    }

    pub fn origin(&self) -> Origin {
        *self
            .shared
            .origin
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the next call try the service again (it was just installed,
    /// started or stopped), without starting it.
    pub fn reconnect(&self) {
        self.shared.reconnect.store(true, Ordering::SeqCst);
    }
}

/// Connects to the service ([`connect_installed`], or a test's), starting it
/// if stopped when told to.
type Connector = Box<dyn Fn(bool) -> anyhow::Result<Option<ServiceClient>> + Send>;

/// The calls, in the service or here.
pub struct Source {
    service: Option<ServiceClient>,
    local: HostClient,
    shared: Arc<Shared>,
    generation: u64,
    connector: Connector,
}

/// Connects to the installed service; `None` when it is not installed, does
/// not answer, or is stopped and not to be started. With `start`, a stopped
/// service is started: a UI starting up within the minutes after logon,
/// before Windows' delayed start, gets it at once. Reconnecting must not
/// start it, or Settings' Stop would be undone at once.
pub fn connect_installed(start: bool) -> anyhow::Result<Option<ServiceClient>> {
    let pid = match service_control::status()? {
        Status::Running { pid } => Some(pid),
        Status::Stopped if !start => return Ok(None),
        Status::Stopped => match service_control::start() {
            Ok(pid) => Some(pid),
            Err(e) => {
                tracing::info!("the RWPI service is stopped and could not be started: {e:#}");
                return Ok(None);
            }
        },
        Status::Changing => return Ok(None),
        Status::NotInstalled if std::env::var_os(CONSOLE_SERVICE_VARIABLE).is_some() => None,
        Status::NotInstalled => return Ok(None),
    };
    ServiceClient::connect(PIPE_NAME, pid)
}

/// Runs `f` with a connection to the installed service if it is running (or,
/// with [`CONSOLE_SERVICE_VARIABLE`] set, to a console service); `None`
/// otherwise. Unlike [`connect_installed`], it never starts the service.
pub fn with_running_service<T>(
    f: impl FnOnce(&mut ServiceClient) -> anyhow::Result<T>,
) -> anyhow::Result<Option<T>> {
    let pid = match service_control::status()? {
        Status::Running { pid } => Some(pid),
        Status::NotInstalled if std::env::var_os(CONSOLE_SERVICE_VARIABLE).is_some() => None,
        _ => return Ok(None),
    };
    match ServiceClient::connect(PIPE_NAME, pid)? {
        Some(mut service) => f(&mut service).map(Some),
        None => Ok(None),
    }
}

/// With this environment variable set, tests make their privileged calls in
/// the installed RWPI service ([`privileged_for_tests`]), so the tests that
/// check what needs administrator rights check the service's paths, from an
/// unelevated test process.
pub const TEST_THROUGH_SERVICE_VARIABLE: &str = "RWPI_TEST_THROUGH_SERVICE";

/// Where a test's privileged calls run: the installed service with
/// [`TEST_THROUGH_SERVICE_VARIABLE`] set (an error if it does not answer, so a
/// check meant for the service never passes in this process instead), else
/// this process.
pub fn privileged_for_tests() -> anyhow::Result<Box<dyn Privileged>> {
    use anyhow::Context;
    if std::env::var_os(TEST_THROUGH_SERVICE_VARIABLE).is_none() {
        return Ok(Box::new(
            crate::collectors::privileged::Host::new().client(),
        ));
    }
    let service = connect_installed(true)?.with_context(|| {
        format!("{TEST_THROUGH_SERVICE_VARIABLE} is set, but the RWPI service does not answer")
    })?;
    if service.other_build() {
        tracing::warn!("the RWPI service is another build: its code is tested, not this one's");
    }
    Ok(Box::new(service))
}

/// What a UI learns from the installed service at startup.
pub struct InstalledService {
    /// The service runs other code than this UI ([`ServiceClient::other_build`]).
    pub other_build: bool,
    /// The charts' history it keeps; `None` while it keeps none.
    pub history: Option<super::history::ChartHistory>,
}

/// Connects to the installed service once; `None` without it. A service of
/// another protocol version is an [`OtherVersion`](super::client::OtherVersion)
/// error.
pub fn installed_service() -> anyhow::Result<Option<InstalledService>> {
    let Some(mut service) = connect_installed(true)? else {
        return Ok(None);
    };
    let history = if service.background()?.charts_stopped() {
        None
    } else {
        Some(service.chart_history()?)
    };
    Ok(Some(InstalledService {
        other_build: service.other_build(),
        history,
    }))
}

impl Source {
    /// Calls in the service if it is available, else in `local`; `handle`
    /// shows where. Connecting may wait for the service to start: call it off
    /// the UI thread.
    pub fn start(local: HostClient, handle: &SourceHandle) -> Self {
        Self::new(local, handle, true)
    }

    /// As [`start`](Self::start), but a stopped service stays stopped: for a
    /// second connection made later, which must not undo Settings' Stop.
    pub fn join(local: HostClient, handle: &SourceHandle) -> Self {
        Self::new(local, handle, false)
    }

    fn new(local: HostClient, handle: &SourceHandle, start: bool) -> Self {
        let mut source = Self {
            service: None,
            local,
            shared: handle.shared.clone(),
            generation: 0,
            connector: Box::new(connect_installed),
        };
        source.set_origin(Origin::Local {
            elevated: source.local.elevated(),
        });
        source.connect(start);
        source
    }

    fn set_origin(&self, origin: Origin) {
        *self
            .shared
            .origin
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = origin;
    }

    /// Connects to the service, starting it if stopped with `start`.
    fn connect(&mut self, start: bool) {
        match (self.connector)(start) {
            Ok(Some(service)) => {
                tracing::info!(
                    "per-application data from the RWPI service (process {}, {})",
                    service.pid(),
                    if service.elevated() {
                        "elevated"
                    } else {
                        "not elevated"
                    }
                );
                if service.other_build() {
                    tracing::warn!(
                        "the RWPI service is built from other code than this UI; update it"
                    );
                }
                self.set_origin(Origin::Service {
                    pid: service.pid(),
                    elevated: service.elevated(),
                    other_build: service.other_build(),
                });
                self.service = Some(service);
                self.generation += 1;
            }
            Ok(None) => {}
            Err(e) => tracing::warn!("cannot use the RWPI service: {e:#}"),
        }
    }

    /// Runs `f` in the service, or here when there is none or it went away
    /// (a call that failed in the service is not that).
    fn call<T>(
        &mut self,
        f: impl Fn(&mut dyn Privileged) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        self.settle();
        if let Some(service) = &mut self.service {
            match f(service) {
                Ok(value) => return Ok(value),
                Err(e) if e.is::<CallFailed>() => return Err(e),
                Err(e) => {
                    tracing::warn!("lost the RWPI service ({e:#}); collecting here");
                    self.service = None;
                    self.generation += 1;
                    self.set_origin(Origin::Local {
                        elevated: self.local.elevated(),
                    });
                }
            }
        }
        f(&mut self.local)
    }
}

impl Privileged for Source {
    fn elevated(&self) -> bool {
        match &self.service {
            Some(service) => service.elevated(),
            None => self.local.elevated(),
        }
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn settle(&mut self) {
        if self.shared.reconnect.swap(false, Ordering::SeqCst) {
            // The service was installed, updated, started or stopped: a
            // connection from before is to the one it replaced or stopped (its
            // pipe closed, or about to). A stopped service stays stopped.
            let had = self.service.take().is_some();
            if had {
                self.generation += 1;
                self.set_origin(Origin::Local {
                    elevated: self.local.elevated(),
                });
            }
            self.connect(false);
            if had && self.service.is_none() {
                tracing::info!("the RWPI service is not running; collecting here");
            }
        }
    }

    fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>> {
        self.call(|p| p.open_processes(processes))
    }

    fn process_accounts(
        &mut self,
        processes: &[ProcessId],
    ) -> anyhow::Result<Vec<crate::collectors::process_control::ProcessAccount>> {
        self.call(|p| p.process_accounts(processes))
    }

    fn process_ends(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<ProcessEnd>>> {
        self.call(|p| p.process_ends(processes))
    }

    fn close_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<()> {
        self.call(|p| p.close_processes(processes))
    }

    fn set_trace(
        &mut self,
        trace: Trace,
        on: bool,
    ) -> anyhow::Result<crate::collectors::privileged::TraceStatus> {
        self.call(|p| p.set_trace(trace, on))
    }

    fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>> {
        self.call(|p| p.process_events())
    }

    fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>> {
        self.call(|p| p.network_traffic())
    }

    fn file_io(&mut self) -> anyhow::Result<crate::model::disk::FileIo> {
        self.call(|p| p.file_io())
    }

    fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>> {
        self.call(|p| p.disk_io())
    }

    fn cache_misses(&mut self) -> anyhow::Result<crate::collectors::privileged::CacheCounts> {
        self.call(|p| p.cache_misses())
    }

    fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
        self.call(|p| p.energy_events())
    }

    fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
        self.call(|p| p.gpu_allocations())
    }

    fn begin_profile(&mut self, id: ProcessId) -> anyhow::Result<()> {
        self.call(|p| p.begin_profile(id))
    }

    fn end_profile(&mut self) -> anyhow::Result<crate::model::inspection::Profile> {
        self.call(|p| p.end_profile())
    }

    fn kernel_memory(&mut self) -> anyhow::Result<KernelMemory> {
        self.call(|p| p.kernel_memory())
    }

    fn thread_details(&mut self, threads: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>> {
        self.call(|p| p.thread_details(threads))
    }

    fn command_lines(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<String>>> {
        self.call(|p| p.command_lines(processes))
    }

    fn scan(&mut self, request: &ScanRequest) -> anyhow::Result<Attribution> {
        self.call(|p| p.scan(request))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::collectors::pipe::Listener;
    use crate::collectors::privileged::Host;
    use crate::collectors::shm;
    use crate::service::protocol::{encode, read_hello, Reply, BUILD, VERSION};

    #[test]
    fn calls_carry_on_here_when_the_service_goes_away() {
        let name = format!(r"\\.\pipe\RWPI-test-source-{}", std::process::id());
        let mut listener = Listener::create(&name).expect("create the pipe");
        // Shakes hands, takes one call, and hangs up without answering.
        let service = std::thread::spawn(move || {
            let mut connection = listener.accept().expect("accept").expect("a client");
            let hello = connection.reader.read().expect("read").expect("hello");
            assert_eq!(read_hello(hello), Some(VERSION));
            let section = shm::Writer::create(1 << 16).expect("section");
            let welcome = Reply::Welcome {
                elevated: true,
                build: BUILD.to_string(),
                section: section.share_with(connection.pid).expect("share"),
                capacity: section.capacity() as u64,
            };
            connection
                .writer
                .write(&encode(&welcome).expect("encode"))
                .expect("welcome");
            connection.reader.read().expect("read").expect("a call");
        });
        let client = ServiceClient::connect(&name, None)
            .expect("connect")
            .expect("served");
        let shared = Arc::new(Shared {
            origin: Mutex::new(Origin::Service {
                pid: client.pid(),
                elevated: true,
                other_build: client.other_build(),
            }),
            reconnect: AtomicBool::new(false),
        });
        let mut source = Source {
            service: Some(client),
            local: Host::new().client(),
            shared: shared.clone(),
            generation: 1,
            connector: Box::new(|_| Ok(None)),
        };
        let handle = SourceHandle { shared };
        assert!(source.elevated(), "the service's rights");
        let me = ProcessId {
            pid: std::process::id(),
            create_time: 0,
        };
        // The service hangs up: answered here instead.
        let opened = source.open_processes(&[me]).expect("answered here");
        assert_eq!(opened, vec![false], "wrong creation time: not opened");
        service.join().expect("service thread");
        assert_eq!(source.generation(), 2, "handles and traces start again");
        assert!(matches!(handle.origin(), Origin::Local { .. }));
    }

    /// After an update the UI may still hold a connection to the service the
    /// installer replaced: asking to reconnect drops it and connects to the
    /// new one, rather than being used up by the old connection (which then
    /// failed, and the calls stayed here).
    #[test]
    fn reconnecting_moves_to_the_new_service_from_an_open_connection() {
        use crate::collectors::pipe::current_user;
        use crate::service::history::{Background, BackgroundSpeed, HistoryKeeper};
        use crate::service::server::{serve, Access};
        let serve_on = |name: String, history: Arc<HistoryKeeper>| {
            let listener = Listener::create(&name).expect("create the pipe");
            let access = Access::User(current_user().expect("user"));
            std::thread::spawn(move || serve(listener, access, Host::new(), history));
            name
        };
        let id = std::process::id();
        let old = serve_on(
            format!(r"\\.\pipe\RWPI-test-source-old-{id}"),
            Arc::new(HistoryKeeper::new()),
        );
        let keeper = Arc::new(HistoryKeeper::new());
        let new = serve_on(
            format!(r"\\.\pipe\RWPI-test-source-new-{id}"),
            keeper.clone(),
        );
        // The new one is told apart by its background speeds.
        let high = Background {
            plugged: BackgroundSpeed::High,
            battery: BackgroundSpeed::High,
            ..Background::OFF
        };
        keeper.set(high).expect("set");
        let target = Arc::new(Mutex::new(old));
        let handle = SourceHandle::new();
        let mut source = Source::start(Host::new().client(), &handle);
        let connects_to = target.clone();
        source.connector = Box::new(move |_| {
            let name = connects_to.lock().expect("lock").clone();
            ServiceClient::connect(&name, None)
        });
        source.connect(false);
        let me = ProcessId {
            pid: std::process::id(),
            create_time: 0,
        };
        source
            .open_processes(&[me])
            .expect("through the old service");
        let generation = source.generation();

        *target.lock().expect("lock") = new;
        handle.reconnect();
        source
            .open_processes(&[me])
            .expect("through the new service");
        assert!(
            source.generation() > generation,
            "handles and traces start again"
        );
        assert!(matches!(handle.origin(), Origin::Service { .. }));
        let service = source.service.as_mut().expect("connected");
        assert_eq!(
            service.background().expect("speeds"),
            high,
            "the new service"
        );
        keeper.set(Background::OFF).expect("switch off");
    }

    /// Starting up, the UI may start a stopped service; reconnecting (after
    /// Settings installed, started or stopped it) never does, or Stop would
    /// be undone at once.
    #[test]
    fn only_starting_up_may_start_the_service() {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let handle = SourceHandle::new();
        let mut source = Source::start(Host::new().client(), &handle);
        let record = asked.clone();
        source.connector = Box::new(move |start| {
            record.lock().expect("lock").push(start);
            Ok(None)
        });
        source.connect(true);
        handle.reconnect();
        // A pass settles first, whether or not it makes a call.
        source.settle();
        assert_eq!(*asked.lock().expect("lock"), [true, false]);
        source.settle();
        assert_eq!(*asked.lock().expect("lock"), [true, false], "once");
        assert!(matches!(handle.origin(), Origin::Local { .. }));
    }
}
