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

    use crate::model::app_cpu::AppsCpu;
    use crate::model::network::instance_of_pid;
    use crate::model::npu::{AppsNpu, NpuInfo, NpuPeriod, NpuProcess};
    use crate::model::process_map::ProcessId;
    use anyhow::Context;
    use tracing::warn;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};

    use crate::collectors::graphics::imp::{luid_instance, pid_of, ran_between};
    use crate::collectors::pdh::{self, read_array, read_raw_array};

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    /// The counters of one NPU.
    struct Counters {
        running: PDH_HCOUNTER,
        dedicated: PDH_HCOUNTER,
        shared: PDH_HCOUNTER,
    }

    /// A PID's running time (a running total, see `ran_between`) and NPU memory.
    #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
    struct Totals {
        ticks: i64,
        memory: u64,
    }

    /// [`Totals`] by PID.
    type Reading = HashMap<u32, Totals>;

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
                for (name, ticks) in read_raw_array(c.running)? {
                    if let Some(pid) = pid_of(&name) {
                        let t = &mut by_pid.entry(pid).or_default().ticks;
                        *t = t.wrapping_add(ticks);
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
    /// memory it holds now. A PID new since `before` ran all of its total since.
    fn between(before: &Reading, now: &Reading) -> HashMap<u32, NpuProcess> {
        now.iter()
            .map(|(&pid, n)| {
                let busy = ran_between(before.get(&pid).map_or(0, |b| b.ticks), n.ticks);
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
        /// Counts the use of `npus` (from [`crate::collectors::npu::adapters`]). The first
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

        pub(in crate::collectors) fn engines(&self) -> u32 {
            self.source.as_ref().map_or(1, |s| s.engines)
        }

        /// Read the PDH interval without updating "Since clear" or waiting for
        /// a minimum span. The history worker has its own sampling schedule.
        pub(in crate::collectors) fn read_interval(
            &mut self,
            new_pids: &[u32],
        ) -> Option<(Duration, HashMap<u32, NpuProcess>)> {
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
            let (before_at, mut before) = previous?;
            for pid in new_pids {
                before.remove(pid);
            }
            let (_, now) = self.last.as_ref()?;
            let used = between(&before, now);
            let span = at - before_at;
            Some((span, used))
        }

        /// Reads the counters; what ran since the previous reading is added to
        /// the period and returned with the time it covers. `None` for the first
        /// reading, or when reading failed.
        fn advance(&mut self) -> Option<(Duration, HashMap<u32, NpuProcess>)> {
            let (span, used) = self.read_interval(&[])?;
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
            // Totals in 100 ns ticks: 10,000 per millisecond.
            let t = |ms: i64, memory| Totals {
                ticks: ms * 10_000,
                memory,
            };
            let p = |ms, memory| NpuProcess {
                busy: Duration::from_millis(ms),
                memory,
            };
            let before: Reading = [(1, t(100, 10)), (2, t(500, 0)), (4, t(-900, 0))].into();
            let now: Reading = [
                (1, t(150, 20)),
                (2, t(30, 0)),
                (3, t(70, 5)),
                (4, t(-850, 0)),
            ]
            .into();
            let used = between(&before, &now);
            assert_eq!(used[&1], p(50, 20));
            // Gone down: nothing counted.
            assert_eq!(used[&2], p(0, 0));
            // New: all of its total.
            assert_eq!(used[&3], p(70, 5));
            // A negative total (a fixed offset): only the difference counts.
            assert_eq!(used[&4], p(50, 0));
        }

        /// Live: what the processes ran adds up to what the NPU ran, read
        /// from the kernel's statistics. A process that ran meanwhile can make
        /// them differ by what it ran between the two reads.
        #[test]
        fn running_times_add_up_to_the_npus_total() {
            let npus = crate::collectors::npu::adapters();
            if npus.is_empty() {
                eprintln!("no NPU; skipped");
                return;
            }
            let source = Source::new(&npus).expect("PDH GPU counters");
            let total = || {
                npus.iter().fold(0i64, |sum, n| {
                    sum.wrapping_add(
                        crate::collectors::npu::running_total(n).expect("NPU statistics"),
                    )
                })
            };
            // The totals themselves can differ: the NPU's includes processes that
            // have exited. What ran in between must agree.
            let (before, total_before) = (source.read().expect("reading"), total());
            std::thread::sleep(Duration::from_secs(1));
            let (now, total_now) = (source.read().expect("reading"), total());
            let npu = ran_between(total_before, total_now);
            let processes: Duration = between(&before, &now).values().map(|p| p.busy).sum();
            eprintln!("in 1 s, processes ran {processes:?}, the NPU {npu:?}");
            assert!(
                npu.abs_diff(processes) < Duration::from_millis(100),
                "processes ran {processes:?}, the NPU {npu:?}"
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::app_cpu::AppsCpu;
    use crate::model::npu::{AppsNpu, NpuInfo, NpuPeriod};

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
