//! Cache misses counted at context switches. The experiment also keeps
//! per-thread counts and compares the two architectural profile sources.

use std::collections::HashMap;
use std::mem::size_of;
use std::os::windows::io::AsRawHandle;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use anyhow::{ensure, Context as _};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, ThreadGuid, TracePmcCounterListInfo, TracePmcEventListInfo,
    TracePmcSessionInformation, TraceProfileSourceListInfo, TraceQueryInformation,
    TraceSetInformation, CLASSIC_EVENT_ID, CONTROLTRACE_HANDLE, EVENT_HEADER_EXT_TYPE_PMC_COUNTERS,
    EVENT_RECORD, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_FLAG_CSWITCH, EVENT_TRACE_FLAG_THREAD,
    EVENT_TRACE_REAL_TIME_MODE, EVENT_TRACE_SYSTEM_LOGGER_MODE, PROFILE_SOURCE_INFO,
};
use windows::Win32::System::Threading::GetThreadTimes;

use super::{check, Consumer, Properties, Session};
use crate::collectors::power::filetime_now;
use crate::collectors::privileged::CacheCounts;
use crate::collectors::process::ProcessLister;
use crate::model::attribution::{CacheIssue, CounterSession};

const SWITCH: u8 = 36;
const START: u8 = 1;
const END: u8 = 2;
const RUNDOWN: u8 = 3;

/// Names as listed by `wpr -pmcsources`. IDs depend on the hardware.
pub fn profile_sources() -> anyhow::Result<HashMap<String, u32>> {
    let mut buf = vec![0u64; 8192];
    let mut returned = 0;
    // SAFETY: the buffer is writable for its whole length, 8-byte aligned.
    let status = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE::default(),
            TraceProfileSourceListInfo,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            Some(&mut returned),
        )
    };
    check(status, "TraceQueryInformation(TraceProfileSourceListInfo)")?;
    ensure!(
        returned as usize <= buf.len() * 8,
        "invalid profile source list size"
    );
    // SAFETY: the initialized buffer contains at least the returned number of bytes.
    let mut bytes =
        unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), returned as usize) };
    let mut sources = HashMap::new();
    while bytes.len() >= size_of::<PROFILE_SOURCE_INFO>() {
        // SAFETY: one complete header is available, possibly unaligned.
        let info = unsafe {
            bytes
                .as_ptr()
                .cast::<PROFILE_SOURCE_INFO>()
                .read_unaligned()
        };
        let next = info.NextEntryOffset as usize;
        let end = if next == 0 { bytes.len() } else { next };
        let start = std::mem::offset_of!(PROFILE_SOURCE_INFO, Description);
        let name: Vec<_> = bytes
            .get(start..end)
            .context("invalid profile source description")?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&pair| u16::from_le_bytes(pair))
            .take_while(|&c| c != 0)
            .collect();
        sources.insert(String::from_utf16_lossy(&name), info.Source);
        if next == 0 {
            break;
        }
        bytes = &bytes[next..];
    }
    Ok(sources)
}

/// Check immediately before requesting counters. A competing trace can still
/// start after this query, so Windows must also accept both configuration calls.
fn counter_sessions() -> anyhow::Result<Vec<CounterSession>> {
    let mut sessions = [0u64; 1024];
    let mut returned = 0;
    // SAFETY: a zero handle queries every session. The aligned buffer and
    // returned byte count are writable for the duration of the call.
    let status = unsafe {
        TraceQueryInformation(
            CONTROLTRACE_HANDLE::default(),
            TracePmcSessionInformation,
            sessions.as_mut_ptr().cast(),
            std::mem::size_of_val(&sessions) as u32,
            Some(&mut returned),
        )
    };
    check(status, "checking for active hardware-counter sessions")?;
    if returned == 0 {
        return Ok(Vec::new());
    }
    ensure!(
        returned as usize <= std::mem::size_of_val(&sessions),
        "invalid session list size"
    );
    // SAFETY: the initialized output buffer covers all returned bytes.
    let bytes =
        unsafe { std::slice::from_raw_parts(sessions.as_ptr().cast::<u8>(), returned as usize) };
    let mut active = session_ids(bytes)?;
    super::visit_sessions(|p| {
        // SAFETY: QueryAllTracesW fills this union with a session handle.
        let id = unsafe { p.header.Wnode.Anonymous1.HistoricalContext } as u16;
        if let Some(session) = active.iter_mut().find(|s| s.id == id) {
            let name = p.name();
            if let Some(("Cache", owner)) = super::session_owner(&name) {
                session.controller = Some(owner);
            }
            // Session names are supplied by other programs and shown inline.
            session.name = Some(
                name.chars()
                    .filter(|c| {
                        !c.is_control()
                            && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    })
                    .collect(),
            );
        }
    });
    Ok(active)
}

