//! NPU use per process, unelevated: how long NPU engines ran each process's work
//! and the NPU memory it holds, from PDH's `GPU Engine(*)\Running Time` and
//! `GPU Process Memory(*)` counters, narrowed to the NPUs' adapters. Windows
//! keeps them for every process that has an NPU open, named "pid_<pid>_luid_…".
//!
//! Running time is a running total per process, as processor time is, so the
//! period ("since clear") is the difference between readings and needs nothing
//! running in between. What a process ran after the last reading before it exited
//! is lost with it.

#[cfg(windows)]
pub use imp::AppNpuCollector;
#[cfg(not(windows))]
pub use stub::AppNpuCollector;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use anyhow::Context;
    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::network::instance_of_pid;
    use rwpi_core::npu::{AppsNpu, NpuInfo, NpuPeriod, NpuProcess};
    use rwpi_core::process_map::ProcessId;
    use tracing::warn;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};

    use crate::graphics::imp::{luid_instance, pid_of};
    use crate::pdh::{self, read_array};

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    /// The counters of one NPU.
    struct Counters {
        running: PDH_HCOUNTER,
        dedicated: PDH_HCOUNTER,
        shared: PDH_HCOUNTER,
    }

    /// Running time (a running total) and NPU memory, by PID.
    type Reading = HashMap<u32, NpuProcess>;

    struct Source {
        query: pdh::Query,
        counters: Vec<Counters>,
        engines: u32,
    }

    impl Source {
        fn new(npus: &[NpuInfo]) -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let add = |object: &str, counter: &str, npu: &NpuInfo| {
                let path =
                    HSTRING::from(format!(r"\{object}(*{}*)\{counter}", luid_instance(npu.id)));
                query.add(PCWSTR(path.as_ptr()))
            };
            let counters = npus
                .iter()
                .map(|npu| {
                    Ok(Counters {
                        running: add("GPU Engine", "Running Time", npu)?,
                        dedicated: add("GPU Process Memory", "Dedicated Usage", npu)?,
                        shared: add("GPU Process Memory", "Shared Usage", npu)?,
                    })
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(Self {
                query,
                counters,
                engines: npus.iter().map(|n| n.engines).sum::<u32>().max(1),
            })
        }

        fn read(&self) -> anyhow::Result<Reading> {
            self.query.collect()?;
            let mut by_pid = Reading::new();
            for c in &self.counters {
                // Raw counts, so the formatted value is the count itself.
                for (name, ticks) in read_array(c.running, PDH_FMT(0))? {
                    if let Some(pid) = pid_of(&name) {
                        by_pid.entry(pid).or_default().busy +=
                            Duration::from_nanos((ticks.max(0.) as u64).saturating_mul(100));
                    }
                }
                for counter in [c.dedicated, c.shared] {
                    for (name, bytes) in read_array(counter, PDH_FMT(0))? {
                        if let Some(pid) = pid_of(&name) {
                            by_pid.entry(pid).or_default().memory += bytes.max(0.) as u64;
                        }
                    }
                }
            }
            Ok(by_pid)
        }
    }

    /// What each PID ran between `before` and `now` (running totals) and the
    /// memory it holds now. A PID new since `before`, or whose total went down
    /// (its process was replaced), ran all of its total since.
    fn between(before: &Reading, now: &Reading) -> Reading {
        now.iter()
            .map(|(&pid, n)| {
                let busy = match before.get(&pid) {
                    Some(b) if b.busy <= n.busy => n.busy - b.busy,
                    _ => n.busy,
                };
                (
                    pid,
                    NpuProcess {
                        busy,
                        memory: n.memory,
                    },
                )
            })
            .collect()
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

    pub struct AppNpuCollector {
        /// `None` without an NPU, or when the counters could not be opened.
        source: Option<Source>,
        /// The latest reading, and when.
        last: Option<(Instant, Reading)>,
        /// Sampling was paused: the next sample measures afresh.
        fresh: bool,
        period: NpuPeriod,
        /// The latest process instances seen, to resolve PIDs when reading
        /// without a new process list.
        processes: Vec<(ProcessId, bool)>,
        /// A failed reading was logged; not again until one succeeds.
        warned: bool,
    }

    impl AppNpuCollector {
        /// Counts the use of `npus` (from [`crate::npu::adapters`]). The first
        /// reading, now, starts the period.
        pub fn new(npus: &[NpuInfo]) -> Self {
            let source = (!npus.is_empty())
                .then(|| Source::new(npus))
                .transpose()
                .inspect_err(|e| warn!("per-application NPU use unavailable: {e:#}"))
                .ok()
                .flatten();
            let mut collector = Self {
                source,
                last: None,
                fresh: true,
                period: NpuPeriod::default(),
                processes: Vec::new(),
                warned: false,
            };
            collector.advance();
            collector.period.engines = collector.engines();
            collector
        }

        fn engines(&self) -> u32 {
            self.source.as_ref().map_or(1, |s| s.engines)
        }

        /// Reads the counters; what ran since the previous reading is added to
        /// the period and returned with the time it covers. `None` for the first
        /// reading, or when reading failed.
        fn advance(&mut self) -> Option<(Duration, Reading)> {
            let source = self.source.as_ref()?;
            let now = match source.read().context("reading the GPU counters") {
                Ok(now) => {
                    self.warned = false;
                    now
                }
                Err(e) => {
                    if !std::mem::replace(&mut self.warned, true) {
                        warn!("per-application NPU use: {e:#}");
                    }
                    return None;
                }
            };
            let at = Instant::now();
            let previous = self.last.replace((at, now));
            let (before_at, before) = previous?;
            let (_, now) = self.last.as_ref()?;
            let used = between(&before, now);
            let span = at - before_at;
            let npu = AppsNpu::of(
                instance_of_pid(&self.processes),
                &used,
                span,
                self.engines(),
            );
            self.period.add(&npu);
            Some((span, used))
        }

        /// Starts a fresh span when sampling was paused, so the next sample's
        /// rates cover its moment.
        pub fn prepare(&mut self) {
            if self.fresh {
                self.advance();
                self.fresh = false;
            }
        }

        /// NPU use since the previous reading (at least 200 ms), by process
        /// instance, resolved by `cpu`, the CPU sample of the same pass. `None`
        /// without an NPU.
        pub fn sample(&mut self, cpu: &AppsCpu) -> Option<AppsNpu> {
            self.source.as_ref()?;
            self.prepare();
            if let Some((at, _)) = &self.last {
                if let Some(left) = MIN_RATE_SPAN.checked_sub(at.elapsed()) {
                    std::thread::sleep(left);
                }
            }
            self.processes = instances(cpu);
            let (span, used) = self.advance()?;
            Some(AppsNpu::of(
                instance_of_pid(&self.processes),
                &used,
                span,
                self.engines(),
            ))
        }

        /// The running time over the period up to now, resolved by `span`, the CPU
        /// period (its processes include those that exited during it); `None`
        /// without an NPU.
        pub fn period(&mut self, span: &AppsCpu) -> Option<NpuPeriod> {
            self.source.as_ref()?;
            self.processes = instances(span);
            self.advance();
            Some(self.period.clone())
        }

        /// Starts the period afresh from now; `cpu` is the CPU sample taken for it.
        pub fn reset_period(&mut self, cpu: &AppsCpu) {
            self.processes = instances(cpu);
            self.advance();
            self.period = NpuPeriod {
                engines: self.engines(),
                ..NpuPeriod::default()
            };
        }

        /// Nothing is held between samples; the next sample's rates are measured
        /// afresh. The period goes on: the counters are running totals.
        pub fn pause(&mut self) {
            self.fresh = true;
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn counts_what_ran_between_readings() {
            let p = |ms, memory| NpuProcess {
                busy: Duration::from_millis(ms),
                memory,
            };
            let before: Reading = [(1, p(100, 10)), (2, p(500, 0))].into();
            let now: Reading = [(1, p(150, 20)), (2, p(30, 0)), (3, p(70, 5))].into();
            let used = between(&before, &now);
            assert_eq!(used[&1], p(50, 20));
            // Replaced (its total went down) or new: all of it.
            assert_eq!(used[&2], p(30, 0));
            assert_eq!(used[&3], p(70, 5));
        }

        /// Live: the processes' running times add up to the NPU's own total, read
        /// from the kernel's statistics. A process that ran meanwhile can make
        /// them differ by what it ran between the two reads.
        #[test]
        fn running_times_add_up_to_the_npus_total() {
            let npus = crate::npu::adapters();
            if npus.is_empty() {
                eprintln!("no NPU; skipped");
                return;
            }
            let source = Source::new(&npus).expect("PDH GPU counters");
            let by_pid = source.read().expect("reading");
            let processes: Duration = by_pid.values().map(|p| p.busy).sum();
            let total: Duration = npus
                .iter()
                .map(|n| crate::npu::running_total(n).expect("NPU statistics"))
                .sum();
            eprintln!("processes {processes:?}, NPU {total:?}");
            let diff = total.abs_diff(processes);
            assert!(
                diff < Duration::from_millis(500),
                "processes {processes:?} against the NPU's {total:?}"
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use rwpi_core::app_cpu::AppsCpu;
    use rwpi_core::npu::{AppsNpu, NpuInfo, NpuPeriod};

    pub struct AppNpuCollector;

    impl AppNpuCollector {
        pub fn new(_npus: &[NpuInfo]) -> Self {
            Self
        }

        pub fn prepare(&mut self) {}

        pub fn sample(&mut self, _cpu: &AppsCpu) -> Option<AppsNpu> {
            None
        }

        pub fn period(&mut self, _span: &AppsCpu) -> Option<NpuPeriod> {
            None
        }

        pub fn reset_period(&mut self, _cpu: &AppsCpu) {}

        pub fn pause(&mut self) {}
    }
}
