//! A dedicated, short-lived logger. Only sampled profiles have stack walks,
//! so a StackWalk with a kernel leaf is a kernel sample for its payload PID.
mod symbols;

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use windows::core::GUID;
use windows::Win32::System::Diagnostics::Etw::{
    ControlTraceW, PerfInfoGuid, ThreadGuid, TraceSetInformation, TraceStackTracingInfo,
    CLASSIC_EVENT_ID, EVENT_RECORD, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_FLAG_CSWITCH,
    EVENT_TRACE_FLAG_DISPATCHER, EVENT_TRACE_FLAG_PROFILE, EVENT_TRACE_FLAG_THREAD,
    EVENT_TRACE_REAL_TIME_MODE, EVENT_TRACE_SYSTEM_LOGGER_MODE,
};

use super::{check, Consumer, Properties, Session};
use crate::collectors::{process::ProcessLister, token};
use crate::model::{inspection::Profile, process_map::ProcessId};
use symbols::Symbols;

const STACK: GUID = GUID::from_u128(0xdef2fe46_7bd6_4b80_bd94_f57fe20d0ce3);
const KERNEL: u64 = 0xffff_8000_0000_0000;

#[derive(Default)]
struct Thread {
    cpu: Option<u16>,
    waiting: Option<(u64, u8)>,
    ready: Option<u64>,
}

#[derive(Default)]
struct State {
    threads: HashMap<u32, Thread>,
    // ReadyThread often has no header TID. Reconstruct the running thread
    // from the last switch on that logical processor, as context only.
    running: HashMap<u16, u32>,
    paths: HashMap<Vec<String>, u64>,
    waits: HashMap<u8, u64>,
    wakers: HashMap<u32, u64>,
    report: Profile,
}

impl State {
    fn stack(&mut self, symbols: &Symbols, frames: &[u8]) {
        let mut addresses = frames
            .as_chunks::<8>()
            .0
            .iter()
            .copied()
            .map(u64::from_le_bytes);
        let Some(leaf) = addresses.next().filter(|pc| *pc >= KERNEL) else {
            return;
        };
        let mut path = vec![symbols.lookup(leaf).to_owned()];
        for pc in addresses.take(64).take_while(|&pc| pc >= KERNEL) {
            // Non-leaf entries are return addresses.
            let name = symbols.lookup(pc - 1);
            if path.last().is_none_or(|previous| previous != name) {
                path.push(name.to_owned());
            }
            if path.len() == 12 {
                break;
            }
        }
        if let Some(count) = self.paths.get_mut(&path) {
            *count += 1;
        } else if self.paths.len() < 2048 {
            self.paths.insert(path, 1);
        } else {
            self.report.omitted += 1;
        }
    }

    fn switch(&mut self, now: u64, cpu: u16, incoming: u32, outgoing: u32, state: u8, reason: u8) {
        self.running.insert(cpu, incoming);
        if let Some(t) = self.threads.get_mut(&outgoing) {
            t.cpu = Some(cpu);
            t.waiting = (state == 5).then_some((now, reason));
            t.ready = matches!(state, 1 | 3 | 7).then_some(now);
        }
        if let Some(t) = self.threads.get_mut(&incoming) {
            self.report.migrations += u64::from(t.cpu.is_some_and(|old| old != cpu));
            if let Some(from) = t.ready.take() {
                self.report.ready += now.saturating_sub(from);
            }
            t.waiting = None;
        }
    }

    fn ready(&mut self, now: u64, cpu: u16, tid: u32, header_tid: u32) {
        let Some(t) = self.threads.get_mut(&tid) else {
            return;
        };
        if let Some((from, reason)) = t.waiting.take() {
            *self.waits.entry(reason).or_default() += now.saturating_sub(from);
        }
        t.ready.get_or_insert(now);
        self.report.wakeups += 1;
        let waker = match header_tid {
            0 | u32::MAX => self.running.get(&cpu).copied().unwrap_or(0),
            tid => tid,
        };
        if waker != 0 && waker != u32::MAX && self.wakers.len() < 8192 {
            *self.wakers.entry(waker).or_default() += 1;
        }
    }

