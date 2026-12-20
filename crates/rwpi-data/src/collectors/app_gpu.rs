//! GPU use per process, unelevated: how long each GPU engine ran each process's
//! work, and the GPU memory it holds, from PDH's `GPU Engine(*)\Running Time` and
//! `GPU Process Memory(*)` counters, narrowed to the GPUs' adapters. Windows keeps
//! them for every process that has a GPU open, named
//! "pid_<pid>_luid_…_phys_0_eng_<n>_engtype_…".
//!
//! Running time is a running total per process and engine, as processor time is,
//! so the period ("since clear") is the difference between readings and needs
//! nothing running in between. GPU memory per process overlaps across processes
//! (shared surfaces count in each that opened them), so it is shown, not added up.

#[cfg(windows)]
pub use imp::AppGpuCollector;
#[cfg(not(windows))]
pub use stub::AppGpuCollector;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use crate::model::app_cpu::AppsCpu;
    use crate::model::gpu::{AppsGpu, EngineRef, GpuInfo, GpuPeriod, GpuProcess};
    use crate::model::network::instance_of_pid;
    use crate::model::process_map::ProcessId;
    use anyhow::Context;
    use tracing::warn;
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};

    use crate::collectors::graphics::imp::{luid_instance, pid_of, ran_between};
    use crate::collectors::pdh::{self, read_array, read_raw_array};

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);

    /// The engine (node) index in a GPU engine instance name ("…_eng_13_engtype_…").
    fn engine_of(instance: &str) -> Option<usize> {
        let (_, rest) = instance.split_once("_eng_")?;
        rest.split('_').next()?.parse().ok()
    }

    /// The counters of one GPU, and where its engines start among all GPUs'.
    struct Counters {
        running: PDH_HCOUNTER,
        dedicated: PDH_HCOUNTER,
        shared: PDH_HCOUNTER,
        first_engine: usize,
        engines: usize,
    }

    /// A PID's running time per engine (running totals, see `ran_between`) and
    /// GPU memory.
    #[derive(Debug, Clone, Default, PartialEq, Eq)]
    struct Totals {
        ticks: Vec<i64>,
        dedicated: u64,
        shared: u64,
    }

    /// [`Totals`] by PID.
    type Reading = HashMap<u32, Totals>;

    struct Source {
        query: pdh::Query,
        counters: Vec<Counters>,
        engines: Vec<EngineRef>,
    }

    impl Source {
        fn new(gpus: &[GpuInfo]) -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let add = |object: &str, counter: &str, gpu: &GpuInfo| {
                let path =
                    HSTRING::from(format!(r"\{object}(*{}*)\{counter}", luid_instance(gpu.id)));
                query.add(PCWSTR(path.as_ptr()))
            };
            let mut engines = Vec::new();
            let mut counters = Vec::new();
            for (g, gpu) in gpus.iter().enumerate() {
                counters.push(Counters {
                    running: add("GPU Engine", "Running Time", gpu)?,
                    dedicated: add("GPU Process Memory", "Dedicated Usage", gpu)?,
                    shared: add("GPU Process Memory", "Shared Usage", gpu)?,
                    first_engine: engines.len(),
                    engines: gpu.engines.len(),
                });
                engines.extend((0..gpu.engines.len()).map(|engine| EngineRef { gpu: g, engine }));
            }
            Ok(Self {
                query,
                counters,
                engines,
            })
        }

        fn read(&self) -> anyhow::Result<Reading> {
            self.query.collect()?;
            let total = self.engines.len();
            let mut by_pid = Reading::new();
            let entry = |by_pid: &mut Reading, pid| {
                let p: &mut Totals = by_pid.entry(pid).or_default();
                p.ticks.resize(total, 0);
            };
            for c in &self.counters {
                for (name, ticks) in read_raw_array(c.running)? {
                    let (Some(pid), Some(engine)) = (pid_of(&name), engine_of(&name)) else {
                        continue;
                    };
                    if engine >= c.engines {
                        continue;
                    }
                    entry(&mut by_pid, pid);
                    let t = &mut by_pid.get_mut(&pid).expect("just added").ticks
                        [c.first_engine + engine];
                    *t = t.wrapping_add(ticks);
                }
                for (counter, dedicated) in [(c.dedicated, true), (c.shared, false)] {
                    for (name, bytes) in read_array(counter, PDH_FMT(0))? {
                        let Some(pid) = pid_of(&name) else { continue };
                        entry(&mut by_pid, pid);
                        let p = by_pid.get_mut(&pid).expect("just added");
                        let bytes = bytes.max(0.) as u64;
                        if dedicated {
                            p.dedicated += bytes;
                        } else {
                            p.shared += bytes;
                        }
                    }
                }
            }
            Ok(by_pid)
        }
    }

    /// What each PID ran on each engine between `before` and `now` (running
    /// totals), and the memory it holds now. A PID new since `before` ran all of
    /// its totals since.
    fn between(before: &Reading, now: &Reading) -> HashMap<u32, GpuProcess> {
        now.iter()
            .map(|(&pid, n)| {
                let before = before.get(&pid);
                let busy = n
                    .ticks
                    .iter()
                    .enumerate()
                    .map(|(i, &now)| {
                        let then = before.and_then(|b| b.ticks.get(i)).copied().unwrap_or(0);
                        ran_between(then, now)
                    })
                    .collect();
                (
                    pid,
                    GpuProcess {
                        busy,
                        dedicated: n.dedicated,
                        shared: n.shared,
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

    pub struct AppGpuCollector {
        /// `None` without a GPU, or when the counters could not be opened.
        source: Option<Source>,
        /// The latest reading, and when.
        last: Option<(Instant, Reading)>,
        /// Sampling was paused: the next sample measures afresh.
        fresh: bool,
        period: GpuPeriod,
        /// The latest process instances seen, to resolve PIDs when reading
        /// without a new process list.
        processes: Vec<(ProcessId, bool)>,
        /// A failed reading was logged; not again until one succeeds.
        warned: bool,
    }

    impl AppGpuCollector {
        /// Counts the use of `gpus` (from [`crate::collectors::gpu::adapters`]). The first
        /// reading, now, starts the period.
        pub fn new(gpus: &[GpuInfo]) -> Self {
            let source = (!gpus.is_empty())
                .then(|| Source::new(gpus))
                .transpose()
                .inspect_err(|e| warn!("per-application GPU use unavailable: {e:#}"))
                .ok()
                .flatten();
            let mut collector = Self {
                source,
                last: None,
                fresh: true,
                period: GpuPeriod::default(),
                processes: Vec::new(),
                warned: false,
            };
            collector.advance();
            collector.period.engines = collector.engines();
            collector
        }

        fn engines(&self) -> Vec<EngineRef> {
            self.source
                .as_ref()
                .map(|s| s.engines.clone())
                .unwrap_or_default()
        }

        /// Read the PDH interval without updating "Since clear" or waiting for
        /// a minimum span. The history worker has its own sampling schedule.
        pub(in crate::collectors) fn read_interval(
            &mut self,
            new_pids: &[u32],
        ) -> Option<(Duration, HashMap<u32, GpuProcess>)> {
            let source = self.source.as_ref()?;
            let now = match source.read().context("reading the GPU counters") {
                Ok(now) => {
                    self.warned = false;
                    now
                }
                Err(e) => {
                    if !std::mem::replace(&mut self.warned, true) {
                        warn!("per-application GPU use: {e:#}");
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
        fn advance(&mut self) -> Option<(Duration, HashMap<u32, GpuProcess>)> {
            let (span, used) = self.read_interval(&[])?;
            let gpu = AppsGpu::of(
                instance_of_pid(&self.processes),
                &used,
                span,
                self.engines(),
            );
            self.period.add(&gpu);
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

        /// GPU use since the previous reading (at least 200 ms), by process
        /// instance, resolved by `cpu`, the CPU sample of the same pass. `None`
        /// without a GPU.
        pub fn sample(&mut self, cpu: &AppsCpu) -> Option<AppsGpu> {
            self.source.as_ref()?;
            self.prepare();
            if let Some((at, _)) = &self.last {
                if let Some(left) = MIN_RATE_SPAN.checked_sub(at.elapsed()) {
                    std::thread::sleep(left);
                }
            }
            self.processes = instances(cpu);
            let (span, used) = self.advance()?;
            Some(AppsGpu::of(
                instance_of_pid(&self.processes),
                &used,
                span,
                self.engines(),
            ))
        }

        /// The running time over the period up to now, resolved by `span`, the CPU
        /// period (its processes include those that exited during it); `None`
        /// without a GPU.
        pub fn period(&mut self, span: &AppsCpu) -> Option<GpuPeriod> {
            self.source.as_ref()?;
            self.processes = instances(span);
            self.advance();
            Some(self.period.clone())
        }

        /// Starts the period afresh from now; `cpu` is the CPU sample taken for it.
        pub fn reset_period(&mut self, cpu: &AppsCpu) {
            self.processes = instances(cpu);
            self.advance();
            self.period = GpuPeriod {
                engines: self.engines(),
                ..GpuPeriod::default()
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
        fn parses_engines_from_instance_names() {
            assert_eq!(
                engine_of("pid_1192_luid_0x00000000_0x00043D67_phys_0_eng_13_engtype_Neural"),
                Some(13)
            );
            assert_eq!(
                engine_of("pid_1192_luid_0x00000000_0x00043D67_phys_0_eng_4_engtype_"),
                Some(4)
            );
            assert_eq!(engine_of("pid_4_luid_0x00000000_0x00043D67_phys_0"), None);
        }

        #[test]
        fn counts_what_ran_on_each_engine_between_readings() {
            let ms = Duration::from_millis;
            // Totals in 100 ns ticks: 10,000 per millisecond.
            let t = |ms: [i64; 2], shared| Totals {
                ticks: ms.iter().map(|m| m * 10_000).collect(),
                dedicated: 0,
                shared,
            };
            let p = |busy: Vec<Duration>, shared| GpuProcess {
                busy,
                dedicated: 0,
                shared,
            };
            let before: Reading = [(1, t([100, 10], 5)), (2, t([500, 0], 0))].into();
            let now: Reading = [
                (1, t([150, 40], 7)),
                (2, t([30, 5], 0)),
                (3, t([70, 0], 1)),
                // A negative total (a fixed offset), as the window manager's 3D
                // engine has: only differences count.
                (4, t([-850, 0], 0)),
            ]
            .into();
            let before: Reading = before.into_iter().chain([(4, t([-900, 0], 0))]).collect();
            let used = between(&before, &now);
            assert_eq!(used[&1], p(vec![ms(50), ms(30)], 7));
            // Gone down: nothing counted on that engine.
            assert_eq!(used[&2], p(vec![ms(0), ms(5)], 0));
            // New: all of its totals.
            assert_eq!(used[&3], p(vec![ms(70), ms(0)], 1));
            assert_eq!(used[&4], p(vec![ms(50), ms(0)], 0));
        }

        /// Live: per engine, the processes' running times add up to the engine's
        /// own total (a process that ran meanwhile can make them differ by what
        /// it ran between the two reads).
        #[test]
        fn running_times_add_up_to_each_engines_total() {
            let gpus = crate::collectors::gpu::adapters();
            if gpus.is_empty() {
                eprintln!("no GPU; skipped");
                return;
            }
            let source = Source::new(&gpus).expect("PDH GPU counters");
            let engines = || -> Vec<i64> {
                gpus.iter()
                    .flat_map(|gpu| {
                        crate::collectors::gpu::running_totals(gpu).expect("GPU statistics")
                    })
                    .collect()
            };
            // The totals themselves differ: the engines' include processes that
            // have exited. What ran in between must agree.
            let (before, engines_before) = (source.read().expect("reading"), engines());
            std::thread::sleep(Duration::from_secs(1));
            let (now, engines_now) = (source.read().expect("reading"), engines());
            let used = between(&before, &now);
            for (i, (&a, &b)) in engines_before.iter().zip(&engines_now).enumerate() {
                let engine = ran_between(a, b);
                let processes: Duration = used.values().filter_map(|p| p.busy.get(i)).sum();
                assert!(
                    engine.abs_diff(processes) < Duration::from_millis(100),
                    "engine {i}: processes ran {processes:?}, the engine {engine:?}"
                );
            }
            eprintln!(
                "{} engines, {} processes using a GPU",
                engines_now.len(),
                now.len()
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::app_cpu::AppsCpu;
    use crate::model::gpu::{AppsGpu, GpuInfo, GpuPeriod};

    pub struct AppGpuCollector;

    impl AppGpuCollector {
        pub fn new(_gpus: &[GpuInfo]) -> Self {
            Self
        }

        pub fn prepare(&mut self) {}

        pub fn sample(&mut self, _cpu: &AppsCpu) -> Option<AppsGpu> {
            None
        }

        pub fn period(&mut self, _span: &AppsCpu) -> Option<GpuPeriod> {
            None
        }

        pub fn reset_period(&mut self, _cpu: &AppsCpu) {}

        pub fn pause(&mut self) {}
    }
}
