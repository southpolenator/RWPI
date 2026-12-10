//! Physical disk I/O per process, when running as administrator: bytes read and
//! written, counted from `Microsoft-Windows-Kernel-Disk` events in a trace
//! session and charged to the process each event names, which is the process
//! that issued the I/O. File I/O per process (cache hits included) needs none of
//! this: the process list has it, see [`crate::app_cpu`].
//!
//! As for network traffic, Windows keeps no running total, so the period has
//! only what the session counted: with [`set_always`](AppDiskCollector::set_always)
//! the session runs as long as the collector, otherwise only while sampled.
//! I/O the kernel issues on its own (the cache manager's write-back of what
//! applications wrote, paging) is charged to System.

#[cfg(windows)]
pub use imp::AppDiskCollector;
#[cfg(not(windows))]
pub use stub::AppDiskCollector;

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::disk::{AppsDisk, DiskPeriod};
    use rwpi_core::network::instance_of_pid;
    use rwpi_core::process_map::ProcessId;

    use crate::elevation;
    use crate::etw::DiskEvents;

    /// Rates over less time than this are mostly noise; the first sample after
    /// the trace starts waits until it has run this long.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    pub struct AppDiskCollector {
        /// The trace session, while counting (elevated only).
        events: Option<DiskEvents>,
        /// Since when the session's counts run: its start or the latest drain.
        since: Instant,
        /// Starting the session failed; not tried again until paused.
        failed: bool,
        /// Keep the session running while paused, so the period misses nothing.
        always: bool,
        period: DiskPeriod,
        /// The latest process instances seen, to resolve PIDs when draining
        /// without a new process list (on pause).
        processes: Vec<(ProcessId, bool)>,
    }

    impl Default for AppDiskCollector {
        fn default() -> Self {
            Self::new()
        }
    }

    /// The instances of a CPU sample, and whether each is running.
    fn instances(cpu: &AppsCpu) -> Vec<(ProcessId, bool)> {
        cpu.processes
            .iter()
            .map(|p| {
                let id = ProcessId {
                    pid: p.pid,
                    create_time: p.create_time,
                };
                (id, p.exit.is_none())
            })
            .collect()
    }

    impl AppDiskCollector {
        pub fn new() -> Self {
            Self {
                events: None,
                since: Instant::now(),
                failed: false,
                always: false,
                period: DiskPeriod::default(),
                processes: Vec::new(),
            }
        }

        /// Starts counting (elevated), so the next sample has the I/O.
        pub fn prepare(&mut self) {
            if self.events.is_some() || self.failed || !elevation::is_elevated() {
                return;
            }
            match DiskEvents::start() {
                Ok(events) => {
                    self.events = Some(events);
                    self.since = Instant::now();
                }
                Err(e) => {
                    tracing::warn!("per-application disk I/O unavailable: {e:#}");
                    self.failed = true;
                }
            }
        }

        /// With `always`, the session keeps running while paused (and starts
        /// now); otherwise it runs only while sampled.
        pub fn set_always(&mut self, always: bool) {
            self.always = always;
            if always {
                self.prepare();
            }
        }

        /// Takes the I/O counted since the previous drain, resolved by the
        /// latest process instances, and adds it to the period; `None` without a
        /// session.
        fn drain(&mut self) -> Option<AppsDisk> {
            let events = self.events.as_ref()?;
            events.flush();
            let now = Instant::now();
            let (by_process, count) = events.take();
            let span = now - self.since;
            self.since = now;
            tracing::trace!("{count} disk events over {span:?}");
            let disk = AppsDisk::of(instance_of_pid(&self.processes), &by_process, span);
            self.period.add(&disk);
            Some(disk)
        }

        /// Physical disk I/O since the previous sample, by process instance,
        /// resolved by `cpu`, the CPU sample of the same pass. `None` when it is
        /// not counted (not elevated, or the session failed).
        pub fn sample(&mut self, cpu: &AppsCpu) -> Option<AppsDisk> {
            self.prepare();
            if self.events.is_some() {
                let ran = self.since.elapsed();
                if ran < MIN_RATE_SPAN {
                    std::thread::sleep(MIN_RATE_SPAN - ran);
                }
            }
            self.processes = instances(cpu);
            self.drain()
        }

        /// The I/O over the period up to now, resolved by `span`, the CPU period
        /// (its processes include those that exited during it); `None` when it is
        /// not counted.
        pub fn period(&mut self, span: &AppsCpu) -> Option<DiskPeriod> {
            self.prepare();
            self.events.as_ref()?;
            self.processes = instances(span);
            self.drain();
            Some(self.period.clone())
        }

        /// Starts the period afresh: what was counted so far is dropped.
        pub fn reset_period(&mut self) {
            if let Some(events) = &self.events {
                events.flush();
                events.take();
                self.since = Instant::now();
            }
            self.period = DiskPeriod::default();
        }

        /// Stops the trace session until the next sample, unless it runs always;
        /// what it counted until now stays in the period.
        pub fn pause(&mut self) {
            if self.always {
                return;
            }
            self.drain();
            self.events = None;
            self.failed = false;
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::disk::{AppsDisk, DiskPeriod};

    #[derive(Default)]
    pub struct AppDiskCollector;

    impl AppDiskCollector {
        pub fn new() -> Self {
            Self
        }

        pub fn prepare(&mut self) {}

        pub fn set_always(&mut self, _always: bool) {}

        pub fn sample(&mut self, _cpu: &AppsCpu) -> Option<AppsDisk> {
            None
        }

        pub fn period(&mut self, _span: &AppsCpu) -> Option<DiskPeriod> {
            None
        }

        pub fn reset_period(&mut self) {}

        pub fn pause(&mut self) {}
    }
}
