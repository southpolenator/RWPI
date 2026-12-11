//! Everything that needs administrator rights, behind one interface, so it runs
//! in this process or in the RWPI service (`rwpi-service`) alike.
//!
//! [`Privileged`] holds only Windows calls and what Windows makes them keep:
//! process handles (an exited process is readable while a handle to it is
//! open), trace sessions (events must be counted as they happen) and the memory
//! scan's cache. Rates, periods and grouping are computed by the caller from
//! what these calls return, so a UI keeps "since clear" itself.
//!
//! [`Host`] implements it in this process; each [`HostClient`] has its own
//! process handles and its own share of every trace (events, traffic and disk
//! I/O since that client's last call), so several clients (UIs connected to the
//! service) never take each other's data.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::apps::ProcessInfo;
use crate::model::attribution::Attribution;
use crate::model::disk::DiskBytes;
use crate::model::gpu::GpuAllocation;
use crate::model::network::Traffic;
use crate::model::power::EnergyEvent;
use crate::model::process_map::ProcessId;

pub use crate::collectors::etw::ProcessEvent;
pub use imp::{Host, HostClient};

/// I/O totals of a process, read through its handle.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct IoTotals {
    pub read_operations: u64,
    pub write_operations: u64,
    pub other_operations: u64,
    pub read_bytes: u64,
    pub written_bytes: u64,
}

/// How a process ended, read through the handle kept for it.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ProcessEnd {
    /// FILETIME units.
    pub exit_time: u64,
    /// 100 ns units, over the process's whole life.
    pub user_time: u64,
    pub kernel_time: u64,
    pub exit_code: Option<u32>,
    pub io: Option<IoTotals>,
    pub page_faults: Option<u32>,
}

/// A trace session a client can count with.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum Trace {
    /// Process start and exit events.
    Processes,
    /// Bytes sent and received per process.
    Network,
    /// Physical disk bytes read and written per process.
    Disk,
    /// Windows' energy estimates per application and component.
    Energy,
}

/// A thread to describe.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ThreadQuery {
    pub pid: u32,
    pub tid: u32,
    /// From the process list: in kernel space for a kernel thread, whose routine
    /// is in a driver.
    pub start_address: u64,
}

/// What a thread is: its name and the module its routine is in.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ThreadDetail {
    pub name: Option<String>,
    /// File name of the start module, or the driver of a kernel thread.
    pub start: Option<String>,
}

/// A memory scan, and how its result is grouped.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ScanRequest {
    /// Every process the caller knows (running and recently exited), with the
    /// identity it read: the scan groups by them, so applications are the same
    /// as on the caller's other pages, and the service needs no window titles
    /// (it cannot see the user's desktop). Processes the caller does not know
    /// are grouped on their own.
    pub processes: Vec<ProcessInfo>,
    /// Classify every process afresh this often.
    pub recheck: Option<Duration>,
    /// See `ScanDetail::match_contents`.
    pub match_contents: bool,
    /// See `ScanDetail::classify_private`.
    pub classify_private: bool,
}

/// What needs administrator rights. Every call can fail when it runs in the
/// service and the connection is lost.
pub trait Privileged: Send {
    /// The calls run with administrator rights.
    fn elevated(&self) -> bool;

    /// Changes when the calls move to another place (the service went away,
    /// or became available): process handles and trace subscriptions from
    /// before are not there, so callers open and start them again.
    fn generation(&self) -> u64 {
        0
    }

    /// Opens these process instances and keeps them open, so their final
    /// counters can be read after they exit; returns which ones opened
    /// (unelevated: only the user's own processes).
    fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>>;

