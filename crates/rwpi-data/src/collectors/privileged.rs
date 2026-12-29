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
use crate::model::attribution::{Attribution, CacheIssue};
use crate::model::disk::DiskBytes;
use crate::model::gpu::GpuAllocation;
use crate::model::kernel::KernelMemory;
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

/// Earliest switch timestamp (FILETIME) and observed LLC misses by PID.
#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct CacheCounts(pub(crate) HashMap<u32, (u64, u64)>);

impl CacheCounts {
    pub(crate) fn record(&mut self, pid: u32, stamp: u64, misses: u64) {
        let (first, count) = self.0.entry(pid).or_insert((stamp, 0));
        *first = (*first).min(stamp);
        *count += misses;
    }

    pub(crate) fn count(&self, pid: u32, created: u64) -> Option<u64> {
        let &(first, count) = self.0.get(&pid)?;
        // Discard a mixed interval if Windows has recycled this PID.
        (first >= created).then_some(count)
    }

    pub(crate) fn rate(&self, pid: u32, created: u64, span: Duration) -> Option<u64> {
        let count = self.count(pid, created)?;
        (!span.is_zero()).then(|| (count as f64 / span.as_secs_f64()).round() as u64)
    }
}

impl Batch for CacheCounts {
    fn merge(&mut self, other: &Self) {
        for (&pid, &(stamp, count)) in &other.0 {
            self.record(pid, stamp, count);
        }
    }
}

/// What a subscription request achieved, including a diagnostic for Memory.
#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum TraceStatus {
    Counting,
    Inactive,
    CacheError(CacheIssue),
}

impl TraceStatus {
    pub fn counting(&self) -> bool {
        matches!(self, Self::Counting)
    }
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
    /// File requests by path, only while File activity is visible.
    Files,
    /// Last-level cache misses, only while requested on Memory.
    Cache,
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

    /// Applies a pending move to another place (`Source`: the service was
    /// installed, started or stopped), so `elevated` and `generation`
    /// describe where the next calls run. Called at the start of each pass:
    /// a pass may make no call at all (unelevated, with no process started
    /// or exited), and the move would wait for one.
    fn settle(&mut self) {}

    /// Opens these process instances and keeps them open, so their final
    /// counters can be read after they exit; returns which ones opened
    /// (unelevated: only the user's own processes).
    fn open_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<bool>>;

    /// Token information in request order. No impersonation or termination
    /// rights travel across the service boundary.
    fn process_accounts(
        &mut self,
        processes: &[ProcessId],
    ) -> anyhow::Result<Vec<crate::collectors::process_control::ProcessAccount>> {
        Ok(processes
            .iter()
            .copied()
            .map(crate::collectors::process_control::inspect)
            .collect())
    }

    /// How these processes ended, for those of them that have exited and were
    /// opened; their handles are closed then.
    fn process_ends(&mut self, processes: &[ProcessId]) -> anyhow::Result<Vec<Option<ProcessEnd>>>;

    /// Closes handles no longer needed.
    fn close_processes(&mut self, processes: &[ProcessId]) -> anyhow::Result<()>;

    /// Starts or stops counting for this client. Starting Cache again resets
    /// only this client's boundary, including for late events.
    fn set_trace(&mut self, trace: Trace, on: bool) -> anyhow::Result<TraceStatus>;

    /// Process starts and exits since the last call.
    fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>>;

    /// Bytes each PID sent and received since the last call.
    fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>>;

    /// Physical disk bytes each PID read and wrote since the last call.
    fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>>;

    /// File requests since the last call, including cached I/O.
    fn file_io(&mut self) -> anyhow::Result<crate::model::disk::FileIo>;

    fn cache_misses(&mut self) -> anyhow::Result<CacheCounts>;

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

    /// The kernel's memory (`model::kernel`): the drivers, pool use by tag
    /// and which driver files contain each tag, and, with administrator
    /// rights, the physical page database. What was read from driver files is
    /// kept for every user of the host, so only the first reading searches
    /// them all (~1.3 s; later ~35 ms, 6.4 MB kept).
    fn kernel_memory(&mut self) -> anyhow::Result<KernelMemory>;

    /// One bounded profile per host. Only its connection may collect the result.
    fn begin_profile(&mut self, id: ProcessId) -> anyhow::Result<()>;
    fn end_profile(&mut self) -> anyhow::Result<crate::model::inspection::Profile>;
}

/// A collector's use of one trace: whether it counts, and since when (its start
/// or the latest take), for rates over what it counted.
pub(crate) struct TraceUse {
    trace: Trace,
    /// `Privileged::generation` when counting started.
    generation: u64,
    /// None before trying, or after stopping.
    status: Option<TraceStatus>,
    since: Instant,
}

impl TraceUse {
    pub(crate) fn new(trace: Trace) -> Self {
        Self {
            trace,
            generation: 0,
            status: None,
            since: Instant::now(),
        }
    }

    pub(crate) fn counting(&self) -> bool {
        self.status.as_ref().is_some_and(TraceStatus::counting)
    }

    pub(crate) fn cache_issue(&self) -> Option<&CacheIssue> {
        match &self.status {
            Some(TraceStatus::CacheError(issue)) => Some(issue),
            _ => None,
        }
    }

    pub(crate) fn since(&self) -> Instant {
        self.since
    }

    /// Forgets a subscription made where the calls no longer run.
    fn follow(&mut self, privileged: &dyn Privileged) {
        let generation = privileged.generation();
        if generation != self.generation {
            self.generation = generation;
            self.status = None;
        }
    }

    /// Busy counters may be released between scans. Other failures wait for
    /// a new subscription.
    pub(crate) fn start(&mut self, privileged: &mut dyn Privileged) {
        self.follow(privileged);
        if !privileged.elevated()
            || (self.status.is_some() && !matches!(self.cache_issue(), Some(CacheIssue::Busy(_))))
        {
            return;
        }
        self.status = Some(match privileged.set_trace(self.trace, true) {
            Ok(status) => status,
            Err(e) => {
                tracing::debug!("{:?} trace: {e:#}", self.trace);
                if self.trace == Trace::Cache {
                    TraceStatus::CacheError(CacheIssue::Failed(None))
                } else {
                    TraceStatus::Inactive
                }
            }
        });
        if self.counting() {
            self.since = Instant::now();
        }
    }

    /// Stops counting; a later start may try again.
    pub(crate) fn stop(&mut self, privileged: &mut dyn Privileged) {
        if self.counting() {
            if let Err(e) = privileged.set_trace(self.trace, false) {
                tracing::debug!("{:?} trace: {e:#}", self.trace);
            }
        }
        self.status = None;
    }

