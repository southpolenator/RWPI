//! GPU data model: graphics adapters, their engines' use, the GPU view's chart
//! history, and GPU use per process.
//!
//! A GPU has several engines of different kinds (3D, copy, video decode, …) that
//! run work at the same time, and the kernel counts how long each engine ran each
//! process. An engine's utilization is that running time as a share of the time;
//! the GPU's headline figure is its busiest engine, as Task Manager shows it, since
//! an average over unlike engines would mean little.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};
use crate::model::process_map::ProcessId;

/// What an engine does, from the driver's metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EngineKind {
    ThreeD,
    VideoDecode,
    VideoEncode,
    VideoProcessing,
    SceneAssembly,
    Copy,
    Overlay,
    Crypto,
    Other,
}

impl EngineKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ThreeD => "3D",
            Self::VideoDecode => "Video decode",
            Self::VideoEncode => "Video encode",
            Self::VideoProcessing => "Video processing",
            Self::SceneAssembly => "Scene assembly",
            Self::Copy => "Copy",
            Self::Overlay => "Overlay",
            Self::Crypto => "Crypto",
            Self::Other => "Other",
        }
    }
}

/// An engine of a GPU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineInfo {
    pub kind: EngineKind,
    /// The driver's name for an engine of kind "other" ("Compute", "Neural");
    /// empty when it gives none.
    pub driver_name: String,
}

/// Engines' display names: the kind or the driver's name, numbered where several
/// share one ("Copy 1", "Copy 2"), "Engine 8" for an unnamed one.
pub fn engine_names(engines: &[EngineInfo]) -> Vec<String> {
    engine_names_with(engines, |i, e| match e.kind {
        EngineKind::Other if e.driver_name.is_empty() => format!("Engine {i}"),
        EngineKind::Other => e.driver_name.clone(),
        kind => kind.label().to_string(),
    })
}

/// Number repeated names after translating them, preserving driver-provided names.
pub fn engine_names_with(
    engines: &[EngineInfo],
    base: impl Fn(usize, &EngineInfo) -> String,
) -> Vec<String> {
    let bases: Vec<String> = engines
        .iter()
        .enumerate()
        .map(|(i, e)| base(i, e))
        .collect();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    bases
        .iter()
        .map(|b| {
            let total = bases.iter().filter(|x| *x == b).count();
            if total == 1 {
                return b.clone();
            }
            let n = seen.entry(b.as_str()).or_insert(0);
            *n += 1;
            format!("{b} {n}")
        })
        .collect()
}

/// A GPU as Windows describes it; fixed until its driver restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GpuInfo {
    /// The adapter's LUID, which identifies it until its driver restarts.
    pub id: u64,
    pub name: String,
    /// Part of the processor package, sharing its RAM.
    pub integrated: bool,
    /// In node order: the order of PDH's `eng_<n>` and of [`GpuUse::engines`].
    pub engines: Vec<EngineInfo>,
    /// Its own memory: VRAM of a discrete card, memory set aside by the firmware
    /// for an integrated one (bytes).
    pub dedicated_memory: u64,
    /// System memory it may use (bytes).
    pub shared_memory: u64,
    pub driver_version: Option<String>,
}

impl GpuInfo {
    pub fn engine_names(&self) -> Vec<String> {
        engine_names(&self.engines)
    }
}

/// Sensor readings some drivers report (discrete cards, mostly); `None` where a
/// driver reports nothing.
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
pub struct GpuSensors {
    /// °C.
    pub temperature: Option<f32>,
    /// Driver-reported percentage of the power limit. Can briefly exceed 100 %.
    pub power: Option<f32>,
    /// Main fan speed. A known fan can report zero when stopped.
    pub fan_rpm: Option<u32>,
    /// Hz.
    pub memory_frequency: Option<u64>,
}

/// What a GPU did between two readings.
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
pub struct GpuUse {
    /// [`GpuInfo::id`].
    pub id: u64,
    /// Each engine's utilization, 0–100 %, in [`GpuInfo::engines`] order.
    pub engines: Vec<f32>,
    /// Memory resident in its own memory and in system RAM.
    pub dedicated: u64,
    pub shared: u64,
    pub sensors: GpuSensors,
}

impl GpuUse {
    /// The busiest engine's utilization: the GPU's headline figure.
    pub fn busiest(&self) -> f32 {
        self.engines.iter().copied().fold(0., f32::max)
    }