fn session_ids(mut bytes: &[u8]) -> anyhow::Result<Vec<CounterSession>> {
    use windows::Win32::System::Diagnostics::Etw::ETW_PMC_SESSION_INFO;
    let mut active = Vec::new();
    loop {
        let size = size_of::<ETW_PMC_SESSION_INFO>();
        ensure!(bytes.len() >= size, "short counter session header");
        // SAFETY: a complete header fits. Variable-length records can be unaligned.
        let info = unsafe {
            bytes
                .as_ptr()
                .cast::<ETW_PMC_SESSION_INFO>()
                .read_unaligned()
        };
        active.push(CounterSession {
            id: info.LoggerId,
            name: None,
            controller: None,
        });
        let next = info.NextEntryOffset as usize;
        if next == 0 {
            return Ok(active);
        }
        ensure!(
            (size..bytes.len()).contains(&next),
            "invalid counter session offset"
        );
        bytes = &bytes[next..];
    }
}

fn counters_available() -> anyhow::Result<bool> {
    Ok(counter_sessions()?.is_empty())
}

fn startup_error(error: anyhow::Error) -> CacheIssue {
    tracing::warn!("cache trace unavailable: {error:#}");
    let code = error
        .downcast_ref::<windows::core::Error>()
        .map(|e| e.code().0 as u32);
    if code == Some(windows::Win32::Foundation::ERROR_BUSY.to_hresult().0 as u32) {
        return CacheIssue::Busy(counter_sessions().unwrap_or_default());
    }
    CacheIssue::Failed(code)
}

fn configure(handle: CONTROLTRACE_HANDLE, sources: &[u32]) -> anyhow::Result<()> {
    let event = CLASSIC_EVENT_ID {
        EventGuid: ThreadGuid,
        Type: SWITCH,
        Reserved: [0; 7],
    };
    // SAFETY: the session is open and both input slices outlive their calls.
    unsafe {
        check(
            TraceSetInformation(
                handle,
                TracePmcEventListInfo,
                std::ptr::from_ref(&event).cast(),
                size_of::<CLASSIC_EVENT_ID>() as u32,
            ),
            "selecting context switches",
        )?;
        check(
            TraceSetInformation(
                handle,
                TracePmcCounterListInfo,
                sources.as_ptr().cast(),
                std::mem::size_of_val(sources) as u32,
            ),
            "selecting hardware counters",
        )
    }
}

type Counts = [u64; 2];

#[derive(Default)]
pub struct Report {
    pub switches: u64,
    pub with_counters: u64,
    pub attributed: u64,
    pub resets: u64,
    pub threads: HashMap<u32, Counts>,
    pub processes: HashMap<u32, Counts>,
    pub unknown: Counts,
    pub total: Counts,
}

fn add(dst: &mut Counts, delta: Counts) {
    for (slot, value) in dst.iter_mut().zip(delta) {
        *slot += value;
    }
}

#[derive(Default)]
struct State {
    // The incoming thread must be outgoing at the next switch on this CPU.
    last: HashMap<u16, (u32, Counts)>,
    owners: HashMap<u32, u32>,
    // ProcessTrace converts QPC timestamps to FILETIME by default.
    cut: u64,
    batches: [CacheCounts; 2],
    experiment: Option<Report>,
}