    /// How these processes ended, for those of them that have exited and were
    /// opened; their handles are closed then.
    fn process_ends(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<ProcessEnd>>>;

    /// Closes handles no longer needed.
    fn close_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<()>;

    /// Starts or stops counting with `trace` for this client; returns whether it
    /// counts (needs administrator rights).
    fn set_trace(&mut self, trace: Trace, on: bool) -> anyhow::Result<bool>;

    /// Process starts and exits since the last call.
    fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>>;

    /// Bytes each PID sent and received since the last call.
    fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>>;

    /// Physical disk bytes each PID read and wrote since the last call.
    fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>>;

    /// Windows' energy estimates (cycles and unknown energy) since the last
    /// call.
    fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>>;

    /// Every GPU and NPU allocation with its users (a short trace).
    fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>>;

    /// Names and start modules of these threads, in the same order.
    fn thread_details(&mut self, threads: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>>;

    /// Command lines of these processes, in the same order; `None` where it
    /// cannot be read.
    fn command_lines(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<String>>>;

    /// Scans every process's working set and attributes its pages.
    fn scan(&mut self, request: &ScanRequest) -> anyhow::Result<Attribution>;
}

/// A collector's use of one trace: whether it counts, and since when (its start
/// or the latest take), for rates over what it counted.
pub(crate) struct TraceUse {
    trace: Trace,
    /// `Privileged::generation` when counting started.
    generation: u64,
    counting: bool,
    /// Starting failed; not tried again until stopped.
    failed: bool,
    since: Instant,
}

impl TraceUse {
    pub(crate) fn new(trace: Trace) -> Self {
        Self {
            trace,
            generation: 0,
            counting: false,
            failed: false,
            since: Instant::now(),
        }
    }

    pub(crate) fn counting(&self) -> bool {
        self.counting
    }

    pub(crate) fn since(&self) -> Instant {
        self.since
    }

    /// Forgets a subscription made where the calls no longer run.
    fn follow(&mut self, privileged: &dyn Privileged) {
        let generation = privileged.generation();
        if generation != self.generation {
            self.generation = generation;
            self.counting = false;
            self.failed = false;
        }
    }

    /// Starts counting, if it can (needs administrator rights) and did not fail
    /// before.
    pub(crate) fn start(&mut self, privileged: &mut dyn Privileged) {
        self.follow(privileged);
        if self.counting || self.failed || !privileged.elevated() {
            return;
        }
        match privileged.set_trace(self.trace, true) {
            Ok(true) => {
                self.counting = true;
                self.since = Instant::now();
            }
            Ok(false) => self.failed = true,
            Err(e) => {
                tracing::debug!("{:?} trace: {e:#}", self.trace);
                self.failed = true;
            }
        }
    }

    /// Stops counting; a later start may try again.
    pub(crate) fn stop(&mut self, privileged: &mut dyn Privileged) {
        if self.counting {
            if let Err(e) = privileged.set_trace(self.trace, false) {
                tracing::debug!("{:?} trace: {e:#}", self.trace);
            }
        }
        self.counting = false;
        self.failed = false;
    }

    /// What was counted since the last take (`take`), and the time it covers;
    /// `None` while not counting.
    pub(crate) fn take<B>(
        &mut self,
        privileged: &mut dyn Privileged,
        take: impl FnOnce(&mut dyn Privileged) -> anyhow::Result<B>,
    ) -> Option<(B, Duration)> {
        self.follow(privileged);
        if !self.counting {
            return None;
        }
        match take(privileged) {
            Ok(batch) => {
                let now = Instant::now();
                let span = now - self.since;
                self.since = now;
                Some((batch, span))
            }
            Err(e) => {
                tracing::debug!("{:?} trace: {e:#}", self.trace);
                None
            }
        }
    }
}

/// What a trace has counted for one client since its last call.
trait Batch: Default {
    fn merge(&mut self, other: &Self);
}

impl Batch for Vec<ProcessEvent> {
    fn merge(&mut self, other: &Self) {
        self.extend_from_slice(other);
    }
}

impl Batch for HashMap<u32, Traffic> {
    fn merge(&mut self, other: &Self) {
        for (&pid, &traffic) in other {
            self.entry(pid).or_default().add(traffic);
        }
    }
}

impl Batch for HashMap<u32, DiskBytes> {
    fn merge(&mut self, other: &Self) {
        for (&pid, &bytes) in other {
            self.entry(pid).or_default().add(bytes);
        }
    }
}

/// Estimates arrive about once a minute; a client that does not take them keeps
/// only the latest few.
const MAX_ENERGY_EVENTS: usize = 32;

impl Batch for Vec<EnergyEvent> {
    fn merge(&mut self, other: &Self) {
        self.extend_from_slice(other);
        let excess = self.len().saturating_sub(MAX_ENERGY_EVENTS);
        self.drain(..excess);
    }
}

/// One trace session shared by the clients counting with it: what it counts is
/// added to every subscribed client's batch, and each client takes its own.
struct Fan<S, B> {
    session: Option<S>,
    subscribers: HashMap<u64, B>,
}

impl<S, B: Batch> Default for Fan<S, B> {
    fn default() -> Self {
        Self {
            session: None,
            subscribers: HashMap::new(),
        }
    }
}

impl<S, B: Batch> Fan<S, B> {
    /// Unsubscribes `client`; the session stops after the last subscriber.
    fn leave(&mut self, client: u64) {
        self.subscribers.remove(&client);
        if self.subscribers.is_empty() {
            self.session = None;
        }
    }

    /// Subscribes `client`, starting the session (`start`) for the first
    /// subscriber; returns whether the client counts.
    fn join(&mut self, client: u64, start: impl FnOnce() -> anyhow::Result<S>, name: &str) -> bool {
        if self.session.is_none() {
            match start() {
                Ok(session) => self.session = Some(session),
                Err(e) => {
                    tracing::warn!("{name} trace unavailable: {e:#}");
                    return false;
                }
            }
        }
        self.subscribers.entry(client).or_default();
        true
    }

    /// Adds what `make` gives (from the running session) to `client`'s batch.
    fn seed(&mut self, client: u64, make: impl FnOnce(&S) -> B) {
        if let (Some(session), Some(batch)) = (&self.session, self.subscribers.get_mut(&client)) {
            batch.merge(&make(session));
        }
    }

    /// Hands what the session counted since any client's last call to every
    /// subscriber (`take`), then returns `client`'s batch.
    fn take(&mut self, client: u64, take: impl FnOnce(&S) -> B) -> B {
        let Some(session) = &self.session else {
            return B::default();
        };
        let fresh = take(session);
        for batch in self.subscribers.values_mut() {
            batch.merge(&fresh);
        }
        self.subscribers
            .get_mut(&client)
            .map(std::mem::take)
            .unwrap_or_default()
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::Instant;

    use anyhow::Context as _;
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Wdk::System::Threading::{
        NtQueryInformationThread, ThreadQuerySetWin32StartAddress,
    };
    use windows::Win32::Foundation::{
        CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL, STATUS_INFO_LENGTH_MISMATCH,
    };
    use windows::Win32::System::ProcessStatus::{
        GetMappedFileNameW, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessIoCounters, GetProcessTimes, GetThreadDescription,
        OpenProcess, OpenThread, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION,
        THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION,
    };

    use super::{
        Fan, IoTotals, Privileged, ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail,
        ThreadQuery, Trace,
    };
    use crate::collectors::elevation;
    use crate::collectors::etw::{DiskEvents, EnergyEvents, NetworkEvents, ProcessEvents};
    use crate::collectors::identity;
    use crate::collectors::working_set::{ScanDetail, WorkingSetCollector};
    use crate::model::attribution::{attribute, Attribution};
    use crate::model::disk::DiskBytes;
    use crate::model::gpu::GpuAllocation;
    use crate::model::network::Traffic;
    use crate::model::power::EnergyEvent;
    use crate::model::process_map::ProcessId;

    /// How often the driver list may be reloaded to find an unknown address.
    const DRIVER_RELOAD: std::time::Duration = std::time::Duration::from_secs(10);
    /// Kernel-mode addresses start here on x64; a thread starting there is a
    /// kernel thread, its routine in a driver.
    const KERNEL_SPACE: u64 = 0xFFFF_8000_0000_0000;
    /// `SystemModuleInformation`; not named in the public SDK headers.
    const SYSTEM_MODULE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(11);

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Default)]
    struct Traces {
        processes: Fan<ProcessEvents, Vec<ProcessEvent>>,
        network: Fan<NetworkEvents, HashMap<u32, Traffic>>,
        disk: Fan<DiskEvents, HashMap<u32, DiskBytes>>,
        energy: Fan<EnergyEvents, Vec<EnergyEvent>>,
    }

    struct Shared {
        elevated: bool,
        next_client: AtomicU64,
        traces: Mutex<Traces>,
        /// Made when first needed: making it enables a privilege and prepares a
        /// scan; it keeps classifications to reuse between scans.
        scanner: Mutex<Option<WorkingSetCollector>>,
        drivers: Mutex<Drivers>,
    }

    /// The privileged calls in this process; [`Host::client`] gives each user
    /// of them its own handles and trace batches.
    #[derive(Clone)]
    pub struct Host {
        shared: Arc<Shared>,
    }

    impl Default for Host {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Host {
        pub fn new() -> Self {
            Self {
                shared: Arc::new(Shared {
                    elevated: elevation::is_elevated(),
                    next_client: AtomicU64::new(1),
                    traces: Mutex::new(Traces::default()),
                    scanner: Mutex::new(None),
                    drivers: Mutex::new(Drivers::default()),
                }),
            }
        }

        /// The calls run with administrator rights.
        pub fn elevated(&self) -> bool {
            self.shared.elevated
        }

        /// Stops every trace session now (the service is stopping): sessions
        /// outlive a process that ends without stopping them.
        pub fn shutdown(&self) {
            *lock(&self.shared.traces) = Traces::default();
        }

        pub fn client(&self) -> HostClient {
            HostClient {
                shared: self.shared.clone(),
                id: self.shared.next_client.fetch_add(1, Ordering::Relaxed),
                handles: HashMap::new(),
                command_line_buf: vec![0; 1024],
            }
        }
    }

    /// One user of a [`Host`]; dropping it closes its handles and leaves its
    /// traces.
    pub struct HostClient {
        shared: Arc<Shared>,
        id: u64,
        handles: HashMap<ProcessId, OwnedHandle>,
        command_line_buf: Vec<u64>,
    }

    impl Drop for HostClient {
        fn drop(&mut self) {
            let mut traces = lock(&self.shared.traces);
            traces.processes.leave(self.id);
            traces.network.leave(self.id);
            traces.disk.leave(self.id);
            traces.energy.leave(self.id);
        }
    }

    impl Privileged for HostClient {
        fn elevated(&self) -> bool {
            self.shared.elevated
        }

        fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>> {
            Ok(processes
                .iter()
                .map(|&id| {
                    if self.handles.contains_key(&id) {
                        return true;
                    }
                    match open(id) {
                        Some(handle) => {
                            self.handles.insert(id, handle);
                            true
                        }
                        None => false,
                    }
                })
                .collect())
        }

        fn process_ends(
            &mut self,
            processes: &[ProcessId],
        ) -> anyhow::Result<Vec<Option<ProcessEnd>>> {
            Ok(processes
                .iter()
                .map(|id| {
                    let end = self.handles.get(id).and_then(process_end)?;
                    self.handles.remove(id);
                    Some(end)
                })
                .collect())
        }

        fn close_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<()> {
            for id in processes {
                self.handles.remove(id);
            }
            Ok(())
        }

        fn set_trace(&mut self, trace: Trace, on: bool) -> anyhow::Result<bool> {
            if on && !self.shared.elevated {
                return Ok(false);
            }
            let mut traces = lock(&self.shared.traces);
            let id = self.id;
            if !on {
                match trace {
                    Trace::Processes => traces.processes.leave(id),
                    Trace::Network => traces.network.leave(id),
                    Trace::Disk => traces.disk.leave(id),
                    Trace::Energy => traces.energy.leave(id),
                }
                return Ok(false);
            }
            Ok(match trace {
                Trace::Processes => traces.processes.join(id, ProcessEvents::start, "process"),
                Trace::Network => traces.network.join(id, NetworkEvents::start, "network"),
                Trace::Disk => traces.disk.join(id, DiskEvents::start, "disk"),
                Trace::Energy => {
                    let joining = !traces.energy.subscribers.contains_key(&id);
                    let counts = traces.energy.join(id, EnergyEvents::start, "energy");
                    if counts && joining {
                        // E3 estimates about once a minute: a client joining
                        // gets the latest estimate at once, not a minute later.
                        traces.energy.seed(id, EnergyEvents::latest);
                    }
                    counts
                }
            })
        }

        fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>> {
            Ok(lock(&self.shared.traces).processes.take(self.id, |events| {
                // Events up to now arrive within milliseconds instead of with
                // the once-a-second buffer flush.
                events.flush();
                events.drain()
            }))
        }

        fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>> {
            Ok(lock(&self.shared.traces).network.take(self.id, |events| {
                events.flush();
                let (traffic, count) = events.take();
                tracing::trace!("{count} network events");
                traffic
            }))
        }

        fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>> {
            Ok(lock(&self.shared.traces).disk.take(self.id, |events| {
                events.flush();
                let (bytes, count) = events.take();
                tracing::trace!("{count} disk events");
                bytes
            }))
        }

        fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
            Ok(lock(&self.shared.traces).energy.take(self.id, |events| {
                events.flush();
                events.take()
            }))
        }

        fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
            anyhow::ensure!(
                self.shared.elevated,
                "the allocation trace needs administrator rights"
            );
            crate::collectors::graphics::allocations()
        }

        fn thread_details(&mut self, threads: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>> {
            let mut processes: HashMap<u32, Option<OwnedHandle>> = HashMap::new();
            let mut drivers = lock(&self.shared.drivers);
            Ok(threads
                .iter()
                .map(|t| {
                    if t.start_address >= KERNEL_SPACE {
                        return ThreadDetail {
                            name: None,
                            start: drivers.at(t.start_address),
                        };
                    }
                    let process = processes.entry(t.pid).or_insert_with(|| {
                        // SAFETY: OpenProcess has no memory-safety preconditions.
                        unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, t.pid) }
                            .ok()
                            .map(OwnedHandle)
                    });
                    user_thread_detail(t.tid, process.as_ref())
                })
                .collect())
        }

        fn command_lines(
            &mut self,
            processes: &[ProcessId],
        ) -> anyhow::Result<Vec<Option<String>>> {
            Ok(processes
                .iter()
                .map(|id| identity::command_line(id.pid, &mut self.command_line_buf))
                .collect())
        }

        fn scan(&mut self, request: &ScanRequest) -> anyhow::Result<Attribution> {
            let mut scanner = lock(&self.shared.scanner);
            let scanner = match &mut *scanner {
                Some(scanner) => scanner,
                None => scanner.insert(WorkingSetCollector::new()?),
            };
            scanner.set_recheck_interval(request.recheck);
            scanner.set_detail(ScanDetail {
                match_contents: request.match_contents,
                classify_private: request.classify_private,
            });
            let (scan, apps) = scanner.scan_for(&request.processes)?;
            Ok(attribute(&scan, &apps))
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by this module and is closed only here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    // SAFETY: a process or thread handle may be used and closed from any thread.
    unsafe impl Send for OwnedHandle {}

    /// Opens a process instance for reading its counters later; `None` when it
    /// cannot be opened or the PID now belongs to another process.
    fn open(id: ProcessId) -> Option<OwnedHandle> {
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let handle = OwnedHandle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id.pid) }.ok()?,
        );
        let times = times(&handle)?;
        (times.create == id.create_time).then_some(handle)
    }

    struct Times {
        create: u64,
        exit: u64,
        kernel: u64,
        user: u64,
    }

    fn times(handle: &OwnedHandle) -> Option<Times> {
        let (mut create, mut exit, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is valid and the out-pointers are writable FILETIMEs.
        unsafe { GetProcessTimes(handle.0, &mut create, &mut exit, &mut kernel, &mut user) }
            .ok()?;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Some(Times {
            create: ticks(create),
            exit: ticks(exit),
            kernel: ticks(kernel),
            user: ticks(user),
        })
    }

    /// How the process ended; `None` if it has not exited or cannot be read.
    fn process_end(handle: &OwnedHandle) -> Option<ProcessEnd> {
        let times = times(handle)?;
        if times.exit == 0 {
            return None;
        }
        let mut io = IO_COUNTERS::default();
        // SAFETY: the handle is valid and `io` is writable.
        let io = unsafe { GetProcessIoCounters(handle.0, &mut io) }
            .ok()
            .map(|()| IoTotals {
                read_operations: io.ReadOperationCount,
                write_operations: io.WriteOperationCount,
                other_operations: io.OtherOperationCount,
                read_bytes: io.ReadTransferCount,
                written_bytes: io.WriteTransferCount,
            });
        let mut memory = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: the handle is valid and `memory` is writable for the size passed.
        let page_faults = unsafe {
            GetProcessMemoryInfo(
                handle.0,
                &mut memory,
                size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        }
        .ok()
        .map(|()| memory.PageFaultCount);
        let mut code = 0u32;
        // SAFETY: the handle is valid and `code` is writable.
        let exit_code = unsafe { GetExitCodeProcess(handle.0, &mut code) }
            .ok()
            .map(|()| code);
        Some(ProcessEnd {
            exit_time: times.exit,
            user_time: times.user,
            kernel_time: times.kernel,
            exit_code,
            io,
            page_faults,
        })
    }

    /// `RTL_PROCESS_MODULE_INFORMATION`, the records of `SystemModuleInformation`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ModuleRecord {
        _section: usize,
        _mapped_base: usize,
        image_base: usize,
        image_size: u32,
        _flags: u32,
        _load_order_index: u16,
        _init_order_index: u16,
        _load_count: u16,
        offset_to_file_name: u16,
        full_path_name: [u8; 256],
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ModuleRecord>() == 296);

    /// A loaded driver (or the kernel image).
    struct Driver {
        base: u64,
        size: u64,
        name: String,
    }

    /// The loaded drivers, reloaded now and then to find an unknown address.
    #[derive(Default)]
    struct Drivers {
        list: Vec<Driver>,
        loaded: Option<Instant>,
    }

    impl Drivers {
        /// The driver whose image holds `address`; the list is reloaded, now and
        /// then, when no driver does (one was loaded since).
        fn at(&mut self, address: u64) -> Option<String> {
            let find = |drivers: &[Driver]| {
                drivers
                    .iter()
                    .find(|d| (d.base..d.base + d.size).contains(&address))
                    .map(|d| d.name.clone())
            };
            if let Some(name) = find(&self.list) {
                return Some(name);
            }
            if self
                .loaded
                .is_some_and(|loaded| loaded.elapsed() < DRIVER_RELOAD)
            {
                return None;
            }
            self.loaded = Some(Instant::now());
            match drivers() {
                Ok(list) => self.list = list,
                Err(e) => tracing::debug!("cannot list drivers: {e:#}"),
            }
            find(&self.list)
        }
    }

    /// Loaded kernel modules. Without SeDebugPrivilege recent Windows versions
    /// report their addresses as zero, which match no thread.
    fn drivers() -> anyhow::Result<Vec<Driver>> {
        let mut buf: Vec<u64> = vec![0; 64 * 1024 / size_of::<u64>()];
        loop {
            let bytes = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `bytes` bytes and `needed` is a valid
            // out-pointer.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_MODULE_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    bytes,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH && (needed as usize) > bytes as usize {
                buf.resize((needed as usize).div_ceil(size_of::<u64>()) + 512, 0);
                continue;
            }
            status
                .ok()
                .context("NtQuerySystemInformation(SystemModuleInformation)")?;
            break;
        }
        let bytes = buf.len() * size_of::<u64>();
        let base = buf.as_ptr().cast::<u8>();
        // SAFETY: the buffer starts with the module count (ULONG), written by the
        // call; it is at least 8 bytes long.
        let count = unsafe { base.cast::<u32>().read() } as usize;
        // Records start after the count, aligned for their pointers.
        let first = size_of::<usize>();
        let count = count.min(bytes.saturating_sub(first) / size_of::<ModuleRecord>());
        Ok((0..count)
            .filter_map(|i| {
                // SAFETY: record `i` lies within the buffer (`count` is bounded by
                // its length); read_unaligned has no alignment requirement.
                let m = unsafe {
                    base.add(first + i * size_of::<ModuleRecord>())
                        .cast::<ModuleRecord>()
                        .read_unaligned()
                };
                if m.image_base == 0 {
                    return None;
                }
                let path = &m.full_path_name;
                let start = usize::from(m.offset_to_file_name).min(path.len());
                let end = path[start..]
                    .iter()
                    .position(|&b| b == 0)
                    .map_or(path.len(), |n| start + n);
                Some(Driver {
                    base: m.image_base as u64,
                    size: u64::from(m.image_size),
                    name: String::from_utf8_lossy(&path[start..end]).into_owned(),
                })
            })
            .collect())
    }

    /// Name and start module of a user-mode thread, as far as it can be opened
    /// (unelevated: the user's own processes).
    fn user_thread_detail(tid: u32, process: Option<&OwnedHandle>) -> ThreadDetail {
        // SAFETY: OpenThread has no memory-safety preconditions.
        let thread = unsafe {
            OpenThread(
                THREAD_QUERY_INFORMATION | THREAD_QUERY_LIMITED_INFORMATION,
                false,
                tid,
            )
        }
        .or_else(|_| {
            // SAFETY: as above. Enough for the name, not for the start address.
            unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, false, tid) }
        });
        let Ok(thread) = thread.map(OwnedHandle) else {
            return ThreadDetail::default();
        };
        let name = thread_name(&thread);
        let mut address = 0usize;
        // SAFETY: `address` is a writable buffer of the size passed.
        let status = unsafe {
            NtQueryInformationThread(
                thread.0,
                ThreadQuerySetWin32StartAddress,
                std::ptr::from_mut(&mut address).cast(),
                size_of::<usize>() as u32,
                std::ptr::null_mut(),
            )
        };
        let start = match (status.is_ok() && address != 0, process) {
            (true, Some(process)) => mapped_file_name(process, address),
            _ => None,
        };
        ThreadDetail { name, start }
    }

    fn thread_name(thread: &OwnedHandle) -> Option<String> {
        // SAFETY: the handle is valid; the returned string is freed below.
        let name = unsafe { GetThreadDescription(thread.0) }.ok()?;
        // SAFETY: on success the string is a NUL-terminated UTF-16 string.
        let text = unsafe { name.to_string() }.ok();
        // SAFETY: the string was allocated by GetThreadDescription for the caller
        // to free with LocalFree, and is not used after this.
        unsafe { LocalFree(Some(HLOCAL(name.0.cast()))) };
        text.filter(|t| !t.is_empty())
    }

    /// File name of the image mapped at `address` in `process`.
    fn mapped_file_name(process: &OwnedHandle, address: usize) -> Option<String> {
        let mut buf = [0u16; 520];
        // SAFETY: the handle is valid and `buf` is writable; the address is only
        // looked up, not dereferenced.
        let len = unsafe { GetMappedFileNameW(process.0, address as *const _, &mut buf) } as usize;
        if len == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
        path.rsplit('\\').next().map(str::to_string)
    }
}

