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
//!
//! The handles and the session are [`Privileged`]: in this process, or in the
//! RWPI service, which can open every process. This tracker decides what to
//! open, read and close.

#[cfg(windows)]
pub(crate) use imp::ExitTracker;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use crate::collectors::identity::IdentityResolver;
    use crate::collectors::privileged::{Privileged, ProcessEnd, ProcessEvent, Trace};
    use crate::model::app_cpu::{CpuReading, ExitInfo, ExitedProcess, ProcessCounters};
    use crate::model::apps::ProcessInfo;
    use crate::model::process_map::ProcessId;

    /// How long an exited process stays listed (dimmed) after its exit was counted.
    const KEEP_EXITED: Duration = Duration::from_secs(10);
    /// How long a process gone from the list waits for its late exit event.
    const AWAIT_EXIT_EVENT: Duration = Duration::from_secs(3);

    /// A process instance: (PID, creation time).
    type Key = (u32, u64);

    fn id((pid, create_time): Key) -> ProcessId {
        ProcessId { pid, create_time }
    }

    struct Known {
        /// Its handle is open (not: another user's unelevated, or protected).
        opened: bool,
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
        transfers_kib: Option<[u32; 2]>,
        read_operations: u64,
        write_operations: u64,
        hard_faults: u32,
    }

    /// The value of a privileged call, or `default` when it failed (the service
    /// went away; the caller moves to another source).
    fn or_log<T>(result: anyhow::Result<T>, what: &str, default: T) -> T {
        result.unwrap_or_else(|e| {
            tracing::debug!("{what}: {e:#}");
            default
        })
    }

    pub(crate) struct ExitTracker {
        known: HashMap<Key, Known>,
        /// Exited processes still listed, their exit already counted.
        recent: Vec<(Instant, ExitedProcess)>,
        /// The process trace counts for us.
        events: bool,
        /// `Privileged::generation` of the handles and the trace.
        generation: u64,
        /// Try to start the process trace (elevated, and it has not failed);
        /// `None` until first asked.
        want_events: Option<bool>,
        /// Events taken by [`ExitTracker::flush`], for the next update.
        pending: Vec<ProcessEvent>,
    }

    impl ExitTracker {
        pub(crate) fn new() -> Self {
            Self {
                known: HashMap::new(),
                recent: Vec::new(),
                events: false,
                generation: 0,
                want_events: None,
                pending: Vec::new(),
            }
        }

        /// Whether start and exit events are seen (elevated).
        pub(crate) fn has_events(&self) -> bool {
            self.events
        }

        /// Takes the events up to now; call before reading the process list.
        pub(crate) fn flush(&mut self, privileged: &mut dyn Privileged) {
            // The calls moved (the service came or went): handles opened and the
            // trace started before are not there. Processes seen again are
            // opened again; those that exited meanwhile are not counted.
            if privileged.generation() != self.generation {
                self.generation = privileged.generation();
                self.known.clear();
                self.events = false;
                self.want_events = None;
                self.pending.clear();
            }
            let want = *self
                .want_events
                .get_or_insert_with(|| privileged.elevated());
            if !self.events && want {
                self.events = or_log(
                    privileged
                        .set_trace(Trace::Processes, true)
                        .map(|s| s.counting()),
                    "process trace",
                    false,
                );
                if !self.events {
                    self.want_events = Some(false);
                }
            }
            if self.events {
                let events = or_log(privileged.process_events(), "process events", Vec::new());
                self.pending.extend(events);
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
            privileged: &mut dyn Privileged,
        ) -> Vec<ExitedProcess> {
            let now = Instant::now();
            let live: HashMap<Key, usize> = current
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| ((p.info.pid, p.info.create_time), i))
                .collect();

            let mut stops: HashMap<Key, Stop> = HashMap::new();
            let mut started: Vec<(Key, ProcessInfo)> = Vec::new();
            for event in std::mem::take(&mut self.pending) {
                match event {
                    ProcessEvent::Started {
                        pid,
                        create_time,
                        parent_pid,
                        image,
                    } => {
                        let key = (pid, create_time);
                        if live.contains_key(&key)
                            || self.known.contains_key(&key)
                            || started.iter().any(|(k, _)| *k == key)
                        {
                            continue;
                        }
                        let info = identity.identify_started(pid, parent_pid, create_time, &image);
                        started.push((key, info));
                    }
                    ProcessEvent::Stopped {
                        pid,
                        create_time,
                        exit_time,
                        exit_code,
                        cycles,
                        transfers_kib,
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
                                transfers_kib,
                                read_operations,
                                write_operations,
                                hard_faults,
                            },
                        );
                    }
                }
            }

            // Every instance new to us is opened at once, in one call.
            let mut new: Vec<(Key, Option<ProcessInfo>)> = started
                .into_iter()
                .map(|(key, info)| (key, Some(info)))
                .collect();
            new.extend(
                live.keys()
                    .filter(|key| !self.known.contains_key(*key))
                    .map(|&key| (key, None)),
            );
            if !new.is_empty() {
                let ids: Vec<ProcessId> = new.iter().map(|(key, _)| id(*key)).collect();
                let opened = or_log(
                    privileged.open_processes(&ids),
                    "opening processes",
                    vec![false; ids.len()],
                );
                for ((key, started), opened) in new.into_iter().zip(opened) {
                    self.known.entry(key).or_insert(Known {
                        opened,
                        started,
                        gone: None,
                    });
                }
            }

            // How the opened processes that are gone from the list ended.
            let gone: Vec<Key> = self
                .known
                .iter()
                .filter(|(key, known)| known.opened && !live.contains_key(*key))
                .map(|(key, _)| *key)
                .collect();
            let ends: HashMap<Key, ProcessEnd> = if gone.is_empty() {
                HashMap::new()
            } else {
                let ids: Vec<ProcessId> = gone.iter().map(|&key| id(key)).collect();
                let ends = or_log(
                    privileged.process_ends(&ids),
                    "reading exited processes",
                    vec![None; ids.len()],
                );
                gone.into_iter()
                    .zip(ends)
                    .filter_map(|(key, end)| Some((key, end?)))
                    .collect()
            };

            let before: HashMap<Key, usize> = previous
                .processes
                .iter()
                .enumerate()
                .map(|(i, p)| ((p.info.pid, p.info.create_time), i))
                .collect();
            let mut exited = Vec::new();
            // Forgotten with their handles still open (read ones were closed).
            let mut to_close = Vec::new();
            let waiting_for_events = self.events;
            self.known.retain(|key, known| {
                if live.contains_key(key) {
                    return true;
                }
                let mut release = |to_close: &mut Vec<ProcessId>| {
                    if std::mem::take(&mut known.opened) {
                        to_close.push(id(*key));
                    }
                };
                let (info, counted) = match (&known.gone, &known.started, before.get(key)) {
                    (Some((_, info, counted)), _, _) => (info.clone(), *counted),
                    (None, _, Some(&i)) => {
                        let p = &previous.processes[i];
                        (p.info.clone(), p.counters)
                    }
                    (None, Some(info), None) => (info.clone(), ProcessCounters::default()),
                    // Neither in a reading nor seen starting.
                    (None, None, None) => {
                        release(&mut to_close);
                        return false;
                    }
                };
                if let Some(end) = ends.get(key) {
                    let (mut last, exit) = final_counters(end, counted);
                    if end.io.is_none() {
                        apply_transfers(&mut last, stops.get(key).and_then(|s| s.transfers_kib));
                    }
                    exited.push(ExitedProcess {
                        info,
                        counted,
                        last,
                        exit,
                    });
                    return false;
                }
                if let Some(stop) = stops.remove(key) {
                    release(&mut to_close);
                    let mut last = ProcessCounters {
                        cycles: stop.cycles,
                        read_operations: stop.read_operations,
                        write_operations: stop.write_operations,
                        hard_faults: stop.hard_faults,
                        ..Default::default()
                    };
                    apply_transfers(&mut last, stop.transfers_kib);
                    exited.push(ExitedProcess {
                        info,
                        counted,
                        last,
                        exit: ExitInfo {
                            time: stop.exit_time,
                            code: Some(stop.exit_code),
                            estimated: true,
                        },
                    });
                    return false;
                }
                // Its exit event may still be on the way.
                let waiting = waiting_for_events && {
                    let since = known.gone.get_or_insert((now, info, counted)).0;
                    now.duration_since(since) < AWAIT_EXIT_EVENT
                };
                if !waiting {
                    release(&mut to_close);
                }
                waiting
            });
            if !to_close.is_empty() {
                or_log(
                    privileged.close_processes(&to_close),
                    "closing processes",
                    (),
                );
            }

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

        /// History consumes each exit once. Only the table needs dimmed rows.
        pub(crate) fn forget_listed(&mut self) {
            self.recent.clear();
        }

        /// Stops the trace session while nothing is sampled (the view is hidden);
        /// the next flush starts it again. Process handles are kept, so processes
        /// that exit meanwhile are still read at the next update: at most one
        /// exited process object (a few KB) per process seen stays in memory until
        /// then. Processes that start and exit meanwhile are not seen.
        pub(crate) fn stop_events(&mut self, privileged: &mut dyn Privileged) {
            if self.events {
                or_log(
                    privileged
                        .set_trace(Trace::Processes, false)
                        .map(|s| s.counting()),
                    "process trace",
                    false,
                );
            }
            self.events = false;
            self.pending.clear();
            self.want_events = None;
        }
    }

    fn apply_transfers(last: &mut ProcessCounters, kib: Option<[u32; 2]>) -> bool {
        let Some([read, write]) = kib else {
            return false;
        };
        last.read_bytes = u64::from(read) * 1024;
        last.write_bytes = u64::from(write) * 1024;
        true
    }

    #[test]
    fn stop_transfers_distinguish_missing_counters_from_zero() {
        let mut counts = ProcessCounters::default();
        assert!(!apply_transfers(&mut counts, None));
        assert!(apply_transfers(&mut counts, Some([0, 0])));
        assert!(apply_transfers(&mut counts, Some([u32::MAX, 123])));
        assert_eq!(counts.read_bytes, u64::from(u32::MAX) * 1024);
        assert_eq!(counts.write_bytes, 123 * 1024);
    }

    /// Final counters of an exited process from how it ended. Hard faults and
    /// cycles are not available through a handle; they stay at `counted`, as do
    /// figures that could not be read.
    fn final_counters(end: &ProcessEnd, counted: ProcessCounters) -> (ProcessCounters, ExitInfo) {
        let io = end.io;
        (
            ProcessCounters {
                user_time: end.user_time,
                kernel_time: end.kernel_time,
                cycles: counted.cycles,
                page_faults: end.page_faults.unwrap_or(counted.page_faults),
                hard_faults: counted.hard_faults,
                read_operations: io.map_or(counted.read_operations, |io| io.read_operations),
                write_operations: io.map_or(counted.write_operations, |io| io.write_operations),
                other_operations: io.map_or(counted.other_operations, |io| io.other_operations),
                read_bytes: io.map_or(counted.read_bytes, |io| io.read_bytes),
                write_bytes: io.map_or(counted.write_bytes, |io| io.written_bytes),
                handles: 0,
                threads: 0,
            },
            ExitInfo {
                time: end.exit_time,
                code: end.exit_code,
                estimated: false,
            },
        )
    }
}