impl State {
    fn switch(&mut self, cpu: u16, new: u32, old: u32, now: Option<Counts>, stamp: u64) {
        if let Some(r) = &mut self.experiment {
            r.switches += 1;
            r.with_counters += u64::from(now.is_some());
        }
        let Some(now) = now else {
            // A gap would charge multiple time slices to the next outgoing thread.
            self.last.remove(&cpu);
            return;
        };
        let Some((expected, before)) = self.last.insert(cpu, (new, now)) else {
            return;
        };
        if expected != old {
            return;
        }
        if now[0] < before[0] || now[1] < before[1] {
            if let Some(r) = &mut self.experiment {
                r.resets += 1;
            }
            return;
        }
        let delta = [now[0] - before[0], now[1] - before[1]];
        let pid = self.owners.get(&old);
        if let Some(r) = &mut self.experiment {
            r.attributed += 1;
            add(r.threads.entry(old).or_default(), delta);
            add(&mut r.total, delta);
            match pid {
                Some(&pid) => add(r.processes.entry(pid).or_default(), delta),
                None => add(&mut r.unknown, delta),
            }
        } else if let Some(&pid) = pid {
            self.batches[usize::from(stamp >= self.cut)].record(pid, stamp, delta[0]);
        }
    }
}

struct Counter {
    width: usize,
    state: Mutex<State>,
}

fn counters(record: &EVENT_RECORD, width: usize) -> Option<Counts> {
    for i in 0..usize::from(record.ExtendedDataCount) {
        // SAFETY: ETW supplies ExtendedDataCount entries for this callback.
        let item = unsafe { &*record.ExtendedData.add(i) };
        if u32::from(item.ExtType) == EVENT_HEADER_EXT_TYPE_PMC_COUNTERS
            && usize::from(item.DataSize) == width * 8
            && item.DataPtr != 0
        {
            let mut counts = Counts::default();
            for (k, slot) in counts.iter_mut().take(width).enumerate() {
                // SAFETY: DataSize covers all the requested u64s.
                *slot = unsafe { (item.DataPtr as *const u64).add(k).read_unaligned() };
            }
            return Some(counts);
        }
    }
    None
}

impl Consumer for Counter {
    fn on_event(&self, record: &EVENT_RECORD) {
        if record.EventHeader.ProviderId != ThreadGuid {
            return;
        }
        let opcode = record.EventHeader.EventDescriptor.Opcode;
        if !matches!(opcode, SWITCH | START | END | RUNDOWN) {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: both union members are plain integers.
        let cpu = unsafe { record.BufferContext.Anonymous.ProcessorIndex };
        if record.UserDataLength < 8 || record.UserData.is_null() {
            if opcode == SWITCH {
                state.last.remove(&cpu);
            }
            return;
        }
        // SAFETY: the first two IDs fit in the eight bytes checked above.
        let [first, second] = unsafe { record.UserData.cast::<[u32; 2]>().read_unaligned() };
        match opcode {
            // CSwitch begins with NewThreadId and OldThreadId.
            SWITCH => state.switch(
                cpu,
                first,
                second,
                counters(record, self.width),
                record.EventHeader.TimeStamp as u64,
            ),
            // Thread events begin with ProcessId and TThreadId.
            START | RUNDOWN => {
                state.owners.insert(second, first);
            }
            END => {
                state.owners.remove(&second);
            }
            _ => {}
        }
    }
}

pub struct CacheEvents {
    session: Session<Counter>,
}

impl CacheEvents {
    pub(crate) fn stopped(&self) -> bool {
        self.session.stopped()
    }

    pub(crate) fn start() -> Result<Self, CacheIssue> {
        // Recheck on refresh without opening even a temporary logger while busy.
        let sessions = counter_sessions().map_err(startup_error)?;
        if !sessions.is_empty() {
            return Err(CacheIssue::Busy(sessions));
        }
        let sources = profile_sources().map_err(startup_error)?;
        let source = *sources.get("LLCMisses").ok_or(CacheIssue::Unsupported)?;
        Self::open(&[source], false).map_err(startup_error)
    }

    /// One or two profile sources in the order used by the experiment.
    pub fn experiment(sources: &[u32]) -> anyhow::Result<Self> {
        Self::open(sources, true)
    }

    fn open(sources: &[u32], experiment: bool) -> anyhow::Result<Self> {
        ensure!(
            (1..=2).contains(&sources.len()),
            "expected one or two counters"
        );
        let mut state = State {
            experiment: experiment.then(Report::default),
            ..Default::default()
        };
        for p in ProcessLister::default().entries_with_threads()? {
            for t in p.threads {
                state.owners.insert(t.tid, p.memory.pid);
            }
        }
        let counter = Counter {
            width: sources.len(),
            state: Mutex::new(state),
        };
        let processors = std::thread::available_parallelism()?.get() as u32;
        let mut properties = Properties::for_session(64, 4 * processors + 64);
        properties.header.MinimumBuffers = 4 * processors;
        properties.header.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        properties.header.EnableFlags = EVENT_TRACE_FLAG_CSWITCH | EVENT_TRACE_FLAG_THREAD;
        let session = Session::start_configured("Cache", &[], properties, counter, |handle| {
            if !counters_available()? {
                return Err(windows::core::Error::from(
                    windows::Win32::Foundation::ERROR_BUSY.to_hresult(),
                ))
                .context("another ETW session is using hardware counters");
            }
            configure(handle, sources)
        })?;
        Ok(Self { session })
    }