#[cfg(not(windows))]
mod imp {
    use std::collections::HashMap;

    use super::{
        Privileged, ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail, ThreadQuery, Trace,
    };
    use crate::model::attribution::Attribution;
    use crate::model::disk::DiskBytes;
    use crate::model::gpu::GpuAllocation;
    use crate::model::network::Traffic;
    use crate::model::power::EnergyEvent;
    use crate::model::process_map::ProcessId;

    #[derive(Clone, Default)]
    pub struct Host;

    impl Host {
        pub fn new() -> Self {
            Self
        }

        pub fn elevated(&self) -> bool {
            false
        }

        pub fn shutdown(&self) {}

        pub fn client(&self) -> HostClient {
            HostClient
        }
    }

    pub struct HostClient;

    impl Privileged for HostClient {
        fn elevated(&self) -> bool {
            false
        }
        fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>> {
            Ok(vec![false; processes.len()])
        }
        fn process_ends(&mut self, p: &[ProcessId]) -> anyhow::Result<Vec<Option<ProcessEnd>>> {
            Ok(vec![None; p.len()])
        }
        fn close_processes(&mut self, _processes: &[ProcessId]) -> anyhow::Result<()> {
            Ok(())
        }
        fn set_trace(&mut self, _trace: Trace, _on: bool) -> anyhow::Result<bool> {
            Ok(false)
        }
        fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>> {
            Ok(Vec::new())
        }
        fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>> {
            Ok(HashMap::new())
        }
        fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>> {
            Ok(HashMap::new())
        }
        fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
            Ok(Vec::new())
        }
        fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
            Ok(Vec::new())
        }
        fn thread_details(&mut self, t: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>> {
            Ok(vec![ThreadDetail::default(); t.len()])
        }
        fn command_lines(&mut self, p: &[ProcessId]) -> anyhow::Result<Vec<Option<String>>> {
            Ok(vec![None; p.len()])
        }
        fn scan(&mut self, _request: &ScanRequest) -> anyhow::Result<Attribution> {
            anyhow::bail!("not supported on this platform")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_subscriber_takes_its_own_share_of_a_trace() {
        let mut fan: Fan<u32, HashMap<u32, Traffic>> = Fan::default();
        let start = || Ok(0u32);
        assert!(fan.join(1, start, "test"));
        assert!(fan.join(2, start, "test"));
        let counted = |_: &u32| {
            HashMap::from([(
                7,
                Traffic {
                    received: 10,
                    sent: 1,
                },
            )])
        };
        // Client 1 takes; client 2's share waits for it.
        assert_eq!(fan.take(1, counted)[&7].received, 10);
        assert_eq!(
            fan.take(2, counted)[&7].received,
            20,
            "its share and the new"
        );
        assert_eq!(fan.take(1, counted)[&7].received, 20);
        // Unsubscribed: nothing; the session stops after the last one.
        fan.leave(1);
        assert!(fan.take(1, counted).is_empty());
        assert!(fan.session.is_some());
        fan.leave(2);
        assert!(fan.session.is_none());
    }

    #[test]
    fn a_client_joining_a_running_trace_gets_what_it_is_seeded_with_first() {
        use crate::model::power::UnknownEnergy;
        let event = |energy| {
            EnergyEvent::Unknown(UnknownEnergy {
                duration: 1,
                energy,
                scale: 1,
            })
        };
        // The session (here, the latest event it received) runs for client 1,
        // as the service's own subscription keeps it running.
        let mut fan: Fan<EnergyEvent, Vec<EnergyEvent>> = Fan::default();
        assert!(fan.join(1, || Ok(event(1)), "test"));
        assert!(fan.join(2, || unreachable!("running already"), "test"));
        fan.seed(2, |latest| vec![latest.clone()]);
        // The latest comes before what is new.
        assert_eq!(fan.take(2, |_| vec![event(2)]), [event(1), event(2)]);
        // Not subscribed: nothing to seed.
        fan.seed(3, |latest| vec![latest.clone()]);
        assert!(fan.take(3, |_| Vec::new()).is_empty());
    }
}
