//! Per-application CPU use, from the system process list (processor times and
//! kernel activity of every process and thread; no process handles needed) and
//! the processors' interrupt and DPC times. Thread names and start modules are
//! read only for the busiest threads of one application, the one being inspected.

#[cfg(windows)]
pub use imp::AppCpuCollector;

/// Threads of the inspected application whose name and start module are read.
pub const INSPECTED_THREADS: usize = 20;

#[cfg(windows)]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::mem::size_of;
    use std::time::{Duration, Instant};

    use crate::model::app_cpu::{
        app_cpu, AppsCpu, CpuReading, ExitedProcess, ProcessCounters, ProcessReading, SystemTimes,
    };
    use crate::model::process_map::ProcessMap;
    use anyhow::Context as _;
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessorPerformanceInformation,
    };
    use windows::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};

    use super::INSPECTED_THREADS;
    use crate::collectors::exits::ExitTracker;
    use crate::collectors::identity::IdentityResolver;
    use crate::collectors::power;
    use crate::collectors::privileged::{Privileged, ThreadDetail, ThreadQuery};
    use crate::collectors::process::ProcessLister;

    /// Rates over less time than this are mostly noise (processor times advance
    /// in clock ticks of ~15.6 ms); a first sample waits this long once.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION` with the DPC and interrupt times
    /// the SDK calls `Reserved1`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct ProcessorTimes {
        idle: i64,
        kernel: i64,
        user: i64,
        dpc: i64,
        interrupt: i64,
        _interrupt_count: u32,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ProcessorTimes>() == 48);

    /// Where the period starts.
    struct Baseline {
        at: Instant,
        /// Wall-clock time (FILETIME units): processes created later started
        /// during the period.
        filetime: u64,
        reading: CpuReading,
    }

    pub struct AppCpuCollector {
        lister: ProcessLister,
        identity: IdentityResolver,
        exits: ExitTracker,
        logical_processors: usize,
        previous: Option<(Instant, CpuReading)>,
        /// Sampling was paused since `previous`: the next rates need a fresh span.
        rates_stale: bool,
        baseline: Option<Baseline>,
        /// Processes that exited during the period, counted from the baseline.
        period_exited: Vec<ExitedProcess>,
        /// Exits already in `period_exited` that `ExitTracker` still lists.
        period_exits_seen: HashSet<(u32, u64)>,
        /// By (thread ID, thread creation time).
        details: HashMap<(u32, u64), ThreadDetail>,
        processor_buf: Vec<ProcessorTimes>,
    }

    impl AppCpuCollector {
        pub fn new() -> anyhow::Result<Self> {
            // SAFETY: GetActiveProcessorCount has no preconditions.
            let logical_processors =
                unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
            Ok(Self {
                lister: ProcessLister::default(),
                identity: IdentityResolver::new(),
                exits: ExitTracker::new(),
                logical_processors: logical_processors.max(1),
                previous: None,
                rates_stale: false,
                baseline: None,
                period_exited: Vec::new(),
                period_exits_seen: HashSet::new(),
                details: HashMap::new(),
                processor_buf: vec![ProcessorTimes::default(); logical_processors.max(1)],
            })
        }

        /// Processor use since the previous sample (however long ago: the average
        /// over the interval), or over a fresh 200 ms span when there is none
        /// (first sample), it is too recent, or sampling was paused in between.
        /// The busiest threads of the application with key `inspect` get their
        /// names and start modules. Processes that exited in between count until
        /// their exit, read through `privileged` (process handles, and elevated,
        /// start and exit events); the period ([`period`](Self::period)) starts
        /// with the first sample. Every reading of the process list updates `map`,
        /// which groups the result.
        pub fn sample(
            &mut self,
            inspect: Option<&str>,
            map: &mut ProcessMap,
            privileged: &mut dyn Privileged,
        ) -> anyhow::Result<AppsCpu> {
            let (mut at, mut reading) = self.read(map, privileged)?;
            let last = self.previous.take();
            let fresh = self.rates_stale
                || last
                    .as_ref()
                    .is_none_or(|(before, _)| at.duration_since(*before) < MIN_RATE_SPAN);
            let span_start = if fresh {
                let first = (at, reading);
                std::thread::sleep(MIN_RATE_SPAN);
                (at, reading) = self.read(map, privileged)?;
                Some(first)
            } else {
                None
            };
            // Exits since the last reading, however long ago; rates over the span.
            let since_last = last
                .as_ref()
                .or(span_start.as_ref())
                .expect("a previous reading or a fresh span");
            let rates_from = span_start.as_ref().unwrap_or(since_last);
            if self.baseline.is_none() {
                self.baseline = Some(Baseline {
                    at: since_last.0,
                    filetime: power::filetime_now(),
                    reading: since_last.1.clone(),
                });
            }
            let exited = self
                .exits
                .update(&since_last.1, &reading, &mut self.identity, privileged);
            self.record_exits(&exited);
            add_exited(map, &exited);
            // After a pause, what processes used before the span is not "now":
            // they are listed, adding nothing.
            let live_exited: Vec<ExitedProcess> = if span_start.is_some() && last.is_some() {
                exited
                    .into_iter()
                    .map(|e| ExitedProcess {
                        counted: e.last,
                        ..e
                    })
                    .collect()
            } else {
                exited
            };
            let mut cpu = app_cpu(
                &rates_from.1,
                &reading,
                &live_exited,
                at.duration_since(rates_from.0),
                self.logical_processors,
                map.apps(),
            );
            self.rates_stale = false;
            cpu.exit_events = self.exits.has_events();
            let live: HashSet<(u32, u64)> = reading
                .processes
                .iter()
                .flat_map(|p| p.threads.iter().map(|t| (t.tid, t.create_time)))
                .collect();
            self.details.retain(|key, _| live.contains(key));
            if let Some(key) = inspect {
                self.describe_threads(&mut cpu, key, privileged);
            }
            self.previous = Some((at, reading));
            Ok(cpu)
        }

        /// Reads the process list into `map` without a sample (for a part grouped
        /// by the map without a CPU sample in its pass: the memory scan).
        pub fn update_map(
            &mut self,
            map: &mut ProcessMap,
            privileged: &mut dyn Privileged,
        ) -> anyhow::Result<()> {
            self.read(map, privileged).map(drop)
        }

        /// While sampling is paused: stops the trace session, and has the next
        /// sample measure rates over a fresh span. Process handles and the last
        /// reading are kept, so processes that exit meanwhile still count in the
        /// period.
        pub fn pause(&mut self, privileged: &mut dyn Privileged) {
            self.exits.stop_events(privileged);
            self.rates_stale = true;
        }

        /// What every process used from the start of the period (the first sample,
        /// or the last [`reset_period`](Self::reset_period)) to the latest sample,
        /// processes that exited in between included, and the start in FILETIME
        /// units, grouped by `map`. `None` before a sample after the start.
        pub fn period(&self, map: &mut ProcessMap) -> Option<(AppsCpu, u64)> {
            let baseline = self.baseline.as_ref()?;
            let (at, reading) = self.previous.as_ref()?;
            let span = at.duration_since(baseline.at);
            if span.is_zero() {
                return None;
            }
            // Processes that exited long ago may have left the map.
            add_exited(map, &self.period_exited);
            let mut cpu = app_cpu(
                &baseline.reading,
                reading,
                &self.period_exited,
                span,
                self.logical_processors,
                map.apps(),
            );
            cpu.exit_events = self.exits.has_events();
            Some((cpu, baseline.filetime))
        }

        /// Starts the period at the latest sample.
        pub fn reset_period(&mut self) {
            if let Some((at, reading)) = &self.previous {
                self.baseline = Some(Baseline {
                    at: *at,
                    filetime: power::filetime_now(),
                    reading: reading.clone(),
                });
            }
            self.period_exited.clear();
        }

        /// Adds exits not seen before to the period, counted from the baseline
        /// (or from their start, if they started after it). `exited` lists each
        /// exit for a while after it; only the first time counts.
        fn record_exits(&mut self, exited: &[ExitedProcess]) {
            let Some(baseline) = &self.baseline else {
                return;
            };
            let at_start: HashMap<(u32, u64), &ProcessCounters> = baseline
                .reading
                .processes
                .iter()
                .map(|p| ((p.info.pid, p.info.create_time), &p.counters))
                .collect();
            let mut seen = HashSet::new();
            for e in exited {
                let key = (e.info.pid, e.info.create_time);
                seen.insert(key);
                if !self.period_exits_seen.contains(&key) {
                    self.period_exited.push(ExitedProcess {
                        counted: at_start.get(&key).map(|c| **c).unwrap_or_default(),
                        ..e.clone()
                    });
                }
            }
            self.period_exits_seen = seen;
        }

        fn read(
            &mut self,
            map: &mut ProcessMap,
            privileged: &mut dyn Privileged,
        ) -> anyhow::Result<(Instant, CpuReading)> {
            // Events up to now, before the list is read.
            self.exits.flush(privileged);
            let entries = self.lister.entries_with_threads()?;
            let at = Instant::now();
            let system = self.system_times()?;
            let infos = self.identity.identify(&entries, Some(privileged));
            map.update(&infos, power::filetime_now());
            let processes = entries
                .into_iter()
                .zip(infos)
                .map(|(entry, info)| ProcessReading {
                    info,
                    counters: entry.cpu,
                    threads: entry.threads,
                })
                .collect();
            Ok((at, CpuReading { processes, system }))
        }

        /// Summed over the processors of the calling thread's processor group (all
        /// processors on machines with at most 64); only ratios of these are used.
        fn system_times(&mut self) -> anyhow::Result<SystemTimes> {
            let bytes = u32::try_from(self.processor_buf.len() * size_of::<ProcessorTimes>())
                .context("too many processors")?;
            let mut returned = 0u32;
            // SAFETY: the buffer is writable for `bytes` bytes and `returned` is a
            // valid out-pointer.
            unsafe {
                NtQuerySystemInformation(
                    SystemProcessorPerformanceInformation,
                    self.processor_buf.as_mut_ptr().cast(),
                    bytes,
                    &mut returned,
                )
            }
            .ok()
            .context("NtQuerySystemInformation(SystemProcessorPerformanceInformation)")?;
            let count =
                (returned as usize / size_of::<ProcessorTimes>()).min(self.processor_buf.len());
            let ticks = |v: i64| v.max(0) as u64;
            let mut times = SystemTimes::default();
            for p in &self.processor_buf[..count] {
                times.idle += ticks(p.idle);
                times.kernel += ticks(p.kernel);
                times.user += ticks(p.user);
                times.dpc += ticks(p.dpc);
                times.interrupt += ticks(p.interrupt);
            }
            Ok(times)
        }

        /// Names and start modules of the busiest threads of application `key`,
        /// cached per thread instance.
        fn describe_threads(
            &mut self,
            cpu: &mut AppsCpu,
            key: &str,
            privileged: &mut dyn Privileged,
        ) {
            let Some(app) = cpu.app(key) else { return };
            let mut threads: Vec<(usize, usize, f64)> = app
                .processes
                .iter()
                .flat_map(|&p| {
                    cpu.processes[p]
                        .threads
                        .iter()
                        .enumerate()
                        .map(move |(t, thread)| (p, t, thread.total()))
                })
                .collect();
            threads.sort_by(|a, b| b.2.total_cmp(&a.2));
            threads.truncate(INSPECTED_THREADS);
            // Threads not described yet, in one call.
            let unknown: Vec<(usize, usize)> = threads
                .iter()
                .map(|&(p, t, _)| (p, t))
                .filter(|&(p, t)| {
                    let thread = &cpu.processes[p].threads[t];
                    !self.details.contains_key(&(thread.tid, thread.create_time))
                })
                .collect();
            if !unknown.is_empty() {
                let queries: Vec<ThreadQuery> = unknown
                    .iter()
                    .map(|&(p, t)| ThreadQuery {
                        pid: cpu.processes[p].pid,
                        tid: cpu.processes[p].threads[t].tid,
                        start_address: cpu.processes[p].threads[t].start_address,
                    })
                    .collect();
                match privileged.thread_details(&queries) {
                    Ok(details) => {
                        for ((p, t), detail) in unknown.into_iter().zip(details) {
                            let thread = &cpu.processes[p].threads[t];
                            self.details
                                .insert((thread.tid, thread.create_time), detail);
                        }
                    }
                    Err(e) => tracing::debug!("thread details: {e:#}"),
                }
            }
            for (p, t, _) in threads {
                let thread = &mut cpu.processes[p].threads[t];
                if let Some(detail) = self.details.get(&(thread.tid, thread.create_time)) {
                    thread.name.clone_from(&detail.name);
                    thread.start.clone_from(&detail.start);
                }
            }
        }
    }

    /// Has `map` know processes that exited, so their figures can be grouped.
    fn add_exited(map: &mut ProcessMap, exited: &[ExitedProcess]) {
        if !exited.is_empty() {
            let infos: Vec<_> = exited.iter().map(|e| e.info.clone()).collect();
            map.add_exited(&infos, power::filetime_now());
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::model::app_cpu::ProcessCpu;
        use crate::service::source::privileged_for_tests;

        #[test]
        fn samples_this_process_and_describes_its_threads() {
            let mut collector = AppCpuCollector::new().expect("collector");
            let mut p = privileged_for_tests().expect("privileged calls");
            let mut map = ProcessMap::new();
            // Keep a thread busy, so this process has processor time to show.
            let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let spin = {
                let stop = stop.clone();
                std::thread::Builder::new()
                    .name("rwpi-test-spin".into())
                    .spawn(move || {
                        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                            std::hint::spin_loop();
                        }
                    })
                    .expect("spawn")
            };
            let pid = std::process::id();
            let first = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let app_key = first
                .apps
                .iter()
                .find(|a| a.processes.iter().any(|&p| first.processes[p].pid == pid))
                .map(|a| a.key.clone())
                .expect("this process is in an app");
            std::thread::sleep(Duration::from_millis(300));
            let cpu = collector
                .sample(Some(&app_key), &mut map, p.as_mut())
                .expect("sample");
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            spin.join().expect("join");

            assert!(cpu.interval >= MIN_RATE_SPAN);
            assert!(cpu.system.busy > 0.);
            let me = cpu
                .processes
                .iter()
                .find(|p| p.pid == pid)
                .expect("this process");
            assert!(me.usage.threads >= 2);
            // Other tests run in this process too, so it need not be the busiest;
            // spinning, it is among those described.
            let spinner = me
                .threads
                .iter()
                .find(|t| t.name.as_deref() == Some("rwpi-test-spin"))
                .expect("the spinning thread is described by name");
            // Other tests load the machine, so how much it got varies.
            assert!(spinner.total() > 0.);
            assert!(me.usage.total() >= spinner.total());
            assert!(
                spinner
                    .start
                    .as_deref()
                    .is_some_and(|m| m.ends_with(".exe")),
                "start module {:?}",
                spinner.start
            );
        }

        /// A child of this process that keeps a processor busy for a while and
        /// exits; `cmd` counting in a loop (~0.8 s).
        fn busy_child() -> std::process::Child {
            use std::os::windows::process::CommandExt;
            std::process::Command::new(r"C:\Windows\System32\cmd.exe")
                .raw_arg("/d /c \"for /L %i in (1,1,3000000) do @rem\"")
                .spawn()
                .expect("spawn cmd")
        }

        /// The exit code of process `pid` (259, `STILL_ACTIVE`, while it runs),
        /// or `None` when no process object of that PID can be opened.
        fn exit_code(pid: u32) -> Option<u32> {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Threading::{
                GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
            };
            // SAFETY: OpenProcess has no memory-safety preconditions.
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
            let mut code = 0u32;
            // SAFETY: the handle is valid and `code` is writable.
            let read = unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok();
            // SAFETY: opened above, not used after this.
            let _ = unsafe { CloseHandle(handle) };
            read.then_some(code)
        }

        /// The process `pid` has not exited.
        fn still_running(pid: u32) -> bool {
            exit_code(pid) == Some(259)
        }

        /// The process `pid` has exited but its object can still be opened:
        /// something holds a handle to it.
        fn exited_but_open(pid: u32) -> bool {
            exit_code(pid).is_some_and(|code| code != 259)
        }

        fn find(cpu: &AppsCpu, pid: u32) -> Vec<&ProcessCpu> {
            cpu.processes.iter().filter(|p| p.pid == pid).collect()
        }

        #[test]
        fn the_period_counts_a_process_that_exits_while_paused() {
            let mut collector = AppCpuCollector::new().expect("collector");
            let mut p = privileged_for_tests().expect("privileged calls");
            let mut map = ProcessMap::new();
            let mut child = busy_child();
            let pid = child.id();
            // The first sample starts the period, with the child running.
            collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            assert!(
                collector.period(&mut map).is_some(),
                "two readings: a period"
            );
            collector.pause(p.as_mut());
            assert!(child.wait().expect("wait").success());

            let live = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let exited = |cpu: &AppsCpu| -> Vec<ProcessCpu> {
                find(cpu, pid)
                    .into_iter()
                    .filter(|p| p.exit.is_some())
                    .cloned()
                    .collect()
            };
            let listed = exited(&live);
            assert_eq!(listed.len(), 1, "listed as exited");
            assert_eq!(
                listed[0].usage.total(),
                0.,
                "after a pause, the time before the fresh span is not live use"
            );
            let (period, since) = collector.period(&mut map).expect("period");
            assert!(since > 0);
            let counted = exited(&period);
            assert_eq!(counted.len(), 1, "in the period, once");
            assert!(counted[0].usage.total() > 0., "its time in the period");

            // A new period starts after the exit: it is not counted again.
            collector.reset_period();
            assert!(
                collector.period(&mut map).is_none(),
                "one reading: no period yet"
            );
            let _ = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let (period, _) = collector.period(&mut map).expect("period");
            assert!(exited(&period).is_empty());
        }

        #[test]
        fn counts_a_process_that_exits_between_samples_from_its_handle() {
            let mut collector = AppCpuCollector::new().expect("collector");
            let mut p = privileged_for_tests().expect("privileged calls");
            let mut map = ProcessMap::new();
            collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let mut child = busy_child();
            let pid = child.id();
            // In this sample it runs, so the collector opens it.
            let running = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            assert!(
                find(&running, pid).iter().any(|p| p.exit.is_none()),
                "running child listed"
            );
            assert!(child.wait().expect("wait").success());
            let after = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let listed = find(&after, pid);
            assert_eq!(listed.len(), 1, "listed once, as exited");
            let gone = listed[0];
            let exit = gone.exit.expect("marked exited");
            assert!(!exit.estimated, "read through its handle");
            assert_eq!(exit.code, Some(0));
            assert!(exit.time > gone.create_time);
            assert!(
                gone.usage.total() > 0.,
                "processor time after the last sample"
            );
            assert!(gone.usage.cpu_time > Duration::ZERO);
            // Its app is this test process's, which still runs.
            let app = after
                .apps
                .iter()
                .find(|a| a.processes.iter().any(|&i| after.processes[i].pid == pid))
                .expect("grouped");
            assert!(!app.exited);

            // Still listed in the next sample, adding nothing.
            let later = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let listed = find(&later, pid);
            assert_eq!(listed.len(), 1);
            assert!(listed[0].exit.is_some());
            assert_eq!(listed[0].usage.total(), 0.);
        }

        /// Elevated: a process that starts and exits between two samples is
        /// counted, exactly when it can still be opened (this test holds its
        /// handle) and estimated from cycles when it is gone. Unelevated it is
        /// not seen at all.
        #[test]
        fn counts_processes_that_start_and_exit_between_samples_when_elevated() {
            let mut collector = AppCpuCollector::new().expect("collector");
            let mut p = privileged_for_tests().expect("privileged calls");
            let mut map = ProcessMap::new();
            collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let mut held = busy_child();
            let held_pid = held.id();
            let gone = busy_child();
            let gone_pid = gone.id();
            // Closes this test's handle: once it exits, nothing keeps it.
            drop(gone);
            assert!(held.wait().expect("wait").success());
            // Wait for the other one to exit too, without a handle, and for its
            // process object to go. Another program may keep it open (endpoint
            // security does), and then it is still read exactly.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            while std::time::Instant::now() < deadline
                && (still_running(gone_pid) || exited_but_open(gone_pid))
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            let gone_held_elsewhere = exited_but_open(gone_pid);
            // Its exit event may be only just logged: a flush hands it to the
            // consumer thread without waiting, and the collector would wait for
            // it a sample longer. Windows delivers buffers at least once a second.
            std::thread::sleep(Duration::from_millis(1100));
            let cpu = collector
                .sample(None, &mut map, p.as_mut())
                .expect("sample");
            let elevated = p.elevated();
            assert_eq!(cpu.exit_events, elevated);
            // Exited ones only: a running process may have taken over the PID of
            // the child that is gone (other tests start processes too).
            let exited = |pid| -> Vec<&ProcessCpu> {
                find(&cpu, pid)
                    .into_iter()
                    .filter(|p| p.exit.is_some())
                    .collect()
            };
            let held_listed = exited(held_pid);
            let gone_listed = exited(gone_pid);
            if !elevated {
                assert!(held_listed.is_empty() && gone_listed.is_empty());
                eprintln!("not elevated: processes between samples are not seen, as expected");
                return;
            }
            let held_exit = held_listed
                .first()
                .and_then(|p| p.exit)
                .expect("held one listed");
            assert!(!held_exit.estimated, "opened through its start event");
            assert!(held_listed[0].usage.total() > 0.);
            let gone_exit = gone_listed
                .first()
                .and_then(|p| p.exit)
                .expect("gone one listed");
            if gone_held_elsewhere {
                eprintln!("another program holds the exited child open: read exactly");
                assert!(!gone_exit.estimated, "opened through its start event");
                assert!(gone_listed[0].usage.total() > 0.);
            } else {
                assert!(gone_exit.estimated, "known only from its exit event");
                assert!(gone_listed[0].usage.estimated > 0.);
            }
            for p in [held_listed[0], gone_listed[0]] {
                let app = cpu
                    .apps
                    .iter()
                    .find(|a| a.processes.iter().any(|&i| cpu.processes[i].pid == p.pid))
                    .expect("grouped");
                assert!(
                    app.processes
                        .iter()
                        .any(|&i| cpu.processes[i].pid == std::process::id()),
                    "charged to its parent's app"
                );
            }
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::collectors::privileged::Privileged;
    use crate::model::app_cpu::AppsCpu;
    use crate::model::process_map::ProcessMap;

    pub struct AppCpuCollector;

    impl AppCpuCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("per-application CPU use is only available on Windows")
        }

        pub fn sample(
            &mut self,
            _inspect: Option<&str>,
            _map: &mut ProcessMap,
            _privileged: &mut dyn Privileged,
        ) -> anyhow::Result<AppsCpu> {
            anyhow::bail!("per-application CPU use is only available on Windows")
        }

        pub fn update_map(
            &mut self,
            _map: &mut ProcessMap,
            _privileged: &mut dyn Privileged,
        ) -> anyhow::Result<()> {
            anyhow::bail!("per-application CPU use is only available on Windows")
        }

        pub fn pause(&mut self, _privileged: &mut dyn Privileged) {}

        pub fn period(&self, _map: &mut ProcessMap) -> Option<(AppsCpu, u64)> {
            None
        }

        pub fn reset_period(&mut self) {}
    }
}

#[cfg(not(windows))]
pub use stub::AppCpuCollector;