    fn finish(mut self) -> Profile {
        let r = &mut self.report;
        r.stacks = self.paths.into_iter().collect();
        r.stacks.sort_unstable_by_key(|s| std::cmp::Reverse(s.1));
        r.omitted += r.stacks.iter().skip(128).map(|s| s.1).sum::<u64>();
        r.stacks.truncate(128);
        r.waits = self.waits.into_iter().collect();
        r.waits.sort_unstable_by_key(|s| std::cmp::Reverse(s.1));
        r.wakers = self.wakers.into_iter().collect();
        r.wakers.sort_unstable_by_key(|s| std::cmp::Reverse(s.1));
        r.wakers.truncate(5);
        self.report
    }
}

struct Counter {
    pid: u32,
    symbols: Symbols,
    state: Mutex<State>,
}

impl Consumer for Counter {
    fn on_event(&self, record: &EVENT_RECORD) {
        let h = &record.EventHeader;
        if (h.ProviderId != STACK && h.ProviderId != ThreadGuid) || record.UserData.is_null() {
            return;
        }
        // SAFETY: ETW provides UserDataLength readable bytes for the callback.
        let data = unsafe {
            std::slice::from_raw_parts(
                record.UserData.cast::<u8>(),
                usize::from(record.UserDataLength),
            )
        };
        let op = h.EventDescriptor.Opcode;
        let lock = || self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if h.ProviderId == STACK {
            if op == 32 && data.get(8..12) == Some(&self.pid.to_le_bytes()) && data.len() >= 24 {
                lock().stack(&self.symbols, &data[16..]);
            }
            return;
        }
        let Some((first, rest)) = data.split_first_chunk::<4>() else {
            return;
        };
        let first = u32::from_le_bytes(*first);
        let now = h.TimeStamp as u64;
        // SAFETY: ProcessorIndex is an integer view of the buffer context.
        let cpu = unsafe { record.BufferContext.Anonymous.ProcessorIndex };
        if op == 50 {
            lock().ready(now, cpu, first, h.ThreadId);
            return;
        }
        let Some(second) = rest.first_chunk::<4>() else {
            return;
        };
        let second = u32::from_le_bytes(*second);
        match op {
            1 | 3 if first == self.pid => {
                lock().threads.entry(second).or_default();
            }
            1 | 2 => {
                lock().threads.remove(&second);
            }
            36 if data.len() >= 16 => {
                lock().switch(now, cpu, first, second, data[14], data[12]);
            }
            _ => {}
        }
    }
}

pub(crate) struct CpuProfile {
    id: ProcessId,
    session: Session<Counter>,
}

impl CpuProfile {
    pub(crate) fn start(id: ProcessId) -> anyhow::Result<Self> {
        token::enable_process_debug_privilege();
        token::enable_profile_privilege();
        let symbols = Symbols::load()?;
        let p = target(id)?;
        let mut state = State::default();
        for t in p.threads {
            state.threads.insert(t.tid, Thread::default());
        }
        let counter = Counter {
            pid: id.pid,
            symbols,
            state: Mutex::new(state),
        };
        let cpus = std::thread::available_parallelism()?.get() as u32;
        let mut properties = Properties::for_session(128, 4 * cpus + 64);
        properties.header.MinimumBuffers = 2 * cpus;
        properties.header.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        properties.header.EnableFlags = EVENT_TRACE_FLAG_PROFILE
            | EVENT_TRACE_FLAG_THREAD
            | EVENT_TRACE_FLAG_CSWITCH
            | EVENT_TRACE_FLAG_DISPATCHER;
        let session = Session::start_configured("Inspect", &[], properties, counter, |handle| {
            let profile = CLASSIC_EVENT_ID {
                EventGuid: PerfInfoGuid,
                Type: 46,
                Reserved: [0; 7],
            };
            // SAFETY: the open logger and the single initialized event ID outlive the call.
            let status = unsafe {
                TraceSetInformation(
                    handle,
                    TraceStackTracingInfo,
                    std::ptr::from_ref(&profile).cast(),
                    std::mem::size_of_val(&profile) as u32,
                )
            };
            check(status, "selecting sampled CPU stacks")
        })?;
        Ok(Self { id, session })
    }