    /// What was counted since the last take (`take`), and the time it covers;
    /// `None` while not counting.
    pub(crate) fn take<B>(
        &mut self,
        privileged: &mut dyn Privileged,
        take: impl FnOnce(&mut dyn Privileged) -> anyhow::Result<B>,
    ) -> Option<(B, Duration)> {
        self.follow(privileged);
        if !self.counting() {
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
    fn interrupted(&mut self) {}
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

impl Batch for crate::model::disk::FileIo {
    fn interrupted(&mut self) {
        self.interrupted = true;
    }

    fn merge(&mut self, other: &Self) {
        self.truncated |= other.truncated;
        self.lost_events += other.lost_events;
        self.lost_buffers += other.lost_buffers;
        self.interrupted |= other.interrupted;
        self.disk_unavailable |= other.disk_unavailable;
        for (&(pid, id, _), &stats) in &other.pending {
            self.defer(pid, id, stats);
        }
        for (&id, path) in &other.resolved {
            if self.resolved.len() < Self::MAX_ROWS {
                self.resolved.insert(id, path.clone());
            }
        }
        for (pid, path, stats) in other.named() {
            self.record(pid, path, stats);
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

/// What a trace counted since it was last asked, split where the latest
/// client joined: `before` is for the clients there before it, `after` for
/// every client.
#[derive(Default)]
struct Counted<B> {
    before: B,
    after: B,
}

impl<B: Default> Counted<B> {
    /// Counted with no split: all of it for every client.
    fn all(after: B) -> Self {
        Self {
            before: B::default(),
            after,
        }
    }
}

impl<B> From<[B; 2]> for Counted<B> {
    fn from([before, after]: [B; 2]) -> Self {
        Self { before, after }
    }
}

/// A client's batch, and whether it joined at the session's latest cut (and
/// so takes only what was counted after it).
#[derive(Default)]
struct Share<B> {
    batch: B,
    since_cut: bool,
    /// Deliver the final batch once even if the replacement trace cannot start.
    final_batch: bool,
}

/// One trace session shared by the clients counting with it: what it counts is
/// added to every subscribed client's batch, and each client takes its own.
struct Fan<S, B> {
    session: Option<S>,
    subscribers: HashMap<u64, Share<B>>,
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
    /// subscriber; returns whether the client counts. A client joining a
    /// session others keep running counts from now, or a client that left and
    /// came back would get what was counted while it was away: `cut` takes
    /// what the session counted so far, which goes to the subscribers already
    /// there, and splits what it counts next at now. Events reach the session
    /// a little after they happen, so the split is by their time, not their
    /// arrival.
    fn join(
        &mut self,
        client: u64,
        start: impl FnOnce() -> anyhow::Result<S>,
        cut: impl FnOnce(&S) -> Counted<B>,
        name: &str,
    ) -> bool {
        if self.subscribers.contains_key(&client) && self.session.is_some() {
            return true;
        }
        self.begin(client, start, cut)
            .inspect_err(|e| tracing::warn!("{name} trace unavailable: {e:#}"))
            .is_ok()
    }

    /// Start a new interval even if this client already subscribes. Keep
    /// the session alive and deliver all previous counts to other clients.
    fn begin<E>(
        &mut self,
        client: u64,
        start: impl FnOnce() -> Result<S, E>,
        cut: impl FnOnce(&S) -> Counted<B>,
    ) -> Result<(), E> {
        let since_cut = match &self.session {
            None => {
                self.session = Some(start()?);
                false
            }
            Some(session) => {
                let counted = cut(session);
                self.hand_out(&counted);
                for share in self.subscribers.values_mut() {
                    share.since_cut = false;
                }
                true
            }
        };
        self.subscribers.insert(
            client,
            Share {
                batch: B::default(),
                since_cut,
                final_batch: false,
            },
        );
        Ok(())
    }

    /// Adds what `make` gives (from the running session) to `client`'s batch.
    fn seed(&mut self, client: u64, make: impl FnOnce(&S) -> B) {
        if let (Some(session), Some(share)) = (&self.session, self.subscribers.get_mut(&client)) {
            share.batch.merge(&make(session));
        }
    }

    /// Hands what the session counted since any client's last call to every
    /// subscriber (`take`), then returns `client`'s batch.
    fn take(&mut self, client: u64, take: impl FnOnce(&S) -> Counted<B>) -> B {
        let Some(session) = &self.session else {
            return B::default();
        };
        let counted = take(session);
        self.hand_out(&counted);
        self.subscribers
            .get_mut(&client)
            .map(|share| {
                share.final_batch = false;
                std::mem::take(&mut share.batch)
            })
            .unwrap_or_default()
    }

    fn hand_out(&mut self, counted: &Counted<B>) {
        for share in self.subscribers.values_mut() {
            if !share.since_cut {
                share.batch.merge(&counted.before);
            }
            share.batch.merge(&counted.after);
        }
    }

    /// An external stop ends ProcessTrace without unsubscribing any client.
    /// Drain both sides of the old cut before opening a fresh session.
    #[cfg(windows)]
    fn read<E: std::fmt::Debug>(
        &mut self,
        client: u64,
        stopped: fn(&S) -> bool,
        start: fn() -> Result<S, E>,
        take: fn(&S) -> Counted<B>,
    ) -> anyhow::Result<B> {
        if !self.subscribers.contains_key(&client) {
            return Ok(B::default());
        }
        if self.session.as_ref().is_some_and(stopped) {
            if let Some(old) = self.session.take() {
                self.hand_out(&take(&old));
            }
            for share in self.subscribers.values_mut() {
                share.since_cut = false;
                share.final_batch = true;
                share.batch.interrupted();
            }
            tracing::warn!(
                "restarting interrupted {} session",
                std::any::type_name::<S>()
            );
        }
        if self.session.is_none() {
            match start() {
                Ok(session) => self.session = Some(session),
                Err(e) => {
                    let error = anyhow::anyhow!("restarting trace: {e:?}");
                    if let Some(share) = self.subscribers.get_mut(&client) {
                        if std::mem::take(&mut share.final_batch) {
                            tracing::warn!("{error}");
                            return Ok(std::mem::take(&mut share.batch));
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(self.take(client, take))
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Weak;
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use windows::Wdk::System::Threading::{
        NtQueryInformationThread, ThreadQuerySetWin32StartAddress,
    };
    use windows::Win32::Foundation::{CloseHandle, LocalFree, FILETIME, HANDLE, HLOCAL};
    use windows::Win32::System::ProcessStatus::{
        GetMappedFileNameW, GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessIoCounters, GetProcessTimes, GetThreadDescription,
        OpenProcess, OpenThread, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION,
        THREAD_QUERY_INFORMATION, THREAD_QUERY_LIMITED_INFORMATION,
    };

    use super::{CacheCounts, TraceStatus};
    use super::{
        Counted, Fan, IoTotals, Privileged, ProcessEnd, ProcessEvent, ScanRequest, ThreadDetail,
        ThreadQuery, Trace,
    };
    use crate::collectors::elevation;
    use crate::collectors::etw::{
        pmc::CacheEvents, DiskEvents, EnergyEvents, FileEvents, NetworkEvents, ProcessEvents,
    };
    use crate::collectors::identity;
    use crate::collectors::kernel::KernelCollector;
    use crate::collectors::process::ProcessLister;
    use crate::collectors::working_set::{ScanDetail, WorkingSetCollector};
    use crate::model::attribution::{attribute, Attribution};
    use crate::model::disk::DiskBytes;
    use crate::model::gpu::GpuAllocation;
    use crate::model::kernel::KernelMemory;
    use crate::model::network::Traffic;
    use crate::model::power::EnergyEvent;
    use crate::model::process_map::ProcessId;

    /// How often the driver list may be reloaded to find an unknown address.
    const DRIVER_RELOAD: std::time::Duration = std::time::Duration::from_secs(10);
    /// Kernel-mode addresses start here on x64; a thread starting there is a
    /// kernel thread, its routine in a driver.
    const KERNEL_SPACE: u64 = 0xFFFF_8000_0000_0000;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[derive(Default)]
    struct Traces {
        processes: Fan<ProcessEvents, Vec<ProcessEvent>>,
        network: Fan<NetworkEvents, HashMap<u32, Traffic>>,
        disk: Fan<DiskEvents, HashMap<u32, DiskBytes>>,
        files: Fan<FileEvents, crate::model::disk::FileIo>,
        cache: Fan<CacheEvents, CacheCounts>,
        energy: Fan<EnergyEvents, Vec<EnergyEvent>>,
    }

    struct ActiveProfile {
        client: u64,
        session: crate::collectors::etw::CpuProfile,
        // Dropping this wakes the deadline thread immediately.
        _deadline: std::sync::mpsc::Sender<()>,
    }

    struct Shared {
        profile: Mutex<Option<ActiveProfile>>,
        elevated: bool,
        next_client: AtomicU64,
        traces: Mutex<Traces>,
        /// Made when first needed: making it enables a privilege and prepares a
        /// scan; it keeps classifications to reuse between scans while some
        /// client that scanned is still there.
        scanner: Mutex<Scanner>,
        drivers: Mutex<Drivers>,
        /// What was read from driver files, kept between readings.
        kernel: Mutex<KernelCollector>,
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
                    profile: Mutex::new(None),
                    elevated: elevation::is_elevated(),
                    next_client: AtomicU64::new(1),
                    traces: Mutex::new(Traces::default()),
                    scanner: Mutex::new(Scanner::default()),
                    drivers: Mutex::new(Drivers::default()),
                    kernel: Mutex::new(KernelCollector::default()),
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
            lock(&self.shared.profile).take();
            *lock(&self.shared.traces) = Traces::default();
        }

        /// Searches the loaded drivers' files for the pools' tags now (~1 s of
        /// CPU), so that the first kernel reading a UI asks for takes ~35 ms
        /// plus the page database instead. The service does it once when it
        /// starts.
        pub fn prepare_kernel(&self) -> anyhow::Result<()> {
            lock(&self.shared.kernel).read(false).map(|_| ())
        }

        pub fn client(&self) -> HostClient {
            HostClient {
                shared: self.shared.clone(),
                id: self.shared.next_client.fetch_add(1, Ordering::Relaxed),
                handles: HashMap::new(),
                command_line_buf: vec![0; 1024],
                scans: false,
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
        /// It has scanned: one of [`Scanner::users`].
        scans: bool,
    }

    impl Drop for HostClient {
        fn drop(&mut self) {
            lock(&self.shared.profile).take_if(|p| p.client == self.id);
            let mut traces = lock(&self.shared.traces);
            traces.processes.leave(self.id);
            traces.network.leave(self.id);
            traces.disk.leave(self.id);
            traces.files.leave(self.id);
            traces.cache.leave(self.id);
            traces.energy.leave(self.id);
            drop(traces);
            if self.scans {
                // Bound first: the guard is released before a release that runs
                // at once locks the scanner again.
                let idle = lock(&self.shared.scanner).leave();
                if let Some(idle) = idle {
                    release_later(Arc::downgrade(&self.shared), idle);
                }
            }
        }
    }

    impl HostClient {
        /// Threads' start addresses, from this process's own process list,
        /// never from the caller: the service would otherwise name the driver
        /// at any kernel address a client sent, which tells where every
        /// driver is loaded. Read only when elevated: Windows reports kernel
        /// threads' start addresses as 0 otherwise, and a user-mode thread's
        /// start module is read from the thread itself.
        fn start_addresses(&self) -> HashMap<(u32, u32), u64> {
            if !self.shared.elevated {
                return HashMap::new();
            }
            let entries = match ProcessLister::default().entries_with_threads() {
                Ok(entries) => entries,
                Err(e) => {
                    tracing::debug!("start addresses: {e:#}");
                    return HashMap::new();
                }
            };
            entries
                .iter()
                .flat_map(|e| {
                    e.threads
                        .iter()
                        .map(move |t| ((e.memory.pid, t.tid), t.start_address))
                })
                .collect()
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

        fn set_trace(&mut self, trace: Trace, on: bool) -> anyhow::Result<TraceStatus> {
            if on && !self.shared.elevated {
                return Ok(TraceStatus::Inactive);
            }
            let mut traces = lock(&self.shared.traces);
            let id = self.id;
            if !on {
                match trace {
                    Trace::Processes => traces.processes.leave(id),
                    Trace::Network => traces.network.leave(id),
                    Trace::Disk => traces.disk.leave(id),
                    Trace::Files => traces.files.leave(id),
                    Trace::Cache => traces.cache.leave(id),
                    Trace::Energy => traces.energy.leave(id),
                }
                return Ok(TraceStatus::Inactive);
            }
            let counting = match trace {
                Trace::Processes => {
                    traces
                        .processes
                        .join(id, ProcessEvents::start, take_process_events, "process")
                }
                Trace::Network => {
                    traces
                        .network
                        .join(id, NetworkEvents::start, cut_network_traffic, "network")
                }
                Trace::Files => {
                    traces
                        .files
                        .join(id, FileEvents::start, |e| e.take(true).into(), "file")
                }
                Trace::Disk => traces.disk.join(id, DiskEvents::start, cut_disk_io, "disk"),
                Trace::Cache => match traces
                    .cache
                    .begin(id, CacheEvents::start, |e| e.take(true).into())
                {
                    Ok(()) => true,
                    Err(issue) => return Ok(TraceStatus::CacheError(issue)),
                },
                Trace::Energy => {
                    let joining = !traces.energy.subscribers.contains_key(&id);
                    let counts =
                        traces
                            .energy
                            .join(id, EnergyEvents::start, take_energy_events, "energy");
                    if counts && joining {
                        // E3 estimates about once a minute: a client joining
                        // gets the latest estimate at once, not a minute later.
                        traces.energy.seed(id, EnergyEvents::latest);
                    }
                    counts
                }
            };
            Ok(if counting {
                TraceStatus::Counting
            } else {
                TraceStatus::Inactive
            })
        }

        fn process_events(&mut self) -> anyhow::Result<Vec<ProcessEvent>> {
            lock(&self.shared.traces).processes.read(
                self.id,
                ProcessEvents::stopped,
                ProcessEvents::start,
                take_process_events,
            )
        }

        fn network_traffic(&mut self) -> anyhow::Result<HashMap<u32, Traffic>> {
            lock(&self.shared.traces).network.read(
                self.id,
                NetworkEvents::stopped,
                NetworkEvents::start,
                take_network_traffic,
            )
        }

        fn disk_io(&mut self) -> anyhow::Result<HashMap<u32, DiskBytes>> {
            lock(&self.shared.traces).disk.read(
                self.id,
                DiskEvents::stopped,
                DiskEvents::start,
                take_disk_io,
            )
        }

        fn file_io(&mut self) -> anyhow::Result<crate::model::disk::FileIo> {
            lock(&self.shared.traces).files.read(
                self.id,
                FileEvents::stopped,
                FileEvents::start,
                |e| e.take(false).into(),
            )
        }

        fn cache_misses(&mut self) -> anyhow::Result<CacheCounts> {
            lock(&self.shared.traces).cache.read(
                self.id,
                CacheEvents::stopped,
                CacheEvents::start,
                |e| e.take(false).into(),
            )
        }

        fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
            lock(&self.shared.traces).energy.read(
                self.id,
                EnergyEvents::stopped,
                EnergyEvents::start,
                take_energy_events,
            )
        }

        fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
            anyhow::ensure!(
                self.shared.elevated,
                "the allocation trace needs administrator rights"
            );
            crate::collectors::graphics::allocations()
        }

        fn kernel_memory(&mut self) -> anyhow::Result<KernelMemory> {
            lock(&self.shared.kernel).read(self.shared.elevated)
        }

        fn begin_profile(&mut self, id: ProcessId) -> anyhow::Result<()> {
            anyhow::ensure!(
                self.shared.elevated,
                "profiling requires administrator rights"
            );
            let mut slot = lock(&self.shared.profile);
            anyhow::ensure!(slot.is_none(), "another inspection is recording");
            let session = crate::collectors::etw::CpuProfile::start(id)?;
            // A stalled client must not leave a system logger running indefinitely.
            let (deadline, done) = std::sync::mpsc::channel();
            let shared = Arc::downgrade(&self.shared);
            let client = self.id;
            std::thread::Builder::new()
                .name("profile-limit".into())
                .spawn(move || {
                    if let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                        done.recv_timeout(Duration::from_secs(65))
                    {
                        if let Some(host) = shared.upgrade() {
                            let mut profile = lock(&host.profile);
                            // Recheck under the lock in case the client already started another.
                            if matches!(done.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
                            {
                                profile.take_if(|p| p.client == client);
                            }
                        }
                    }
                })?;
            *slot = Some(ActiveProfile {
                client,
                session,
                _deadline: deadline,
            });
            Ok(())
        }

        fn end_profile(&mut self) -> anyhow::Result<crate::model::inspection::Profile> {
            let active = lock(&self.shared.profile)
                .take_if(|p| p.client == self.id)
                .ok_or_else(|| anyhow::anyhow!("no active inspection"))?;
            active.session.finish()
        }

        fn thread_details(&mut self, threads: &[ThreadQuery]) -> anyhow::Result<Vec<ThreadDetail>> {
            let mut processes: HashMap<u32, Option<OwnedHandle>> = HashMap::new();
            let addresses = self.start_addresses();
            let mut drivers = lock(&self.shared.drivers);
            Ok(threads
                .iter()
                .map(|t| {
                    let start_address = addresses.get(&(t.pid, t.tid)).copied().unwrap_or_default();
                    if start_address >= KERNEL_SPACE {
                        return ThreadDetail {
                            name: None,
                            start: drivers.at(start_address),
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
            let mut shared = lock(&self.shared.scanner);
            let scanner = shared.join(&mut self.scans)?;
            scanner.set_recheck_interval(request.recheck);
            scanner.set_detail(ScanDetail {
                match_contents: request.match_contents,
                classify_private: request.classify_private,
            });
            let (scan, apps) = scanner.scan_for(&request.processes)?;
            Ok(attribute(&scan, &apps))
        }
    }

    /// How long the scanner is kept after the last client that scanned left:
    /// RWPI opened again within it (closed and reopened, restarted) scans
    /// warm, ~0.27–0.42 s sooner; after it, the scanner's memory is freed.
    const SCANNER_GRACE: Duration = Duration::from_secs(5 * 60);

    /// The memory scanner and the clients that scan with it. It keeps what it
    /// read of every process to reuse in the next scan (~190 MB elevated), so
    /// it is dropped [`SCANNER_GRACE`] after the last client that scanned
    /// left, unless one scanned since: an idle service holds no memory for
    /// it.
    #[derive(Default)]
    struct Scanner {
        collector: Option<WorkingSetCollector>,
        users: usize,
        /// Changes whenever the users change, so a release planned when the
        /// last one left knows whether one came since.
        idle: u64,
    }

    impl Scanner {
        /// The collector, made when missing; counts the client (`scans`) on
        /// its first scan.
        fn join(&mut self, scans: &mut bool) -> anyhow::Result<&mut WorkingSetCollector> {
            if !*scans {
                *scans = true;
                self.users += 1;
                self.idle += 1;
            }
            let collector = match self.collector.take() {
                Some(collector) => collector,
                None => WorkingSetCollector::new()?,
            };
            Ok(self.collector.insert(collector))
        }

        /// A client that scanned left; when it was the last and the collector
        /// is kept, returns the mark to [`release`](Self::release) it by.
        fn leave(&mut self) -> Option<u64> {
            self.users = self.users.saturating_sub(1);
            self.idle += 1;
            (self.users == 0 && self.collector.is_some()).then_some(self.idle)
        }

        /// Drops the collector if nobody scanned since the last client left
        /// with mark `idle`.
        fn release(&mut self, idle: u64) {
            if self.users == 0 && self.idle == idle {
                self.collector = None;
            }
        }

        #[cfg(test)]
        fn kept(&self) -> bool {
            self.collector.is_some()
        }
    }

    /// What a trace session counted since it was last asked.
    fn take_process_events(events: &ProcessEvents) -> Counted<Vec<ProcessEvent>> {
        // Events up to now arrive within milliseconds instead of with the
        // once-a-second buffer flush.
        events.flush();
        // Not split: a client joining again may get a start or exit from just
        // before, which `ExitTracker` matches to the processes it knows.
        Counted::all(events.drain())
    }

    fn take_network_traffic(events: &NetworkEvents) -> Counted<HashMap<u32, Traffic>> {
        events.flush();
        let (traffic, count) = events.take();
        tracing::trace!("{count} network events");
        traffic.into()
    }

    fn cut_network_traffic(events: &NetworkEvents) -> Counted<HashMap<u32, Traffic>> {
        events.flush();
        events.cut().into()
    }

    fn take_disk_io(events: &DiskEvents) -> Counted<HashMap<u32, DiskBytes>> {
        events.flush();
        let (bytes, count) = events.take();
        tracing::trace!("{count} disk events");
        bytes.into()
    }

    fn cut_disk_io(events: &DiskEvents) -> Counted<HashMap<u32, DiskBytes>> {
        events.flush();
        events.cut().into()
    }

    fn take_energy_events(events: &EnergyEvents) -> Counted<Vec<EnergyEvent>> {
        events.flush();
        // Not split: a joining client is seeded with the latest estimate anyway.
        Counted::all(events.take())
    }

    /// Releases the scanner [`SCANNER_GRACE`] from now unless a client
    /// scanned since: a thread that sleeps once and ends, holding the host
    /// only weakly. Without a thread, it is released at once.
    fn release_later(shared: Weak<Shared>, idle: u64) {
        let later = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("rwpi-scanner-release".into())
            .spawn(move || {
                std::thread::sleep(SCANNER_GRACE);
                release(&later, idle);
            });
        if let Err(e) = spawned {
            tracing::warn!("cannot wait to release the scanner, releasing it now: {e}");
            release(&shared, idle);
        }
    }

    fn release(shared: &Weak<Shared>, idle: u64) {
        if let Some(shared) = shared.upgrade() {
            lock(&shared.scanner).release(idle);
        }
    }

    #[cfg(test)]
    mod scanner_tests {
        use super::*;

        /// Kept while any client that scanned is there, also through clients
        /// that never scanned (the service's chart history holds one for
        /// good), and for the grace period after the last that scanned left.
        #[test]
        fn the_scanner_is_kept_while_clients_scan_and_for_a_grace_period() {
            let host = Host::new();
            let scanner = || lock(&host.shared.scanner);
            let history = host.client();
            let (mut first, mut second) = (host.client(), host.client());
            scanner().join(&mut first.scans).expect("scanner");
            scanner().join(&mut second.scans).expect("scanner");
            // Counted once per client, however often it scans.
            scanner().join(&mut first.scans).expect("scanner");
            assert_eq!(scanner().users, 2);
            drop(first);
            assert!(scanner().kept(), "the second client still scans");
            drop(second);
            drop(history);
            assert!(scanner().kept(), "kept for the grace period");
            assert_eq!(scanner().users, 0);
        }

        /// Released when the grace period ends, unless a client scanned in it.
        #[test]
        fn a_client_scanning_in_the_grace_period_keeps_the_scanner() {
            let mut scanner = Scanner::default();
            let (mut first, mut second) = (false, false);
            scanner.join(&mut first).expect("scanner");
            let idle = scanner.leave().expect("the last one left: release planned");
            scanner.join(&mut second).expect("scanner");
            scanner.release(idle);
            assert!(scanner.kept(), "scanned again within the grace period");
            let idle = scanner.leave().expect("release planned");
            scanner.release(idle);
            assert!(!scanner.kept(), "released after it");
            // Nothing to release: nothing planned.
            let mut third = false;
            scanner.join(&mut third).expect("scanner");
            scanner.collector = None;
            assert_eq!(scanner.leave(), None);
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
        Ok(crate::collectors::drivers::modules()?
            .into_iter()
            .filter(|m| m.base != 0)
            .map(|m| Driver {
                base: m.base,
                size: m.size,
                name: m.name,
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
    use crate::model::kernel::KernelMemory;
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

        pub fn prepare_kernel(&self) -> anyhow::Result<()> {
            Ok(())
        }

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
        fn set_trace(&mut self, _trace: Trace, _on: bool) -> anyhow::Result<super::TraceStatus> {
            Ok(super::TraceStatus::Inactive)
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
        fn file_io(&mut self) -> anyhow::Result<crate::model::disk::FileIo> {
            Ok(Default::default())
        }
        fn cache_misses(&mut self) -> anyhow::Result<super::CacheCounts> {
            Ok(Default::default())
        }
        fn energy_events(&mut self) -> anyhow::Result<Vec<EnergyEvent>> {
            Ok(Vec::new())
        }
        fn gpu_allocations(&mut self) -> anyhow::Result<Vec<GpuAllocation>> {
            Ok(Vec::new())
        }
        fn kernel_memory(&mut self) -> anyhow::Result<KernelMemory> {
            anyhow::bail!("kernel memory is only available on Windows")
        }
        fn begin_profile(&mut self, _: ProcessId) -> anyhow::Result<()> {
            anyhow::bail!("profiling is only available on Windows")
        }
        fn end_profile(&mut self) -> anyhow::Result<crate::model::inspection::Profile> {
            anyhow::bail!("profiling is only available on Windows")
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
    fn cache_counts_follow_elapsed_time_and_pid_lifetime() {
        let mut a = CacheCounts::default();
        a.record(7, 11, 4);
        let mut b = CacheCounts::default();
        b.record(7, 9, 6);
        b.record(3, 10, 0);
        a.merge(&b);
        let span = Duration::from_millis(500);
        assert_eq!(a.rate(7, 9, span), Some(20));
        assert_eq!(a.rate(7, 10, span), None);
        assert_eq!(a.rate(7, 0, Duration::ZERO), None);
        assert_eq!(a.rate(3, 9, span), Some(0));
        assert_eq!(a.rate(5, 9, span), None);
    }

    fn traffic(received: u64) -> HashMap<u32, Traffic> {
        HashMap::from([(
            7,
            Traffic {
                received,
                ..Traffic::default()
            },
        )])
    }

    fn received(batch: &HashMap<u32, Traffic>) -> u64 {
        batch.get(&7).map_or(0, |t| t.received)
    }

    #[test]
    #[cfg(windows)]
    fn failed_restart_returns_each_final_batch_once_then_retries() {
        use crate::model::disk::FileIo;
        let mut fan: Fan<u32, FileIo> = Fan::default();
        for client in 1..=2 {
            assert!(fan.join(client, || Ok(0), |_| Counted::default(), "files"));
        }
        fn take(_: &u32) -> Counted<FileIo> {
            let mut io = FileIo::default();
            io.lost_events = 9;
            Counted::all(io)
        }
        for client in 1..=2 {
            let io = fan.read(client, |_| true, || Err(()), take).unwrap();
            assert!(io.interrupted);
            assert_eq!(io.lost_events, 9);
            assert!(fan.read(client, |_| true, || Err(()), take).is_err());
        }
        let next = fan
            .read(1, |_| false, || Ok::<_, ()>(1), |_| Counted::default())
            .unwrap();
        assert!(!next.incomplete());
        assert_eq!(fan.session, Some(1));
    }

    #[test]
    #[cfg(windows)]
    fn interrupted_session_drains_before_restarting_and_warns_every_client() {
        use crate::model::disk::FileIo;
        let mut fan: Fan<u32, FileIo> = Fan::default();
        for client in 1..=2 {
            assert!(fan.join(client, || Ok(0), |_| Counted::default(), "files"));
        }
        fn take(session: &u32) -> Counted<FileIo> {
            let mut io = FileIo::default();
            if *session == 0 {
                io.lost_events = 17;
                io.lost_buffers = 2;
            }
            Counted::all(io)
        }
        for client in 1..=2 {
            let io = fan
                .read(client, |s| *s == 0, || Ok::<_, ()>(1), take)
                .unwrap();
            assert!(io.interrupted && io.incomplete());
            assert_eq!((io.lost_events, io.lost_buffers), (17, 2));
        }
        assert_eq!(fan.session, Some(1));
        assert!(!fan
            .read(1, |_| false, || Err(()), take)
            .unwrap()
            .incomplete());
    }

    #[test]
    fn clearing_one_subscription_preserves_other_clients_and_splits_late_events() {
        let mut fan: Fan<u32, HashMap<u32, Traffic>> = Fan::default();
        for id in [1, 2] {
            assert!(fan.join(id, || Ok(0), |_| Counted::default(), "test"));
        }
        fan.begin::<()>(
            1,
            || unreachable!("keep the recorder"),
            |_| Counted::all(traffic(10)),
        )
        .unwrap();
        let split = Counted {
            before: traffic(3),
            after: traffic(5),
        };
        assert_eq!(fan.take(1, |_| split), traffic(5));
        assert_eq!(fan.take(2, |_| Counted::default()), traffic(18));
    }

    #[test]
    fn each_subscriber_takes_its_own_share_of_a_trace() {
        let mut fan: Fan<u32, HashMap<u32, Traffic>> = Fan::default();
        let start = || Ok(0u32);
        assert!(fan.join(1, start, |_| Counted::default(), "test"));
        assert!(fan.join(2, start, |_| Counted::default(), "test"));
        let counted = |_: &u32| Counted::all(traffic(10));
        // Client 1 takes; client 2's share waits for it.
        assert_eq!(received(&fan.take(1, counted)), 10);
        assert_eq!(received(&fan.take(2, counted)), 20, "its share and the new");
        assert_eq!(received(&fan.take(1, counted)), 20);
        // Unsubscribed: nothing; the session stops after the last one.
        fan.leave(1);
        assert!(fan.take(1, counted).is_empty());
        assert!(fan.session.is_some());
        fan.leave(2);
        assert!(fan.session.is_none());
    }

    #[test]
    fn a_client_coming_back_counts_from_then_not_while_it_was_away() {
        let mut fan: Fan<u32, HashMap<u32, Traffic>> = Fan::default();
        assert!(fan.join(1, || Ok(0), |_| Counted::default(), "test"));
        assert!(fan.join(2, || Ok(0), |_| Counted::default(), "test"));
        // Client 2 leaves; client 1 keeps the session running, which counted
        // 10 before client 2 comes back.
        fan.leave(2);
        assert!(fan.join(
            2,
            || unreachable!("running"),
            |_| Counted::all(traffic(10)),
            "test"
        ));
        // Joining again while subscribed cuts nothing.
        assert!(fan.join(2, || unreachable!("running"), |_| unreachable!(), "test"));
        // Events reach the session late: 3 stamped before client 2 came back
        // arrive after it, with 5 stamped after.
        let late = |_: &u32| Counted {
            before: traffic(3),
            after: traffic(5),
        };
        assert_eq!(received(&fan.take(2, late)), 5, "only after it came back");
        assert_eq!(
            received(&fan.take(1, |_| Counted::default())),
            18,
            "all of it"
        );
        // The next client to join ends client 2's split: from then on, what
        // was stamped before the new cut is client 2's too.
        assert!(fan.join(
            3,
            || unreachable!("running"),
            |_| Counted::default(),
            "test"
        ));
        assert_eq!(received(&fan.take(2, late)), 8);
        assert_eq!(received(&fan.take(3, |_| Counted::default())), 5);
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
        assert!(fan.join(1, || Ok(event(1)), |_| Counted::default(), "test"));
        assert!(fan.join(
            2,
            || unreachable!("running already"),
            |_| Counted::default(),
            "test"
        ));
        fan.seed(2, |latest| vec![latest.clone()]);
        // The latest comes before what is new.
        assert_eq!(
            fan.take(2, |_| Counted::all(vec![event(2)])),
            [event(1), event(2)]
        );
        // Not subscribed: nothing to seed.
        fan.seed(3, |latest| vec![latest.clone()]);
        assert!(fan.take(3, |_| Counted::default()).is_empty());
    }
}

/// Each privileged call against work whose effect is known, where the calls
/// run: in this process, or with `RWPI_TEST_THROUGH_SERVICE` set, in the
/// installed RWPI service (`privileged_for_tests`). They need administrator
/// rights and are skipped without them. When the test process itself is
/// unelevated, each also checks that the calls reach what it cannot.
/// (Process events, network traffic and GPU allocations are checked through
/// the same switch by `app_cpu`'s, `app_network`'s and `gpu_usage`'s tests.)
#[cfg(all(test, windows))]
mod live {
    use super::{Host, Privileged, ScanRequest, ThreadQuery, Trace};
    use crate::collectors::elevation::is_elevated;
    use crate::collectors::process::{ProcessEntry, ProcessLister};
    use crate::model::disk::DiskBytes;
    use crate::model::power::EnergyEvent;
    use crate::model::process_map::ProcessId;
    use crate::service::source::privileged_for_tests;
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    /// Where the calls run, if they run with administrator rights.
    fn elevated() -> Option<Box<dyn Privileged>> {
        let p = privileged_for_tests().expect("privileged calls");
        if p.elevated() {
            Some(p)
        } else {
            eprintln!("skipped: the calls run without administrator rights");
            None
        }
    }

    fn id(e: &ProcessEntry) -> ProcessId {
        ProcessId {
            pid: e.memory.pid,
            create_time: e.create_time,
        }
    }

    /// A host in this process shows what the calls reach beyond it, when this
    /// process is unelevated.
    fn this_process() -> Option<super::HostClient> {
        (!is_elevated()).then(|| Host::new().client())
    }

    /// Service hosts (`svchost.exe`) run as SYSTEM and the service accounts:
    /// their command lines name their group (`-k`), and their threads start
    /// in a module. System's threads start in a driver.
    #[test]
    fn reads_command_lines_and_threads_of_other_users_processes() {
        let Some(mut p) = elevated() else { return };
        let entries = ProcessLister::default()
            .entries_with_threads()
            .expect("process list");
        let entries = &entries;
        let hosts: Vec<&ProcessEntry> = entries
            .iter()
            .filter(|e| e.memory.name.eq_ignore_ascii_case("svchost.exe"))
            .collect();
        assert!(hosts.len() > 10, "{} service hosts", hosts.len());
        let ids: Vec<ProcessId> = hosts.iter().map(|e| id(e)).collect();
        let with_group = |lines: &[Option<String>]| {
            lines
                .iter()
                .filter(|l| l.as_deref().is_some_and(|l| l.contains(" -k ")))
                .count()
        };
        let read = with_group(&p.command_lines(&ids).expect("command lines"));
        eprintln!("command lines of {read} of {} service hosts", ids.len());
        // The service hands them to a client that is not elevated (this one,
        // unelevated, through the service) only when allowed.
        let withheld = !is_elevated()
            && std::env::var_os(crate::service::source::TEST_THROUGH_SERVICE_VARIABLE).is_some()
            && !crate::collectors::service_control::command_lines_unelevated();
        if withheld {
            eprintln!("withheld from this unelevated client, as set");
            assert_eq!(read, 0);
        } else {
            // Protected ones refuse even administrators.
            assert!(read * 10 >= ids.len() * 8);
        }

        let threads: Vec<ThreadQuery> = hosts
            .iter()
            .flat_map(|e| {
                e.threads.iter().take(3).map(|t| ThreadQuery {
                    pid: e.memory.pid,
                    tid: t.tid,
                })
            })
            .collect();
        let started =
            |details: &[super::ThreadDetail]| details.iter().filter(|d| d.start.is_some()).count();
        let named = started(&p.thread_details(&threads).expect("thread details"));
        eprintln!(
            "start modules of {named} of {} service host threads",
            threads.len()
        );
        assert!(named * 10 >= threads.len() * 8);

        let system = entries
            .iter()
            .find(|e| e.memory.pid == 4)
            .expect("System is listed");
        // The calls read the start addresses themselves (unelevated, Windows
        // reports them as 0) and name each thread's driver.
        let kernel: Vec<ThreadQuery> = system
            .threads
            .iter()
            .take(40)
            .map(|t| ThreadQuery { pid: 4, tid: t.tid })
            .collect();
        let details = p.thread_details(&kernel).expect("thread details");
        let drivers: Vec<&str> = details.iter().filter_map(|d| d.start.as_deref()).collect();
        eprintln!(
            "drivers of {} of {} kernel threads: {:?}",
            drivers.len(),
            kernel.len(),
            &drivers[..drivers.len().min(8)]
        );
        assert!(drivers.len() * 10 >= kernel.len() * 9);
        assert!(drivers.iter().all(|d| {
            let d = d.to_ascii_lowercase();
            d.ends_with(".sys") || d.ends_with(".exe") || d.ends_with(".dll")
        }));

        if let Some(mut here) = this_process() {
            let here_read = with_group(&here.command_lines(&ids).expect("command lines"));
            let here_named = started(&here.thread_details(&threads).expect("thread details"));
            let here_drivers = started(&here.thread_details(&kernel).expect("thread details"));
            eprintln!(
                "unelevated here: {here_read} command lines, {here_named} start modules, \
                 {here_drivers} drivers"
            );
            assert!(withheld || here_read < read);
            assert!(here_named < named && here_drivers < drivers.len());
        }
    }

    /// Processes of other users (services, SYSTEM) are opened, and how one
    /// of them ended is read through its handle. Waits until one exits:
    /// minutes at most on a desktop, so it runs only when asked for.
    #[test]
    #[ignore = "waits up to 5 minutes for another user's process to exit"]
    fn reads_how_other_users_processes_ended() {
        let Some(mut p) = elevated() else { return };
        let mut here = this_process();
        let mut lister = ProcessLister::default();
        let mut seen: HashMap<ProcessId, bool> = HashMap::new();
        let mut watched: HashMap<ProcessId, String> = HashMap::new();
        let deadline = Instant::now() + Duration::from_secs(300);
        let ended = loop {
            let entries = lister.entries().expect("process list");
            let new: Vec<&ProcessEntry> = entries
                .iter()
                .filter(|e| !seen.contains_key(&id(e)))
                .collect();
            let ids: Vec<ProcessId> = new.iter().map(|e| id(e)).collect();
            let opened = p.open_processes(&ids).expect("open");
            let opened_here = match &mut here {
                Some(here) => {
                    let opened = here.open_processes(&ids).expect("open");
                    here.close_processes(&ids).expect("close");
                    opened
                }
                None => vec![false; ids.len()],
            };
            for (i, e) in new.iter().enumerate() {
                let theirs = opened[i] && !opened_here[i];
                seen.insert(ids[i], theirs);
                if theirs {
                    watched.insert(ids[i], e.memory.name.clone());
                }
            }
            let mine: Vec<ProcessId> = ids
                .iter()
                .zip(opened.iter().zip(&opened_here))
                .filter(|(_, (&there, &here))| there && here)
                .map(|(id, _)| *id)
                .collect();
            p.close_processes(&mine).expect("close");
            if here.is_some() {
                let reached = seen.values().filter(|&&theirs| theirs).count();
                assert!(reached > 0, "the calls open processes this one cannot");
            }
            let keys: Vec<ProcessId> = watched.keys().copied().collect();
            let ends = p.process_ends(&keys).expect("ends");
            if let Some((id, end)) = keys.iter().zip(ends).find_map(|(k, e)| e.map(|e| (*k, e))) {
                break Some((id, end));
            }
            if Instant::now() > deadline {
                break None;
            }
            std::thread::sleep(Duration::from_secs(2));
        };
        eprintln!(
            "{} processes this one cannot open were watched",
            watched.len()
        );
        let (id, end) = ended.expect("no other user's process exited in 5 minutes");
        eprintln!("{} ({}) ended: {end:?}", watched[&id], id.pid);
        assert!(end.exit_time > id.create_time);
        assert!(end.exit_code.is_some());
        assert!(end.io.is_some());
    }

    /// This process's unbuffered disk I/O is counted to it.
    #[test]
    fn counts_disk_io_of_this_process() {
        let Some(mut p) = elevated() else { return };
        assert!(
            p.set_trace(Trace::Disk, true).expect("start").counting(),
            "counting"
        );
        p.disk_io().expect("disk I/O");
        const BYTES: usize = 4 << 20;
        crate::collectors::etw::unbuffered_write_and_read(BYTES);
        let pid = std::process::id();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut own = DiskBytes::default();
        while (own.read < BYTES as u64 || own.written < BYTES as u64) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
            if let Some(b) = p.disk_io().expect("disk I/O").get(&pid) {
                own.add(*b);
            }
        }
        p.set_trace(Trace::Disk, false).expect("stop");
        assert!(own.written >= BYTES as u64, "{own:?}");
        assert!(own.read >= BYTES as u64, "{own:?}");
    }

    /// Windows' energy estimate: at once when the session already runs (the
    /// service keeps it while it keeps the charts' history), else within
    /// about a minute.
    #[test]
    fn receives_windows_energy_estimates() {
        let Some(mut p) = elevated() else { return };
        let started = Instant::now();
        assert!(
            p.set_trace(Trace::Energy, true).expect("start").counting(),
            "counting"
        );
        let deadline = started + Duration::from_secs(75);
        let cycle = loop {
            let cycle = p
                .energy_events()
                .expect("energy events")
                .into_iter()
                .find_map(|e| match e {
                    EnergyEvent::Cycle(c) if !c.records.is_empty() => Some(c),
                    _ => None,
                });
            if cycle.is_some() || Instant::now() > deadline {
                break cycle;
            }
            std::thread::sleep(Duration::from_secs(1));
        };
        p.set_trace(Trace::Energy, false).expect("stop");
        let cycle = cycle.expect("an estimate within 75 s");
        eprintln!(
            "estimate after {:?}: {} records over {} ms",
            started.elapsed(),
            cycle.records.len(),
            cycle.duration_ms
        );
        assert!(cycle.records.len() > 10);
        assert!(cycle.records.iter().any(|r| r.cpu > 0));
    }

    /// The kernel's memory with the physical page database, which needs
    /// administrator rights, and the driver files only they can read.
    #[test]
    fn reads_kernel_pages_and_protected_driver_files() {
        let Some(mut p) = elevated() else { return };
        let kernel = p.kernel_memory().expect("kernel memory");
        let pages = kernel
            .pages
            .as_ref()
            .unwrap_or_else(|| panic!("no page database: {:?}", kernel.pages_missing));
        assert!(pages.images.len() > 50);
        assert!(!pages.big_pool.is_empty());
        eprintln!("unreadable driver files: {:?}", kernel.unreadable_names());
        if let Some(mut here) = this_process() {
            let here = here.kernel_memory().expect("kernel memory");
            assert!(here.pages.is_none());
            eprintln!("unreadable here: {:?}", here.unreadable_names());
            assert!(kernel.unreadable.len() <= here.unreadable.len());
        }
    }

    /// A memory scan reads other users' processes.
    #[test]
    fn scans_other_users_processes() {
        let Some(mut p) = elevated() else { return };
        let request = ScanRequest {
            match_contents: false,
            classify_private: false,
            ..ScanRequest::default()
        };
        let scan = p.scan(&request).expect("scan");
        eprintln!(
            "{} of {} processes unreadable",
            scan.inaccessible_processes,
            scan.processes.len()
        );
        // Protected processes refuse even administrators.
        assert!(scan.inaccessible_processes * 5 < scan.processes.len());
        if let Some(mut here) = this_process() {
            let here = here.scan(&request).expect("scan");
            eprintln!("unreadable here: {}", here.inaccessible_processes);
            assert!(scan.inaccessible_processes < here.inaccessible_processes);
        }
    }

    /// How long scans take where the calls run, with the UI's settings and
    /// its refresh (5 s): the service against an elevated UI. Run it in a
    /// release build, through the service and elevated.
    #[test]
    #[ignore = "measurement: six scans 5 s apart"]
    fn measure_scan_times() {
        let Some(mut p) = elevated() else { return };
        let request = ScanRequest {
            match_contents: true,
            classify_private: true,
            ..ScanRequest::default()
        };
        let mut times = Vec::new();
        for i in 0..6 {
            if i > 0 {
                std::thread::sleep(Duration::from_secs(5));
            }
            let started = Instant::now();
            let scan = p.scan(&request).expect("scan");
            times.push((scan.scan_duration, started.elapsed()));
        }
        for (i, (scan, call)) in times.iter().enumerate() {
            eprintln!(
                "scan {i}: {} ms in the scanner, {} ms the call",
                scan.as_millis(),
                call.as_millis()
            );
        }
    }
}
