//! NPU data model: neural processing units, their use, the NPU view's chart
//! history, and NPU use per process.
//!
//! Windows schedules NPU work like GPU work: an NPU is a compute-only display
//! adapter whose engines run one process's work at a time, and the kernel counts
//! how long each engine ran each process. Utilization is that running time as a
//! share of the time its engines had, averaged over the engines, so shares of
//! processes add up to the NPU's, as processor shares do.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};
use crate::model::process_map::ProcessId;

/// An NPU as Windows describes it; fixed until its driver restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NpuInfo {
    /// The adapter's LUID, which identifies it until its driver restarts.
    pub id: u64,
    pub name: String,
    /// Engines (scheduler nodes) that run work; at least 1.
    pub engines: u32,
    /// Memory of its own, if any (bytes).
    pub dedicated_memory: u64,
    /// System memory it may use (bytes).
    pub shared_memory: u64,
    /// Highest clock speed of its engines, if the driver reports it (Hz).
    pub max_frequency: Option<u64>,
    /// "32.0.100.3104"; `None` when the driver reports none.
    pub driver_version: Option<String>,
}

/// What an NPU did between two readings.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct NpuUse {
    /// [`NpuInfo::id`].
    pub id: u64,
    /// Share of the time its engines were busy, 0–100 %, averaged over them.
    pub utilization: f32,
    /// Current clock speed, if the driver reports it (Hz).
    pub frequency: Option<u64>,
    /// Memory resident for it, in its own memory and in shared system memory.
    pub dedicated: u64,
    pub shared: u64,
}

impl NpuUse {
    pub fn memory(&self) -> u64 {
        self.dedicated + self.shared
    }
}

/// What the NPU view's charts and the toolbar's tab need, all cheap to read, so
/// it is sampled even while the view is hidden.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct NpuUsage {
    pub npus: Vec<NpuUse>,
}

impl NpuUsage {
    /// The busiest NPU's utilization.
    pub fn busiest(&self) -> Option<f32> {
        self.npus.iter().map(|n| n.utilization).reduce(f32::max)
    }

    pub fn npu(&self, id: u64) -> Option<&NpuUse> {
        self.npus.iter().find(|n| n.id == id)
    }
}

/// Utilization in percent of engines that ran `busy` in total over `span`.
pub fn utilization(busy: Duration, span: Duration, engines: u32) -> f32 {
    let capacity = span.as_secs_f64() * f64::from(engines.max(1));
    if capacity <= 0. {
        return 0.;
    }
    (busy.as_secs_f64() / capacity * 100.).clamp(0., 100.) as f32
}

/// NPU use at one moment: a point of the NPU view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct NpuUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: NpuUsage,
}

impl Timed for NpuUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type NpuHistory = History<NpuUsePoint>;

/// The top of an NPU memory chart in bytes: a power of two at least `bytes` and
/// at least 256 MB, so the quarter lines fall on round binary amounts.
pub fn memory_scale(bytes: u64) -> u64 {
    const MIN: u64 = 256 << 20;
    bytes
        .max(MIN)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX)
}

/// A clock speed: "650 MHz", "1.95 GHz".
pub fn format_frequency(hz: u64) -> String {
    let mhz = hz as f64 / 1e6;
    if mhz < 1000. {
        format!("{mhz:.0} MHz")
    } else {
        format!("{:.2} GHz", mhz / 1000.)
    }
}

/// Time an NPU ran a process's work: "0 s", "<0.1 s", "2.4 s", "0:04:17".
pub fn format_busy(time: Duration) -> String {
    let s = time.as_secs_f64();
    if time.is_zero() {
        "0 s".into()
    } else if s < 0.05 {
        "<0.1 s".into()
    } else if s < 60. {
        format!("{s:.1} s")
    } else {
        crate::model::app_cpu::format_cpu_time(time)
    }
}

/// A process's NPU use between two readings.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct NpuProcess {
    /// Time NPU engines ran its work, over all engines of all NPUs.
    pub busy: Duration,
    /// NPU memory it holds (dedicated and shared), at the reading.
    pub memory: u64,
}

impl NpuProcess {
    pub fn add(&mut self, other: NpuProcess) {
        self.busy += other.busy;
        self.memory += other.memory;
    }
}

/// NPU use per process instance between two readings, from the kernel's running
/// time per process and engine; PIDs are resolved to instances as for network
/// traffic.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AppsNpu {
    pub processes: HashMap<ProcessId, NpuProcess>,
    /// Time the figures cover.
    pub interval: Duration,
    /// Engines of all NPUs: shares are of their time.
    pub engines: u32,
    /// Use of PIDs not in the process list it was resolved with.
    pub unattributed: NpuProcess,
}

impl AppsNpu {
    /// Use by PID over `interval`, resolved by `instance` (see
    /// [`crate::model::network::instance_of_pid`]).
    pub fn of(
        instance: impl Fn(u32) -> Option<ProcessId>,
        by_pid: &HashMap<u32, NpuProcess>,
        interval: Duration,
        engines: u32,
    ) -> Self {
        let mut npu = Self {
            interval,
            engines,
            ..Self::default()
        };
        for (&pid, &use_) in by_pid {
            match instance(pid) {
                Some(id) => npu.processes.entry(id).or_default().add(use_),
                None => npu.unattributed.add(use_),
            }
        }
        npu
    }