    /// The busiest engine and its utilization; `None` without engines.
    pub fn busiest_engine(&self) -> Option<(usize, f32)> {
        self.engines
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
    }
}

/// What the GPU view's charts and the toolbar's tab need, all cheap to read, so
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
pub struct GpuUsage {
    pub gpus: Vec<GpuUse>,
}

impl GpuUsage {
    /// The busiest GPU's busiest engine.
    pub fn busiest(&self) -> Option<f32> {
        self.gpus.iter().map(GpuUse::busiest).reduce(f32::max)
    }

    pub fn gpu(&self, id: u64) -> Option<&GpuUse> {
        self.gpus.iter().find(|g| g.id == id)
    }
}

/// GPU use at one moment: a point of the GPU view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct GpuUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: GpuUsage,
}

impl Timed for GpuUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type GpuHistory = History<GpuUsePoint>;

/// A temperature: "54 °C".
pub fn format_temperature(celsius: f32) -> String {
    format!("{celsius:.0} °C")
}

/// One engine of all GPUs, as per-process figures index them.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct EngineRef {
    /// Index into the GPUs listed.
    pub gpu: usize,
    /// Engine (node) index on that GPU.
    pub engine: usize,
}

/// A process's GPU use between two readings.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct GpuProcess {
    /// Running time per engine of all GPUs, in [`AppsGpu::engines`] order.
    pub busy: Vec<Duration>,
    /// GPU memory it holds at the reading. Windows counts memory shared between
    /// processes (window contents, for one) in each of them, so these overlap
    /// across processes and do not add up to what the GPU holds.
    pub dedicated: u64,
    pub shared: u64,
}

impl GpuProcess {
    pub fn add(&mut self, other: &GpuProcess) {
        if self.busy.len() < other.busy.len() {
            self.busy.resize(other.busy.len(), Duration::ZERO);
        }
        for (a, b) in self.busy.iter_mut().zip(&other.busy) {
            *a += *b;
        }
        self.dedicated += other.dedicated;
        self.shared += other.shared;
    }
}

/// The busiest engine of `busy` (running time per engine over `span`): its index
/// and share (0–1) of the time; `None` when nothing ran.
pub fn busiest(busy: &[Duration], span: Duration) -> Option<(usize, f64)> {
    let seconds = span.as_secs_f64();
    if seconds <= 0. {
        return None;
    }
    busy.iter()
        .enumerate()
        .filter(|(_, t)| !t.is_zero())
        .max_by_key(|(_, t)| **t)
        .map(|(i, t)| (i, (t.as_secs_f64() / seconds).min(1.)))
}

/// GPU use per process instance between two readings, from the kernel's running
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
pub struct AppsGpu {
    pub processes: HashMap<ProcessId, GpuProcess>,
    /// Time the figures cover.
    pub interval: Duration,
    /// Engines of all GPUs, in the order of [`GpuProcess::busy`].
    pub engines: Vec<EngineRef>,
    /// Use of PIDs not in the process list it was resolved with.
    pub unattributed: GpuProcess,
}

impl AppsGpu {
    /// Use by PID over `interval`, resolved by `instance` (see
    /// [`crate::model::network::instance_of_pid`]).
    pub fn of(
        instance: impl Fn(u32) -> Option<ProcessId>,
        by_pid: &HashMap<u32, GpuProcess>,
        interval: Duration,
        engines: Vec<EngineRef>,
    ) -> Self {
        let mut gpu = Self {
            interval,
            engines,
            ..Self::default()
        };
        for (&pid, use_) in by_pid {
            match instance(pid) {
                Some(id) => gpu.processes.entry(id).or_default().add(use_),
                None => gpu.unattributed.add(use_),
            }
        }
        gpu
    }

    /// The combined use of `processes`.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> GpuProcess {
        let mut sum = GpuProcess::default();
        for id in processes {
            if let Some(u) = self.processes.get(id) {
                sum.add(u);
            }
        }
        sum
    }

    /// The busiest engine of `use_` and its share (0–1) of the interval.
    pub fn busiest(&self, use_: &GpuProcess) -> Option<(usize, f64)> {
        busiest(&use_.busy, self.interval)
    }
}

/// GPU running time per engine added up per process instance over a period.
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
pub struct GpuPeriod {
    pub processes: HashMap<ProcessId, Vec<Duration>>,
    pub unattributed: Vec<Duration>,
    pub engines: Vec<EngineRef>,
}

