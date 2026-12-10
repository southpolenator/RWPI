//! Processes that exit between two readings of the process list, with their
//! final counters, so their processor time is not lost.
//!
//! A process object, with its counters, lives on until the last handle to it is
//! closed. So every process instance seen is opened once and its handle kept;
//! when it is gone from the next reading, its final times, I/O and page faults
//! are read through the handle. Unelevated only the user's own processes open.
//!
//! Elevated, a trace session adds process start and exit events: a process that
//! started after the last reading is opened when its start event arrives, even
//! if it has exited by then (its parent usually still holds a handle, keeping it
//! readable); one that is completely gone by then is known from its exit event,
//! which gives cycles instead of times, so its processor time is an estimate.

#[cfg(windows)]
pub(crate) use imp::ExitTracker;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use rwpi_core::app_cpu::{CpuReading, ExitInfo, ExitedProcess, ProcessCounters};
    use rwpi_core::apps::ProcessInfo;
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessIoCounters, GetProcessTimes, OpenProcess, IO_COUNTERS,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use crate::elevation;
    use crate::etw::{ProcessEvent, ProcessEvents};
    use crate::identity::IdentityResolver;

    /// How long an exited process stays listed (dimmed) after its exit was counted.
    const KEEP_EXITED: Duration = Duration::from_secs(10);
    /// How long a process gone from the list waits for its late exit event.
    const AWAIT_EXIT_EVENT: Duration = Duration::from_secs(3);

    /// A process instance: (PID, creation time).
    type Key = (u32, u64);

    struct Known {
        /// `None` when it could not be opened (another user's, protected).
        handle: Option<OwnedHandle>,
        /// Identity of a process known only from its start event; others take
        /// theirs from the reading they were last in.
        started: Option<ProcessInfo>,
        /// Gone from the process list without an exit event yet (elevated only):
        /// since when, and its identity and counters when last seen.
        gone: Option<(Instant, ProcessInfo, ProcessCounters)>,
    }

    struct Stop {
        exit_time: u64,
        exit_code: u32,
        cycles: u64,
        read_operations: u64,
        write_operations: u64,
        hard_faults: u32,
    }

    pub(crate) struct ExitTracker {
        known: HashMap<Key, Known>,
        /// Exited processes still listed, their exit already counted.
        recent: Vec<(Instant, ExitedProcess)>,
        events: Option<ProcessEvents>,
        /// Try to start a trace session: elevated, and it has not failed.
        want_events: bool,
    }

    impl ExitTracker {
        pub(crate) fn new() -> Self {
            Self {
                known: HashMap::new(),
                recent: Vec::new(),
                events: None,
                want_events: elevation::is_elevated(),
            }
        }

        /// Whether start and exit events are seen (elevated).
        pub(crate) fn has_events(&self) -> bool {
            self.events.is_some()
        }

        /// Asks for buffered events now; call before reading the process list.
        pub(crate) fn flush(&mut self) {
            if self.events.is_none() && self.want_events {
                match ProcessEvents::start() {
                    Ok(events) => self.events = Some(events),
                    Err(e) => {
                        tracing::warn!("process start/exit events unavailable: {e:#}");
                        self.want_events = false;
                    }
                }
            }
            if let Some(events) = &self.events {
                events.flush();
            }
        }

        /// Processes that exited since `previous` (with their counters at it) up
        /// to `current`, and those that exited earlier and are still listed
        /// (adding nothing); opens the processes new in `current`.
        pub(crate) fn update(
            &mut self,
            previous: &CpuReading,
            current: &CpuReading,
            identity: &mut IdentityResolver,
        ) -> Vec<ExitedProcess> {
            let now = Instant::now();
            let live: HashMap<Key, usize> = current
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| ((p.info.pid, p.info.create_time), i))
                .collect();

            let mut stops: HashMap<Key, Stop> = HashMap::new();
            let events = self
                .events
                .as_ref()
                .map(ProcessEvents::drain)
                .unwrap_or_default();
            for event in events {
                match event {
                    ProcessEvent::Started {
                        pid,
                        create_time,
                        parent_pid,
                        image,
                    } => {
                        let key = (pid, create_time);
                        if live.contains_key(&key) || self.known.contains_key(&key) {
                            continue;
                        }
                        let info = identity.identify_started(pid, parent_pid, create_time, &image);
                        self.known.insert(
                            key,
                            Known {
                                handle: open(key),
                                started: Some(info),
                                gone: None,
                            },
                        );
                    }
                    ProcessEvent::Stopped {
                        pid,
                        create_time,
                        exit_time,
                        exit_code,
                        cycles,
                        read_operations,
                        write_operations,
                        hard_faults,
                        ..
                    } => {
                        stops.insert(
                            (pid, create_time),
                            Stop {
                                exit_time,
                                exit_code,
                                cycles,
                                read_operations,
                                write_operations,
                                hard_faults,
                            },
                        );
                    }
                }
            }

            for key in live.keys() {
                self.known.entry(*key).or_insert_with(|| Known {
                    handle: open(*key),
                    started: None,
                    gone: None,
                });
            }

            let before: HashMap<Key, usize> = previous
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| ((p.info.pid, p.info.create_time), i))
                .collect();
            let mut exited = Vec::new();
            let waiting_for_events = self.events.is_some();
            self.known.retain(|key, known| {
                if live.contains_key(key) {
                    return true;
                }
                let (info, counted) = match (&known.gone, &known.started, before.get(key)) {
                    (Some((_, info, counted)), _, _) => (info.clone(), *counted),
                    (None, _, Some(&i)) => {
                        let p = &previous.processes[i];
                        (p.info.clone(), p.counters)
                    }
                    (None, Some(info), None) => (info.clone(), ProcessCounters::default()),
                    // Neither in a reading nor seen starting.
                    (None, None, None) => return false,
                };
                if let Some((last, exit)) = known
                    .handle
                    .as_ref()
                    .and_then(|h| final_counters(h, counted))
                {
                    exited.push(ExitedProcess {
                        info,
                        counted,
                        last,
                        exit,
                    });
                    return false;
                }
                if let Some(stop) = stops.remove(key) {
                    exited.push(ExitedProcess {
                        info,
                        counted,
                        last: ProcessCounters {
                            cycles: stop.cycles,
                            read_operations: stop.read_operations,
                            write_operations: stop.write_operations,
                            hard_faults: stop.hard_faults,
                            ..Default::default()
                        },
                        exit: ExitInfo {
                            time: stop.exit_time,
                            code: Some(stop.exit_code),
                            estimated: true,
                        },
                    });
                    return false;
                }
                // Its exit event may still be on the way.
                if !waiting_for_events {
                    return false;
                }
                let since = known.gone.get_or_insert((now, info, counted)).0;
                now.duration_since(since) < AWAIT_EXIT_EVENT
            });

            // Already counted: listed a while longer, adding nothing.
            self.recent
                .retain(|(at, _)| now.duration_since(*at) < KEEP_EXITED);
            let mut listed: Vec<ExitedProcess> = self
                .recent
                .iter()
                .map(|(_, e)| ExitedProcess {
                    counted: e.last,
                    ..e.clone()
                })
                .collect();
            self.recent.extend(exited.iter().map(|e| (now, e.clone())));
            listed.extend(exited);
            listed
        }

        /// Stops the trace session while nothing is sampled (the view is hidden);
        /// the next flush starts it again. Process handles are kept, so processes
        /// that exit meanwhile are still read at the next update: at most one
        /// exited process object (a few KB) per process seen stays in memory until
        /// then. Processes that start and exit meanwhile are not seen.
        pub(crate) fn stop_events(&mut self) {
            self.events = None;
            self.want_events = elevation::is_elevated();
        }
    }

    /// Opens a process instance for reading its counters later; `None` when it
    /// cannot be opened or the PID now belongs to another process.
    fn open((pid, create_time): Key) -> Option<OwnedHandle> {
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let handle = OwnedHandle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?,
        );
        let times = times(&handle)?;
        (times.create == create_time).then_some(handle)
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

    /// Final counters of an exited process and how it ended; `None` if it has
    /// not exited or cannot be read. Hard faults and cycles are not available
    /// through a handle; they stay at `counted`.
    fn final_counters(
        handle: &OwnedHandle,
        counted: ProcessCounters,
    ) -> Option<(ProcessCounters, ExitInfo)> {
        let times = times(handle)?;
        if times.exit == 0 {
            return None;
        }
        let mut io = IO_COUNTERS::default();
        // SAFETY: the handle is valid and `io` is writable.
        let io = unsafe { GetProcessIoCounters(handle.0, &mut io) }
            .ok()
            .map(|()| io);
        let mut memory = PROCESS_MEMORY_COUNTERS::default();
        // SAFETY: the handle is valid and `memory` is writable for the size passed.
        let page_faults = unsafe {
            GetProcessMemoryInfo(
                handle.0,
                &mut memory,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        }
        .ok()
        .map(|()| memory.PageFaultCount);
        let mut code = 0u32;
        // SAFETY: the handle is valid and `code` is writable.
        let code = unsafe { GetExitCodeProcess(handle.0, &mut code) }
            .ok()
            .map(|()| code);
        Some((
            ProcessCounters {
                user_time: times.user,
                kernel_time: times.kernel,
                cycles: counted.cycles,
                page_faults: page_faults.unwrap_or(counted.page_faults),
                hard_faults: counted.hard_faults,
                read_operations: io.map_or(counted.read_operations, |io| io.ReadOperationCount),
                write_operations: io.map_or(counted.write_operations, |io| io.WriteOperationCount),
                other_operations: io.map_or(counted.other_operations, |io| io.OtherOperationCount),
                read_bytes: io.map_or(counted.read_bytes, |io| io.ReadTransferCount),
                write_bytes: io.map_or(counted.write_bytes, |io| io.WriteTransferCount),
                handles: 0,
                threads: 0,
            },
            ExitInfo {
                time: times.exit,
                code,
                estimated: false,
            },
        ))
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by this module and is closed only here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}