    pub(crate) fn take(&self, cut: bool) -> [CacheCounts; 2] {
        self.session.flush();
        let mut state = self
            .session
            .consumer
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if cut {
            state.cut = filetime_now();
        }
        std::mem::take(&mut state.batches)
    }

    /// User + kernel CPU time on the consumer only, excluding the workloads.
    pub fn consumer_cpu(&self) -> anyhow::Result<Duration> {
        let thread = self.session.thread.as_ref().context("consumer stopped")?;
        let (mut start, mut end, mut kernel, mut user) = Default::default();
        // SAFETY: the join handle keeps the thread handle valid and all outputs are writable.
        unsafe {
            GetThreadTimes(
                HANDLE(thread.as_raw_handle()),
                &mut start,
                &mut end,
                &mut kernel,
                &mut user,
            )
        }?;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Ok(Duration::from_nanos((ticks(user) + ticks(kernel)) * 100))
    }

    pub fn finish(self) -> anyhow::Result<(Report, u32, u32)> {
        self.session.flush();
        let mut props = Properties::new();
        // SAFETY: this session is open, its name NUL terminated and the output buffer valid.
        let status = unsafe {
            ControlTraceW(
                self.session.session,
                windows::core::PCWSTR(self.session.name.as_ptr()),
                &mut props.header,
                EVENT_TRACE_CONTROL_QUERY,
            )
        };
        check(status, "querying trace losses")?;
        let counter = self.session.consumer.clone();
        drop(self);
        let mut state = counter.state.lock().unwrap_or_else(PoisonError::into_inner);
        Ok((
            state.experiment.take().context("not an experiment")?,
            props.header.EventsLost,
            props.header.RealTimeBuffersLost,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_session_list_follows_offsets_and_rejects_truncated_records() {
        let mut bytes = [0u8; 40];
        bytes[..4].copy_from_slice(&24u32.to_ne_bytes());
        bytes[4..6].copy_from_slice(&41u16.to_ne_bytes());
        bytes[28..30].copy_from_slice(&53u16.to_ne_bytes());
        let active = session_ids(&bytes).unwrap();
        assert_eq!(active.iter().map(|s| s.id).collect::<Vec<_>>(), [41, 53]);
        assert!(session_ids(&bytes[..39]).is_err());
        assert!(session_ids(&bytes[..24]).is_err());
        bytes[..4].copy_from_slice(&8u32.to_ne_bytes());
        assert!(session_ids(&bytes).is_err());
    }

    /// An independent system logger requests counters directly from Windows,
    /// like a profiler that knows nothing about RWPI's availability check.
    fn other_profiler(sources: &[u32]) -> anyhow::Result<Session<Counter>> {
        let mut properties = Properties::for_session(64, 256);
        properties.header.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        properties.header.EnableFlags = EVENT_TRACE_FLAG_CSWITCH | EVENT_TRACE_FLAG_THREAD;
        let counter = Counter {
            // Validate the full payload size. The first two values suffice
            // to check that events still arrive and counters advance.
            width: sources.len(),
            state: Mutex::new(State {
                experiment: Some(Report::default()),
                ..Default::default()
            }),
        };
        Session::start_configured("ProfilerTest", &[], properties, counter, |handle| {
            configure(handle, sources)
        })
    }

    fn wait_for_activity(session: &Session<Counter>, previous: u64) -> u64 {
        // The flush only queues buffers. Wait for ProcessTrace to deliver them.
        let start = std::time::Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(100));
            session.flush();
            let state = session.consumer.state.lock().unwrap();
            let count = match &state.experiment {
                Some(r) => r.total[0],
                None => state.batches[1].0.values().map(|(_, count)| count).sum(),
            };
            if count > previous {
                return count;
            }
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "no new observations after {previous}"
            );
        }
    }