fn add_times(to: &mut Vec<Duration>, from: &[Duration]) {
    if to.len() < from.len() {
        to.resize(from.len(), Duration::ZERO);
    }
    for (a, b) in to.iter_mut().zip(from) {
        *a += *b;
    }
}

impl GpuPeriod {
    /// Adds a reading's running time.
    pub fn add(&mut self, gpu: &AppsGpu) {
        self.engines.clone_from(&gpu.engines);
        add_times(&mut self.unattributed, &gpu.unattributed.busy);
        for (id, u) in &gpu.processes {
            add_times(self.processes.entry(*id).or_default(), &u.busy);
        }
    }

    /// Running time per engine of `processes` together.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> Vec<Duration> {
        let mut sum = Vec::new();
        for id in processes {
            if let Some(t) = self.processes.get(id) {
                add_times(&mut sum, t);
            }
        }
        sum
    }

    /// Running time per engine of every process.
    pub fn total(&self) -> Vec<Duration> {
        let mut sum = self.unattributed.clone();
        for t in self.processes.values() {
            add_times(&mut sum, t);
        }
        sum
    }
}

/// One GPU (or NPU) memory allocation, as the graphics kernel's event trace
/// replays it: its size, the process that made it and every process using it.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct GpuAllocation {
    /// The adapter's LUID; 0 when the trace did not name it.
    pub adapter: u64,
    pub size: u64,
    /// The process that created it.
    pub creator: u32,
    /// Every process with a reference to it, creator included; sorted, unique.
    pub users: Vec<u32>,
    /// In memory (rather than evicted) when the trace replayed it.
    pub resident: bool,
    /// Windows reported a pin in a dedicated segment at capture time.
    pub pinned_vram: bool,
    /// Occupies a dedicated segment and can only be used in such segments.
    /// Eviction is still possible. This can overlap with `pinned_vram`.
    pub vram_only: bool,
}

impl GpuAllocation {
    /// Charge allocations without a recorded user to the creator. Divide
    /// whole bytes, assigning the remainder to the first users.
    pub(crate) fn fair_shares(&self) -> impl Iterator<Item = (u32, u64)> + '_ {
        let users = if self.users.is_empty() {
            std::slice::from_ref(&self.creator)
        } else {
            &self.users
        };
        let n = users.len() as u64;
        users
            .iter()
            .enumerate()
            .map(move |(i, &pid)| (pid, self.size / n + u64::from((i as u64) < self.size % n)))
    }
}

/// A process's share of GPU memory, from [`split`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuMemoryShare {
    /// Each allocation it uses, divided by the number of processes using it: these
    /// add up, over processes, to what the adapters hold.
    pub fair: u64,
    /// Every allocation it uses in full, as Windows' per-process figures count it.
    pub full: u64,
    /// The allocations it created.
    pub owned: u64,
    /// Allocations no other process uses: freed if it ends.
    pub exclusive: u64,
}

impl GpuMemoryShare {
    pub fn add(&mut self, other: GpuMemoryShare) {
        self.fair += other.fair;
        self.full += other.full;
        self.owned += other.owned;
        self.exclusive += other.exclusive;
    }
}