    pub(crate) fn finish(self) -> anyhow::Result<Profile> {
        self.session.flush();
        let mut properties = Properties::new();
        // SAFETY: this session is live, and the output includes room for its name.
        let status = unsafe {
            ControlTraceW(
                self.session.session,
                None,
                &mut properties.header,
                EVENT_TRACE_CONTROL_QUERY,
            )
        };
        let consumer = self.session.consumer.clone();
        drop(self.session);
        // Never release stacks if the PID could have been recycled.
        target(self.id)?;
        let mut state = std::mem::take(
            &mut *consumer
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        state.report.incomplete = status.is_err()
            || properties.header.EventsLost != 0
            || properties.header.RealTimeBuffersLost != 0;
        Ok(state.finish())
    }
}

fn target(id: ProcessId) -> anyhow::Result<crate::collectors::process::ProcessEntry> {
    ProcessLister::default()
        .entries_with_threads()?
        .into_iter()
        .find(|p| p.memory.pid == id.pid && p.create_time == id.create_time)
        .ok_or_else(|| anyhow::anyhow!("process exited"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_kernel_work_and_wakeups_when_elevated() {
        use crate::collectors::privileged::{Host, Privileged};
        use std::time::{Duration, Instant};

        let host = Host::new();
        let mut client = host.client();
        let mut lister = ProcessLister::default();
        let pid = std::process::id();
        let process = lister
            .entries()
            .unwrap()
            .into_iter()
            .find(|p| p.memory.pid == pid)
            .unwrap();
        let id = ProcessId {
            pid,
            create_time: process.create_time,
        };
        if !host.elevated() {
            assert!(client.begin_profile(id).is_err());
            return;
        }
        client.begin_profile(id).unwrap();
        let mut other = host.client();
        assert!(other.begin_profile(id).is_err());
        assert!(other.end_profile().is_err());
        // Generate both synchronous kernel work and timer wakeups.
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until {
            lister.entries_with_threads().unwrap();
            std::thread::sleep(Duration::from_millis(4));
        }
        let profile = client.end_profile().unwrap();
        assert!(!profile.stacks.is_empty(), "{profile:?}");
        assert!(
            profile.wakeups > 0 && !profile.waits.is_empty(),
            "{profile:?}"
        );
    }

    #[test]
    fn waits_stop_at_wakeup_and_ready_time_stops_at_switch_in() {
        let mut s = State::default();
        s.threads.insert(42, Thread::default());
        s.switch(100, 0, 1, 42, 5, 28);
        s.ready(170, 0, 42, 123);
        s.switch(200, 1, 42, 1, 5, 0);
        s.switch(220, 1, 1, 42, 1, 32);
        s.switch(250, 1, 42, 1, 5, 0);
        s.ready(280, 1, 555, 42);
        let r = s.finish();
        assert_eq!(r.waits, [(28, 70)]);
        assert_eq!(r.ready, 60);
        assert_eq!(r.migrations, 1);
        assert_eq!(r.wakers, [(123, 1)]);
    }

    #[test]
    fn missing_waker_uses_same_cpu_only_after_a_switch() {
        let mut state = State::default();
        state.threads.insert(42, Thread::default());
        state.switch(10, 0, 11, 42, 5, 0);
        state.switch(20, 1, 12, 99, 1, 0);
        state.ready(30, 2, 42, u32::MAX);
        state.ready(40, 0, 42, u32::MAX);
        assert_eq!(state.finish().wakers, [(11, 1)]);
    }

    #[test]
    fn ignores_user_stacks_and_truncated_frames() {
        let mut s = State::default();
        let symbols = Symbols::default();
        s.stack(&symbols, &[0; 16]);
        s.stack(&symbols, &[255; 7]);
        s.stack(&symbols, &[255; 16]);
        assert_eq!(s.finish().stacks, [(vec!["?".to_string()], 1)]);
    }
}