    #[test]
    #[ignore = "requires administrator rights and idle hardware counters"]
    fn competing_profilers() -> anyhow::Result<()> {
        ensure!(counters_available()?, "a profiler is already running");
        let sources = profile_sources()?;
        for name in ["LLCMisses", "InstructionRetired"] {
            let source = *sources.get(name).context("source unavailable")?;
            let other = other_profiler(&[source])?;
            let before = wait_for_activity(&other, 0);
            let Err(error) = CacheEvents::start() else {
                anyhow::bail!("RWPI should defer to {name}")
            };
            println!("{name} first: {error:?}");
            let CacheIssue::Busy(sessions) = error else {
                panic!("missing busy diagnostic")
            };
            assert!(sessions.iter().any(|s| s
                .name
                .as_deref()
                .is_some_and(|n| n.starts_with("RWPI-ProfilerTest-"))
                && s.controller.is_none()));
            wait_for_activity(&other, before);
            drop(other);
            assert!(counters_available()?);

            let rwpi = CacheEvents::start().expect("RWPI starts after the other trace stops");
            let Err(CacheIssue::Busy(sessions)) = CacheEvents::start() else {
                panic!("second RWPI should defer")
            };
            assert!(sessions
                .iter()
                .any(|s| s.controller.is_some_and(|id| id.pid == std::process::id())));
            let before = wait_for_activity(&rwpi.session, 0);
            match other_profiler(&[source]) {
                Ok(second) => {
                    let count = wait_for_activity(&second, 0);
                    println!("RWPI first, {name} second: {count} events counted");
                }
                Err(error) => println!("RWPI first, {name} second: {error:#}"),
            }
            wait_for_activity(&rwpi.session, before);
            drop(rwpi);
            assert!(counters_available()?);
            let retry = other_profiler(&[source])?;
            wait_for_activity(&retry, 0);
            drop(retry);
            assert!(counters_available()?);
        }

        // Find the largest working prefix without RWPI. Exclude LLCMisses
        // so the other recorder cannot simply share that event with RWPI.
        let counters: Vec<_> = [
            "InstructionRetired",
            "LLCReference",
            "BranchInstructionRetired",
            "BranchMispredictsRetired",
            "UnhaltedCoreCycles",
            "UnhaltedReferenceCycles",
            "TotalIssues",
            "BranchInstructions",
            "TotalCycles",
        ]
        .iter()
        .filter_map(|&name| sources.get(name).copied())
        .collect();
        let mut width = 0;
        for n in 1..=counters.len() {
            match other_profiler(&counters[..n]) {
                Ok(session) => {
                    wait_for_activity(&session, 0);
                    width = n;
                }
                Err(error) => {
                    println!("Without RWPI, {n} counters: {error:#}");
                    break;
                }
            }
        }
        ensure!(width > 0, "no working counter set");
        let profile = &counters[..width];
        println!("Without RWPI, {width} counters work: {profile:?}");
        let rwpi = CacheEvents::start().expect("RWPI starts before the large recording");
        let before = wait_for_activity(&rwpi.session, 0);
        match other_profiler(profile) {
            Ok(other) => {
                wait_for_activity(&other, 0);
                println!("With RWPI, {width} counters still work");
            }
            Err(error) => println!("With RWPI, {width} counters: {error:#}"),
        }
        wait_for_activity(&rwpi.session, before);
        drop(rwpi);
        let retry = other_profiler(profile)?;
        wait_for_activity(&retry, 0);
        drop(retry);
        assert!(counters_available()?);
        Ok(())
    }

    #[test]
    fn only_consecutive_matching_slices_on_one_processor_count() {
        let mut state = State::default();
        state.owners.insert(8, 10);
        state.switch(1, 8, 3, Some([1, 0]), 1);
        state.switch(2, 8, 7, Some([50, 0]), 2);
        state.switch(1, 9, 8, None, 3);
        state.switch(1, 8, 9, Some([20, 0]), 4);
        state.switch(1, 8, 5, Some([40, 0]), 5);
        state.switch(1, 8, 8, Some([3, 0]), 6);
        state.cut = 8;
        state.switch(2, 7, 8, Some([52, 0]), 7);
        state.switch(1, 9, 8, Some([6, 0]), 8);
        assert_eq!(state.batches[0].0[&10], (7, 2));
        assert_eq!(state.batches[1].0[&10], (8, 3));
    }
}
