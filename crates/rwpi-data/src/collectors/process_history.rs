//! One process list per poll. Keep identities and handles only for the tracker,
//! and store a compact run number in each retained row.
use super::privileged::{Host, Privileged};
use crate::model::process_history::Frame;
use std::time::Duration;

#[cfg(windows)]
pub use imp::ProcessHistoryCollector;

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::collectors::privileged::{Trace, TraceUse};
    use crate::collectors::{app_gpu::AppGpuCollector, app_npu::AppNpuCollector, gpu, npu};
    use crate::collectors::{
        exits::ExitTracker, identity::IdentityResolver, power::filetime_now, process::ProcessLister,
    };
    use crate::model::app_cpu::{time_per_cycle, CpuReading, ProcessCounters, ProcessReading};
    use crate::model::disk::DiskBytes;
    use crate::model::process_history::{
        consecutive, Activity, Counters, ESTIMATED_EXIT, EXITED, UNKNOWN,
    };
    use crate::model::process_map::{ProcessId, ProcessMap};
    use std::collections::{HashMap, VecDeque};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    use crate::model::process_history::Runs;
    use std::sync::Arc;

    impl Runs {
        fn update(&self, map: &ProcessMap, current: &CpuReading) -> anyhow::Result<Self> {
            // Never recycle a number when the worker is recreated on a power
            // change. Only the last live membership needs to stay in memory.
            static NEXT: AtomicU32 = AtomicU32::new(1);
            let apps = map.apps();
            let mut keys = HashMap::new();
            let mut members = HashMap::with_capacity(current.processes.len());
            for p in &current.processes {
                let id = ProcessId::of(&p.info);
                let group = apps.group_of(id).expect("the map includes this reading");
                let key = &apps.groups()[group].key;
                if let Some(&run) = self.keys.get(key) {
                    if self.members.get(&id) == Some(&run) {
                        keys.insert(key.clone(), run);
                    }
                }
            }
            for p in &current.processes {
                let id = ProcessId::of(&p.info);
                let group = apps.group_of(id).expect("the map includes this reading");
                let key = &apps.groups()[group].key;
                let run = match keys.get(key) {
                    Some(&run) => run,
                    None => {
                        let run = NEXT
                            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
                            .map_err(|_| anyhow::anyhow!("history run numbers exhausted"))?;
                        keys.insert(key.clone(), run);
                        run
                    }
                };
                members.insert(id, run);
            }
            Ok(Self { keys, members })
        }
    }

    // Disk events identify only a PID. Keep just the unmatched bytes for
    // the short period in which a process stop can still arrive late.
    #[derive(Default)]
    struct DiskBatches {
        after: u64,
        pending: VecDeque<(u64, HashMap<u32, DiskBytes>)>,
    }

    impl DiskBatches {
        fn reset(&mut self, stamp: u64) {
            self.after = stamp;
            self.pending.clear();
        }

        fn push(&mut self, stamp: u64, bytes: HashMap<u32, DiskBytes>) {
            self.pending.push_back((stamp, bytes));
            // ExitTracker waits three seconds, plus one poll. The fastest
            // history schedule is once a second.
            if self.pending.len() > 5 {
                if let Some((end, _)) = self.pending.pop_front() {
                    self.after = end;
                }
            }
        }

        fn take(&mut self, pid: u32, exit: u64) -> DiskBytes {
            let batch = if exit == 0 {
                self.pending.back_mut()
            } else if exit <= self.after {
                // An exit before this subscription must not claim a reused PID.
                None
            } else {
                self.pending.iter_mut().find(|(end, _)| *end >= exit)
            };
            batch
                .and_then(|(_, by_pid)| by_pid.remove(&pid))
                .unwrap_or_default()
        }
    }

    struct TraceReader {
        trace: TraceUse,
        enabled: bool,
        generation: Option<u64>,
    }

    impl TraceReader {
        fn new(trace: Trace) -> Self {
            Self {
                trace: TraceUse::new(trace),
                enabled: true,
                generation: None,
            }
        }

        fn sample<B>(
            &mut self,
            source: &mut dyn Privileged,
            take: impl FnOnce(&mut dyn Privileged) -> anyhow::Result<B>,
        ) -> Option<(B, Duration)> {
            if !self.enabled {
                self.trace.stop(source);
                self.generation = None;
                return None;
            }
            self.trace.start(source);
            let generation = source.generation();
            if self.generation != Some(generation) {
                self.generation = Some(generation);
                // A new subscription only establishes a baseline.
                return None;
            }
            if !self.trace.counting() {
                return None;
            }
            let Some((bytes, span)) = self.trace.take(source, take) else {
                self.trace.stop(source);
                self.generation = None;
                return None;
            };
            if generation != source.generation() || span.is_zero() {
                self.generation = None;
                return None;
            }
            Some((bytes, span))
        }
    }

    impl Activity {
        fn devices(
            &mut self,
            gpu: &mut AppGpuCollector,
            npu: &mut AppNpuCollector,
            new_pids: &[u32],
            valid: impl Fn(Duration) -> bool,
        ) {
            if let Some((span, values)) = gpu.read_interval(new_pids) {
                let mut busy = Vec::new();
                let mut memory = Vec::new();
                for (pid, p) in values {
                    if p.dedicated != 0 || p.shared != 0 {
                        memory.push((pid, [p.dedicated, p.shared]));
                    }
                    for (engine, time) in p.busy.into_iter().enumerate() {
                        if !time.is_zero() {
                            busy.push((pid, engine, time));
                        }
                    }
                }
                // Memory is a gauge, even on the first reading or after a gap.
                self.gpu_memory = Some(memory.into_boxed_slice());
                if valid(span) {
                    self.gpu_elapsed = Some(span);
                    self.gpu = busy.into_boxed_slice();
                }
            }
            if let Some((span, values)) =
                npu.read_interval(new_pids).filter(|(span, _)| valid(*span))
            {
                self.npu_elapsed = Some(span);
                self.npu_engines = npu.engines();
                self.npu = values
                    .into_iter()
                    .filter(|(_, p)| !p.busy.is_zero())
                    .map(|(pid, p)| (pid, p.busy))
                    .collect();
            }
        }
    }

    pub struct ProcessHistoryCollector {
        disk: TraceReader,
        disk_batches: DiskBatches,
        network: TraceReader,
        gpu: AppGpuCollector,
        npu: AppNpuCollector,
        source: Box<dyn Privileged>,
        list: ProcessLister,
        identity: IdentityResolver,
        map: ProcessMap,
        tracker: ExitTracker,
        previous: CpuReading,
        last: Option<(Instant, Duration)>,
        runs: Arc<Runs>,
    }

    fn delta(
        id: ProcessId,
        run: u32,
        private: u64,
        now: ProcessCounters,
        old: ProcessCounters,
        disk: DiskBytes,
    ) -> Counters {
        Counters {
            pid: id.pid,
            created: id.create_time,
            run,
            private,
            cpu_ticks: (now.user_time + now.kernel_time)
                .saturating_sub(old.user_time + old.kernel_time),
            read: disk.read,
            write: disk.written,
        }
    }

    impl ProcessHistoryCollector {
        pub fn new(source: Box<dyn Privileged>) -> Self {
            Self {
                source,
                disk: TraceReader::new(Trace::Disk),
                disk_batches: DiskBatches::default(),
                network: TraceReader::new(Trace::Network),
                gpu: AppGpuCollector::new(&gpu::adapters()),
                npu: AppNpuCollector::new(&npu::adapters()),
                list: ProcessLister::default(),
                identity: IdentityResolver::new(),
                map: ProcessMap::new(),
                tracker: ExitTracker::new(),
                previous: CpuReading::default(),
                last: None,
                runs: Arc::default(),
            }
        }

        /// The next sample starts or releases this recorder's own subscription.
        pub fn set_disk_enabled(&mut self, enabled: bool) {
            self.disk.enabled = enabled;
        }

        pub fn set_network_enabled(&mut self, enabled: bool) {
            self.network.enabled = enabled;
        }

        pub(crate) fn resume(&mut self, runs: Arc<Runs>) {
            self.runs = runs;
        }

        pub fn sample(&mut self, interval: Duration) -> anyhow::Result<Frame> {
            self.sample_with(interval, |_| {})
        }

        pub(crate) fn sample_with(
            &mut self,
            interval: Duration,
            identify_editor: impl FnOnce(&mut [crate::model::apps::ProcessInfo]),
        ) -> anyhow::Result<Frame> {
            self.source.settle();
            self.tracker.flush(&mut *self.source);
            let entries = self.list.entries()?;
            let at = Instant::now();
            let stamp = filetime_now();
            let elapsed = self.last.and_then(|(last, speed)| {
                let span = at.duration_since(last);
                consecutive(span, speed, interval).then_some(span)
            });
            let valid = |span| {
                consecutive(
                    span,
                    self.last.map_or(interval, |(_, speed)| speed),
                    interval,
                )
            };
            let disk_elapsed =
                if let Some((bytes, span)) = self.disk.sample(&mut *self.source, |p| p.disk_io()) {
                    self.disk_batches.push(stamp, bytes);
                    valid(span).then_some(span)
                } else {
                    self.disk_batches.reset(stamp);
                    None
                };
            let mut activity = Activity::default();
            if let Some((traffic, span)) = self
                .network
                .sample(&mut *self.source, |p| p.network_traffic())
                .filter(|(_, span)| valid(*span))
            {
                activity.record_network(span, traffic);
            }
            let mut infos = self.identity.identify(&entries, None);
            identify_editor(&mut infos);
            self.map.update(&infos, stamp);
            let current = CpuReading {
                processes: entries
                    .iter()
                    .zip(infos)
                    .map(|(p, info)| ProcessReading {
                        info,
                        counters: p.cpu,
                        threads: Vec::new(),
                    })
                    .collect(),
                ..Default::default()
            };
            let mut exits = self.tracker.update(
                &self.previous,
                &current,
                &mut self.identity,
                &mut *self.source,
            );
            self.tracker.forget_listed();
            self.map
                .add_exited_at(exits.iter().map(|e| (&e.info, e.exit.time)), stamp);
            let runs = self.runs.update(&self.map, &current)?;
            let before: HashMap<_, _> = self
                .previous
                .processes
                .iter()
                .map(|p| ((p.info.pid, p.info.create_time), p))
                .collect();
            let mut rows = Vec::with_capacity(entries.len());
            let mut new_pids = Vec::new();
            for (entry, p) in entries.into_iter().zip(&current.processes) {
                let id = ProcessId::of(&p.info);
                let old = before.get(&(id.pid, id.create_time)).map_or_else(
                    || {
                        new_pids.push(id.pid);
                        ProcessCounters::default()
                    },
                    |p| p.counters,
                );
                rows.push(delta(
                    id,
                    runs.members[&id],
                    entry.memory.private_commit,
                    p.counters,
                    old,
                    self.disk_batches.take(id.pid, 0),
                ));
            }
            activity.devices(&mut self.gpu, &mut self.npu, &new_pids, valid);
            rows.sort_unstable_by_key(Counters::id);

            let mut pending = Vec::new();
            let per_cycle = time_per_cycle(&before, &current);
            // Match Summary's PID resolution: live first, then newest exit.
            exits.sort_unstable_by_key(|e| std::cmp::Reverse(e.info.create_time));
            for e in exits {
                let id = ProcessId::of(&e.info);
                let apps = self.map.apps();
                let Some(group) = apps.group_of(id) else {
                    continue;
                };
                let key = &apps.groups()[group].key;
                let Some(&run) = runs.keys.get(key) else {
                    continue;
                };
                // A worker from before a complete restart belongs to the old run.
                if self.runs.members.get(&id).is_some_and(|&old| old != run) {
                    continue;
                }
                let mut row = delta(
                    id,
                    run,
                    EXITED,
                    e.last,
                    e.counted,
                    self.disk_batches.take(id.pid, e.exit.time),
                );
                if e.exit.estimated {
                    row.private = ESTIMATED_EXIT;
                    let cycles = e.last.cycles.saturating_sub(e.counted.cycles);
                    row.cpu_ticks = per_cycle
                        .filter(|_| e.last.cycles > 0)
                        .map_or(UNKNOWN, |t| (cycles as f64 * t).round() as u64);
                }
                pending.push((e.exit.time, row));
            }
            self.runs = Arc::new(runs);
            self.previous = current;
            self.last = Some((at, interval));
            Ok(Frame {
                active: Some(self.runs.clone()),
                at,
                interval,
                stamp,
                elapsed,
                disk_elapsed,
                activity,
                rows: rows.into_boxed_slice(),
                exits: pending,
            })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::model::apps::ProcessInfo;

        #[test]
        fn resume_keeps_the_run_and_restarts_the_counter_baseline() {
            let interval = Duration::from_secs(1);
            let first = ProcessHistoryCollector::default().sample(interval).unwrap();
            let me = first
                .instances()
                .find(|id| id.pid == std::process::id())
                .unwrap();
            let mut resumed = ProcessHistoryCollector::default();
            resumed.resume(first.active.clone().unwrap());
            let next = resumed.sample(interval).unwrap();
            assert!(next.elapsed.is_none());
            assert_eq!(first.target(&[me], true), next.target(&[me], true));
        }

        #[test]
        #[ignore = "requires a running, compatible elevated RWPI service"]
        fn shared_disk_history_matches_unbuffered_io() -> anyhow::Result<()> {
            use crate::model::process_history::Window;
            use crate::service::{history::ProcessHistory, source::connect_installed};
            use anyhow::Context;

            let service = connect_installed(false)?.context("no service")?;
            let mut collector = ProcessHistoryCollector::new(Box::new(service));
            let interval = Duration::from_secs(1);
            let first = collector.sample(interval)?;
            let me = first
                .instances()
                .find(|id| id.pid == std::process::id())
                .context("no instance")?;
            let mut history = ProcessHistory::default();
            history.push(first, Window::Five);
            const BYTES: usize = 4 << 20;
            crate::collectors::etw::unbuffered_write_and_read(BYTES);
            let mut amounts = [0.; 2];
            for _ in 0..5 {
                std::thread::sleep(interval);
                let frame = collector.sample(interval)?;
                let seconds = frame.disk_elapsed.context("no disk trace")?.as_secs_f64();
                history.push(frame, Window::Five);
                let latest = |app| history.points(&[me], app, None).last()?.usage?.rates?.disk;
                let rates = latest(false).context("missing process rates")?;
                let total = latest(true).context("missing app rates")?;
                for i in 0..2 {
                    assert!(total[i] >= rates[i]);
                    amounts[i] += rates[i] * seconds;
                }
                if amounts.iter().all(|&b| b.round() >= BYTES as f64) {
                    break;
                }
            }
            println!("own physical bytes read and written: {amounts:?}");
            assert!(amounts.iter().all(|&b| b.round() >= BYTES as f64));
            collector.set_disk_enabled(false);
            assert!(collector.sample(interval)?.disk_elapsed.is_none());
            collector.set_disk_enabled(true);
            assert!(collector.sample(interval)?.disk_elapsed.is_none());
            Ok(())
        }

        #[test]
        fn disk_batches_charge_live_and_late_exits_once() {
            let mut batches = DiskBatches::default();
            let read = DiskBytes {
                read: 800,
                written: 0,
            };
            let write = DiskBytes {
                read: 0,
                written: 400,
            };
            batches.reset(70);
            batches.push(100, HashMap::from([(9, read), (20, write)]));
            assert_eq!(batches.take(20, 65), DiskBytes::default());
            assert_eq!(batches.take(9, 0), read);
            assert_eq!(batches.take(9, 95), DiskBytes::default());
            batches.push(200, HashMap::from([(20, read)]));
            assert_eq!(batches.take(20, 0), read);
            assert_eq!(batches.take(20, 85), write);
            assert_eq!(batches.take(20, 85), DiskBytes::default());
            for stamp in 201..=206 {
                batches.push(stamp, HashMap::from([(20, write)]));
            }
            assert_eq!(batches.take(20, 201), DiskBytes::default());
            assert_eq!(batches.take(20, 202), write);
        }

        #[test]
        fn run_continues_through_worker_turnover_but_not_pid_reuse() {
            let mut runs = Runs::default();
            let mut map = ProcessMap::new();
            let mut sample = |ids: &[(u32, u64)]| {
                let infos: Vec<_> = ids
                    .iter()
                    .map(|&(pid, create_time)| ProcessInfo {
                        pid,
                        create_time,
                        name: "editor.exe".into(),
                        ..Default::default()
                    })
                    .collect();
                map.update(&infos, 100);
                let current = CpuReading {
                    processes: infos
                        .into_iter()
                        .map(|info| ProcessReading {
                            info,
                            counters: ProcessCounters::default(),
                            threads: Vec::new(),
                        })
                        .collect(),
                    ..Default::default()
                };
                runs = runs.update(&map, &current).unwrap();
                runs.members[&ProcessId::of(&current.processes[0].info)]
            };
            let first = sample(&[(10, 1)]);
            assert_eq!(sample(&[(11, 2), (10, 1)]), first);
            assert_eq!(sample(&[(11, 2)]), first);
            assert_ne!(sample(&[(11, 3)]), first);
        }
    }
}

#[cfg(not(windows))]
pub struct ProcessHistoryCollector;

#[cfg(not(windows))]
impl ProcessHistoryCollector {
    pub fn new(_: Box<dyn Privileged>) -> Self {
        Self
    }
    pub(crate) fn resume(&mut self, _: std::sync::Arc<crate::model::process_history::Runs>) {}
    pub fn set_disk_enabled(&mut self, _: bool) {}
    pub fn set_network_enabled(&mut self, _: bool) {}
    pub fn sample(&mut self, _: Duration) -> anyhow::Result<Frame> {
        anyhow::bail!("not supported on this platform")
    }
}

impl Default for ProcessHistoryCollector {
    fn default() -> Self {
        Self::new(Box::new(Host::new().client()))
    }
}

#[cfg(windows)]
pub fn processors() -> u32 {
    use windows::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};
    // SAFETY: GetActiveProcessorCount has no preconditions.
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1)
}

#[cfg(not(windows))]
pub fn processors() -> u32 {
    1
}