    /// The combined use of `processes`.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> NpuProcess {
        let mut sum = NpuProcess::default();
        for id in processes {
            if let Some(u) = self.processes.get(id) {
                sum.add(*u);
            }
        }
        sum
    }

    /// The use of every process.
    pub fn total(&self) -> NpuProcess {
        let mut total = self.unattributed;
        for u in self.processes.values() {
            total.add(*u);
        }
        total
    }

    /// `busy` as a share (0–1) of the time of all NPU engines over the interval.
    pub fn share(&self, busy: Duration) -> f64 {
        share(busy, self.interval, self.engines)
    }
}

/// `busy` as a share (0–1) of the time `engines` engines had over `span`.
pub fn share(busy: Duration, span: Duration, engines: u32) -> f64 {
    let capacity = span.as_secs_f64() * f64::from(engines.max(1));
    if capacity > 0. {
        busy.as_secs_f64() / capacity
    } else {
        0.
    }
}

/// NPU running time added up per process instance over a period.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct NpuPeriod {
    pub processes: HashMap<ProcessId, Duration>,
    pub unattributed: Duration,
    /// Engines of all NPUs.
    pub engines: u32,
}

impl NpuPeriod {
    /// Adds a reading's running time.
    pub fn add(&mut self, npu: &AppsNpu) {
        self.engines = npu.engines;
        self.unattributed += npu.unattributed.busy;
        for (id, u) in &npu.processes {
            *self.processes.entry(*id).or_default() += u.busy;
        }
    }

    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> Duration {
        processes
            .into_iter()
            .filter_map(|id| self.processes.get(id))
            .sum()
    }

    pub fn total(&self) -> Duration {
        self.unattributed + self.processes.values().sum::<Duration>()
    }

    /// `busy` as an average share (0–1) of all NPU engines' time over `span`.
    pub fn share(&self, busy: Duration, span: Duration) -> f64 {
        share(busy, span, self.engines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utilization_is_averaged_over_engines_and_capped() {
        let s = Duration::from_secs;
        assert_eq!(utilization(Duration::from_millis(500), s(1), 1), 50.);
        assert_eq!(utilization(s(1), s(1), 2), 50.);
        assert_eq!(utilization(s(3), s(1), 1), 100.);
        assert_eq!(utilization(s(1), Duration::ZERO, 1), 0.);
        // No engines reported: counted as one.
        assert_eq!(utilization(Duration::from_millis(250), s(1), 0), 25.);
    }

    #[test]
    fn busiest_npu() {
        let usage = NpuUsage {
            npus: vec![
                NpuUse {
                    id: 1,
                    utilization: 12.,
                    ..NpuUse::default()
                },
                NpuUse {
                    id: 2,
                    utilization: 40.,
                    ..NpuUse::default()
                },
            ],
        };
        assert_eq!(usage.busiest(), Some(40.));
        assert_eq!(usage.npu(1).map(|n| n.utilization), Some(12.));
        assert_eq!(NpuUsage::default().busiest(), None);
    }

    #[test]
    fn memory_scale_is_a_power_of_two_of_at_least_256_mb() {
        const MB: u64 = 1 << 20;
        assert_eq!(memory_scale(0), 256 * MB);
        assert_eq!(memory_scale(256 * MB + 1), 512 * MB);
        assert_eq!(memory_scale(2_236_006_400), 4096 * MB);
        assert_eq!(memory_scale(u64::MAX), u64::MAX);
    }

    #[test]
    fn formats_frequencies_and_busy_time() {
        assert_eq!(format_frequency(650_000_000), "650 MHz");
        assert_eq!(format_frequency(1_950_000_000), "1.95 GHz");
        assert_eq!(format_busy(Duration::ZERO), "0 s");
        assert_eq!(format_busy(Duration::from_millis(20)), "<0.1 s");
        assert_eq!(format_busy(Duration::from_millis(2440)), "2.4 s");
        assert_eq!(format_busy(Duration::from_secs(257)), "0:04:17");
    }

    #[test]
    fn use_is_resolved_by_process_and_added_up_over_a_period() {
        let id = |pid| ProcessId {
            pid,
            create_time: 1,
        };
        let processes = [(id(7), true), (id(8), true)];
        let ms = Duration::from_millis;
        let by_pid: HashMap<u32, NpuProcess> = [
            (
                7,
                NpuProcess {
                    busy: ms(500),
                    memory: 100,
                },
            ),
            (
                8,
                NpuProcess {
                    busy: ms(100),
                    memory: 50,
                },
            ),
            (
                999,
                NpuProcess {
                    busy: ms(10),
                    memory: 0,
                },
            ),
        ]
        .into();
        let npu = AppsNpu::of(
            crate::model::network::instance_of_pid(&processes),
            &by_pid,
            Duration::from_secs(2),
            1,
        );
        assert_eq!(npu.processes[&id(7)].busy, ms(500));
        assert_eq!(npu.unattributed.busy, ms(10));
        let both = npu.sum(&[id(7), id(8)]);
        assert_eq!((both.busy, both.memory), (ms(600), 150));
        assert_eq!(npu.share(ms(500)), 0.25);
        assert_eq!(npu.total().busy, ms(610));

        let mut period = NpuPeriod::default();
        period.add(&npu);
        period.add(&npu);
        assert_eq!(period.sum(&[id(8)]), ms(200));
        assert_eq!(period.total(), ms(1220));
        assert_eq!(period.share(ms(1000), Duration::from_secs(4)), 0.25);
    }
}