/// Each process's share of the allocations `keep` accepts (an adapter, resident
/// ones), by PID. An allocation without users is charged to its creator.
pub fn split(
    allocations: &[GpuAllocation],
    keep: impl Fn(&GpuAllocation) -> bool,
) -> HashMap<u32, GpuMemoryShare> {
    let mut shares: HashMap<u32, GpuMemoryShare> = HashMap::new();
    for a in allocations.iter().filter(|a| keep(a)) {
        for (pid, fair) in a.fair_shares() {
            let share = shares.entry(pid).or_default();
            share.fair += fair;
            share.full += a.size;
            if a.users.len() <= 1 {
                share.exclusive += a.size;
            }
        }
        shares.entry(a.creator).or_default().owned += a.size;
    }
    shares
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_allocations_are_split_and_fair_shares_add_up() {
        let alloc = |size, creator, users: &[u32]| GpuAllocation {
            adapter: 1,
            size,
            creator,
            users: users.to_vec(),
            resident: true,
            ..Default::default()
        };
        let allocations = [
            alloc(100, 1, &[1]),
            // A window's contents: made by the application, used by the window
            // manager too.
            alloc(60, 1, &[1, 2]),
            // Three users, a size that does not divide evenly.
            alloc(10, 3, &[1, 2, 3]),
            // No user recorded: the creator's.
            alloc(5, 3, &[]),
        ];
        let shares = split(&allocations, |_| true);
        assert_eq!(
            shares[&1],
            GpuMemoryShare {
                fair: 100 + 30 + 4,
                full: 170,
                owned: 160,
                exclusive: 100,
            }
        );
        assert_eq!(shares[&2].fair, 30 + 3);
        assert_eq!(shares[&2].full, 70);
        assert_eq!(shares[&2].owned, 0);
        assert_eq!(shares[&3].exclusive, 5);
        let fair: u64 = shares.values().map(|s| s.fair).sum();
        let total: u64 = allocations.iter().map(|a| a.size).sum();
        assert_eq!(fair, total, "fair shares add up to what the adapter holds");
        // Only what `keep` accepts.
        assert_eq!(split(&allocations, |a| a.size > 50).len(), 2);
    }

    fn engine(kind: EngineKind, name: &str) -> EngineInfo {
        EngineInfo {
            kind,
            driver_name: name.into(),
        }
    }

    #[test]
    fn names_engines_by_kind_or_driver_name_numbering_repeats() {
        let names = engine_names(&[
            engine(EngineKind::ThreeD, ""),
            engine(EngineKind::Copy, ""),
            engine(EngineKind::Other, ""),
            engine(EngineKind::Other, "Compute"),
            engine(EngineKind::Copy, ""),
            engine(EngineKind::VideoDecode, ""),
        ]);
        assert_eq!(
            names,
            [
                "3D",
                "Copy 1",
                "Engine 2",
                "Compute",
                "Copy 2",
                "Video decode"
            ]
        );
    }

    #[test]
    fn the_busiest_engine_is_the_headline() {
        let gpu = GpuUse {
            id: 1,
            engines: vec![12., 70., 3.],
            ..GpuUse::default()
        };
        assert_eq!(gpu.busiest(), 70.);
        assert_eq!(gpu.busiest_engine(), Some((1, 70.)));
        let usage = GpuUsage {
            gpus: vec![
                gpu,
                GpuUse {
                    id: 2,
                    engines: vec![90.],
                    ..GpuUse::default()
                },
            ],
        };
        assert_eq!(usage.busiest(), Some(90.));
        assert_eq!(GpuUsage::default().busiest(), None);
        assert_eq!(GpuUse::default().busiest(), 0.);
    }

    #[test]
    fn use_is_resolved_by_process_and_added_up_per_engine() {
        let id = |pid| ProcessId {
            pid,
            create_time: 1,
        };
        let processes = [(id(7), true), (id(8), true)];
        let ms = Duration::from_millis;
        let process = |busy: Vec<Duration>, shared| GpuProcess {
            busy,
            dedicated: 0,
            shared,
        };
        let by_pid: HashMap<u32, GpuProcess> = [
            (7, process(vec![ms(500), ms(100)], 10)),
            (8, process(vec![ms(100), ms(300)], 20)),
            (999, process(vec![ms(10)], 0)),
        ]
        .into();
        let engines = vec![
            EngineRef { gpu: 0, engine: 0 },
            EngineRef { gpu: 0, engine: 1 },
        ];
        let gpu = AppsGpu::of(
            crate::model::network::instance_of_pid(&processes),
            &by_pid,
            Duration::from_secs(1),
            engines,
        );
        let both = gpu.sum(&[id(7), id(8)]);
        assert_eq!(both.busy, [ms(600), ms(400)]);
        assert_eq!(both.shared, 30);
        // The busiest engine of the two together, not the sum over engines.
        assert_eq!(gpu.busiest(&both), Some((0, 0.6)));
        assert_eq!(gpu.unattributed.busy, [ms(10)]);
        assert_eq!(busiest(&[], Duration::from_secs(1)), None);
        assert_eq!(busiest(&[Duration::ZERO], Duration::from_secs(1)), None);

        let mut period = GpuPeriod::default();
        period.add(&gpu);
        period.add(&gpu);
        assert_eq!(period.sum(&[id(8)]), [ms(200), ms(600)]);
        assert_eq!(period.total(), [ms(1220), ms(800)]);
    }
}
