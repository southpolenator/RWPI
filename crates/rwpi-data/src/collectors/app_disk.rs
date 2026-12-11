//! Physical disk I/O per process, when running as administrator: bytes read and
//! written, counted from `Microsoft-Windows-Kernel-Disk` events in a trace
//! session and charged to the process each event names, which is the process
//! that issued the I/O. File I/O per process (cache hits included) needs none of
//! this: the process list has it, see [`crate::collectors::app_cpu`].
//!
//! As for network traffic, Windows keeps no running total, so the period has
//! only what the session counted: with [`set_always`](AppDiskCollector::set_always)
//! the session runs as long as the collector, otherwise only while sampled.
//! I/O the kernel issues on its own (the cache manager's write-back of what
//! applications wrote, paging) is charged to System. The session is
//! [`Privileged`](crate::collectors::privileged::Privileged): in this process,
//! or in the RWPI service.

#[cfg(windows)]
pub use imp::AppDiskCollector;
#[cfg(not(windows))]
pub use stub::AppDiskCollector;

#[cfg(windows)]
mod imp {
    use std::time::Duration;

    use crate::model::app_cpu::AppsCpu;
    use crate::model::disk::{AppsDisk, DiskPeriod};
    use crate::model::network::instance_of_pid;
    use crate::model::process_map::ProcessId;

    use crate::collectors::privileged::{Privileged, Trace, TraceUse};

    /// Rates over less time than this are mostly noise; the first sample after
    /// the trace starts waits until it has run this long.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    pub struct AppDiskCollector {
        /// The disk trace (elevated only), in this process or the service.
        trace: TraceUse,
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
                trace: TraceUse::new(Trace::Disk),
                always: false,
                period: DiskPeriod::default(),
                processes: Vec::new(),
            }
        }

        /// Starts counting (elevated), so the next sample has the I/O.
        pub fn prepare(&mut self, privileged: &mut dyn Privileged) {
            self.trace.start(privileged);
        }

        /// With `always`, the session keeps running while paused (and starts
        /// now); otherwise it runs only while sampled.
        pub fn set_always(&mut self, always: bool, privileged: &mut dyn Privileged) {
            self.always = always;
            if always {
                self.prepare(privileged);
            }
        }

        /// Takes the I/O counted since the previous drain, resolved by the
        /// latest process instances, and adds it to the period; `None` without a
        /// session.
        fn drain(&mut self, privileged: &mut dyn Privileged) -> Option<AppsDisk> {
            let (by_process, span) = self
                .trace
                .take(privileged, |privileged| privileged.disk_io())?;
            let disk = AppsDisk::of(instance_of_pid(&self.processes), &by_process, span);
            self.period.add(&disk);
            Some(disk)
        }

        /// Physical disk I/O since the previous sample, by process instance,
        /// resolved by `cpu`, the CPU sample of the same pass. `None` when it is
        /// not counted (not elevated, or the session failed).
        pub fn sample(
            &mut self,
            cpu: &AppsCpu,
            privileged: &mut dyn Privileged,
        ) -> Option<AppsDisk> {
            self.prepare(privileged);
            if self.trace.counting() {
                let ran = self.trace.since().elapsed();
                if ran < MIN_RATE_SPAN {
                    std::thread::sleep(MIN_RATE_SPAN - ran);
                }
            }
            self.processes = instances(cpu);
            self.drain(privileged)
        }

        /// The I/O over the period up to now, resolved by `span`, the CPU period
        /// (its processes include those that exited during it); `None` when it is
        /// not counted.
        pub fn period(
            &mut self,
            span: &AppsCpu,
            privileged: &mut dyn Privileged,
        ) -> Option<DiskPeriod> {
            self.prepare(privileged);
            if !self.trace.counting() {
                return None;
            }
            self.processes = instances(span);
            self.drain(privileged);
            Some(self.period.clone())
        }

        /// Starts the period afresh: what was counted so far is dropped.
        pub fn reset_period(&mut self, privileged: &mut dyn Privileged) {
            self.trace
                .take(privileged, |privileged| privileged.disk_io());
            self.period = DiskPeriod::default();
        }

        /// Stops the trace session until the next sample, unless it runs always;
        /// what it counted until now stays in the period.
        pub fn pause(&mut self, privileged: &mut dyn Privileged) {
            if self.always {
                return;
            }
            self.drain(privileged);
            self.trace.stop(privileged);
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::collectors::privileged::Privileged;
    use crate::model::app_cpu::AppsCpu;
    use crate::model::disk::{AppsDisk, DiskPeriod};

    #[derive(Default)]
    pub struct AppDiskCollector;

    impl AppDiskCollector {
        pub fn new() -> Self {
            Self
        }

        pub fn prepare(&mut self, _privileged: &mut dyn Privileged) {}

        pub fn set_always(&mut self, _always: bool, _privileged: &mut dyn Privileged) {}

        pub fn sample(
            &mut self,
            _cpu: &AppsCpu,
            _privileged: &mut dyn Privileged,
        ) -> Option<AppsDisk> {
            None
        }

        pub fn period(
            &mut self,
            _span: &AppsCpu,
            _privileged: &mut dyn Privileged,
        ) -> Option<DiskPeriod> {
            None
        }

        pub fn reset_period(&mut self, _privileged: &mut dyn Privileged) {}

        pub fn pause(&mut self, _privileged: &mut dyn Privileged) {}
    }
}
