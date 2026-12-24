//! Processor data model: topology and caches, utilization and speed samples.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};

/// A logical processor as Windows numbers it: processor group and number within
/// the group (a group holds up to 64).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ProcessorId {
    pub group: u16,
    pub number: u8,
}

/// A physical core and the logical processors (hardware threads) it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Core {
    /// Higher is faster; all cores have the same class unless the CPU is hybrid.
    pub efficiency_class: u8,
    pub logical: Vec<ProcessorId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CacheKind {
    Instruction,
    Data,
    Unified,
    Trace,
}

impl CacheKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Instruction => "instruction",
            Self::Data => "data",
            Self::Unified => "",
            Self::Trace => "trace",
        }
    }
}

/// One cache, shared by the logical processors it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub level: u8,
    pub kind: CacheKind,
    /// Bytes per cache line, or zero if Windows did not report it.
    pub line_size: u16,
    pub size: u64,
    pub logical: Vec<ProcessorId>,
}

/// A physical processor (package, socket).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Socket {
    /// Brand string, e.g. "Intel(R) Core(TM) Ultra 7 268V".
    pub name: Option<String>,
    pub logical: Vec<ProcessorId>,
}

/// What does not change while Windows runs: the processors' names and layout.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuInfo {
    pub sockets: Vec<Socket>,
    /// The logical processors of each NUMA node.
    pub numa_nodes: Vec<Vec<ProcessorId>>,
    pub cores: Vec<Core>,
    pub caches: Vec<Cache>,
    /// Highest speed the processor is rated for (turbo), when it reports it.
    pub max_mhz: Option<f64>,
}

/// The caches of one level and kind, e.g. all L2 caches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheGroup {
    pub level: u8,
    pub kind: CacheKind,
    pub total: u64,
    /// How many caches there are of each size, largest size first.
    pub sizes: Vec<(usize, u64)>,
}

impl CacheGroup {
    /// "L1 data", "L2".
    pub fn name(&self) -> String {
        match self.kind.label() {
            "" => format!("L{}", self.level),
            kind => format!("L{} {kind}", self.level),
        }
    }
}

/// A class of cores on a hybrid CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreClass {
    pub efficiency_class: u8,
    pub cores: usize,
    pub label: &'static str,
    /// "Performance", "Efficient": tags the cores of this class in per-processor
    /// lists.
    pub tag: &'static str,
}

impl CpuInfo {
    pub fn logical_processors(&self) -> usize {
        self.cores.iter().map(|c| c.logical.len()).sum()
    }

    /// Some cores run more than one logical processor (Hyper-Threading, SMT).
    pub fn has_smt(&self) -> bool {
        self.cores.iter().any(|c| c.logical.len() > 1)
    }

    /// The core classes, fastest first, if there is more than one; empty otherwise.
    pub fn core_classes(&self) -> Vec<CoreClass> {
        let mut counts: BTreeMap<u8, usize> = BTreeMap::new();
        for core in &self.cores {
            *counts.entry(core.efficiency_class).or_default() += 1;
        }
        if counts.len() < 2 {
            return Vec::new();
        }
        let last = counts.len() - 1;
        counts
            .into_iter()
            .rev()
            .enumerate()
            .map(|(i, (efficiency_class, cores))| {
                let (label, tag) = match i {
                    0 => ("performance", "Performance"),
                    i if i == last => ("efficient", "Efficient"),
                    _ => ("mid", "Mid"),
                };
                CoreClass {
                    efficiency_class,
                    cores,
                    label,
                    tag,
                }
            })
            .collect()
    }

    /// The core running `id`, and its position in `cores`.
    pub fn core_of(&self, id: ProcessorId) -> Option<(usize, &Core)> {
        self.cores
            .iter()
            .enumerate()
            .find(|(_, c)| c.logical.contains(&id))
    }

    /// The name of the first socket that has one.
    pub fn name(&self) -> Option<&str> {
        self.sockets.iter().find_map(|s| s.name.as_deref())
    }

    /// The socket holding `id`, by position in `sockets`.
    pub fn socket_of(&self, id: ProcessorId) -> Option<usize> {
        self.sockets.iter().position(|s| s.logical.contains(&id))
    }

    /// Each socket's part of the layout: its cores, caches and NUMA nodes, with
    /// only that socket in `sockets`. One part, the whole layout, unless there are
    /// several sockets.
    pub fn by_socket(&self) -> Vec<CpuInfo> {
        if self.sockets.len() < 2 {
            return vec![self.clone()];
        }
        self.sockets
            .iter()
            .map(|socket| {
                let within = |logical: &[ProcessorId]| {
                    logical
                        .first()
                        .is_some_and(|id| socket.logical.contains(id))
                };
                CpuInfo {
                    sockets: vec![socket.clone()],
                    numa_nodes: self
                        .numa_nodes
                        .iter()
                        .filter(|n| within(n))
                        .cloned()
                        .collect(),
                    cores: self
                        .cores
                        .iter()
                        .filter(|c| within(&c.logical))
                        .cloned()
                        .collect(),
                    caches: self
                        .caches
                        .iter()
                        .filter(|c| within(&c.logical))
                        .cloned()
                        .collect(),
                    max_mhz: self.max_mhz,
                }
            })
            .collect()
    }

    /// Misses are summed across processors. Only convert them to bytes when
    /// every processor's outermost data or unified cache has the same line size.
    pub fn last_level_line_size(&self) -> Option<u16> {
        let mut sizes = self.cores.iter().flat_map(|core| &core.logical).map(|id| {
            self.caches
                .iter()
                .filter(|cache| {
                    matches!(cache.kind, CacheKind::Data | CacheKind::Unified)
                        && cache.level > 0
                        && cache.logical.contains(id)
                })
                .max_by_key(|cache| cache.level)
                .map(|cache| cache.line_size)
        });
        let bytes = sizes.next()??;
        (bytes >= 8 && bytes.is_power_of_two() && sizes.all(|size| size == Some(bytes)))
            .then_some(bytes)
    }

    /// Caches grouped by level and kind, L1 first, instruction before data.
    pub fn cache_groups(&self) -> Vec<CacheGroup> {
        let mut groups: BTreeMap<(u8, CacheKind), BTreeMap<u64, usize>> = BTreeMap::new();
        for cache in &self.caches {
            *groups
                .entry((cache.level, cache.kind))
                .or_default()
                .entry(cache.size)
                .or_default() += 1;
        }
        groups
            .into_iter()
            .map(|((level, kind), sizes)| CacheGroup {
                level,
                kind,
                total: sizes.iter().map(|(&size, &n)| size * n as u64).sum(),
                sizes: sizes.into_iter().rev().map(|(size, n)| (n, size)).collect(),
            })
            .collect()
    }
}

/// The highest speed the processors run at: as rated, or, when the processor
/// does not report that, the highest seen since RWPI started.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaxSpeed {
    Rated(f64),
    Seen(f64),
}

impl MaxSpeed {
    pub fn new(rated: Option<f64>, seen: Option<f64>) -> Option<Self> {
        let positive = |mhz: Option<f64>| mhz.filter(|m| *m > 0.);
        match (positive(rated), positive(seen)) {
            (Some(rated), _) => Some(Self::Rated(rated)),
            (None, Some(seen)) => Some(Self::Seen(seen)),
            (None, None) => None,
        }
    }

    pub fn mhz(self) -> f64 {
        match self {
            Self::Rated(mhz) | Self::Seen(mhz) => mhz,
        }
    }
}

/// The speed at the top of a chart: the maximum, or a higher base or seen speed
/// (a processor can exceed its rating a little); `None` when none is known.
pub fn speed_scale(base: Option<f64>, max: Option<MaxSpeed>, seen: Option<f64>) -> Option<f64> {
    [base, max.map(MaxSpeed::mhz), seen]
        .into_iter()
        .flatten()
        .filter(|mhz| *mhz > 0.)
        .reduce(f64::max)
}

/// How busy a processor was since the previous sample, in percent of its time.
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
pub struct Load {
    pub usage: f32,
    /// The part of `usage` spent in the kernel (drivers, system calls, interrupts).
    pub kernel: f32,
}

impl Load {
    /// Clamped to 0–100 %, with the kernel part within the total.
    pub fn new(usage: f64, kernel: f64) -> Self {
        let usage = usage.clamp(0., 100.) as f32;
        Self {
            usage,
            kernel: (kernel.max(0.) as f32).min(usage),
        }
    }

    pub fn user(&self) -> f32 {
        self.usage - self.kernel
    }
}

#[derive(
    Debug,
    Clone,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ProcessorSample {
    pub id: ProcessorId,
    pub load: Load,
    /// Current clock speed; `None` when Windows does not report it.
    pub mhz: Option<f64>,
}

/// One sample of the processors and the system's activity.
#[derive(
    Debug,
    Clone,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct CpuSample {
    pub total: Load,
    /// Every logical processor, ordered by [`ProcessorId`].
    pub processors: Vec<ProcessorSample>,
    /// Average current clock speed.
    pub mhz: Option<f64>,
    /// Nominal clock speed ("base speed").
    pub base_mhz: Option<f64>,
    pub processes: u32,
    pub threads: u32,
    pub handles: u32,
    /// Time since Windows started, including time asleep.
    pub uptime: Duration,
}

/// What the CPU view's charts need, all cheap to read (no process counts), so it
/// is sampled even while the view is hidden.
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
pub struct CpuUsage {
    pub total: Load,
    /// In the order of [`CpuSample::processors`].
    pub processors: Vec<ProcessorUse>,
    /// Average current clock speed.
    pub mhz: Option<f64>,
    /// Speed of the fastest logical processor.
    pub fastest_mhz: Option<f64>,
}

impl From<&CpuSample> for CpuUsage {
    fn from(sample: &CpuSample) -> Self {
        Self {
            total: sample.total,
            processors: sample.processors.iter().map(ProcessorUse::from).collect(),
            mhz: sample.mhz,
            fastest_mhz: fastest_mhz(&sample.processors),
        }
    }
}

/// A logical processor's load and speed in a chart point; the speed in `f32` to
/// keep the hour of history small.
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
pub struct ProcessorUse {
    pub load: Load,
    pub mhz: Option<f32>,
}

impl From<&ProcessorSample> for ProcessorUse {
    fn from(p: &ProcessorSample) -> Self {
        Self {
            load: p.load,
            mhz: p.mhz.map(|mhz| mhz as f32),
        }
    }
}

/// Speed of the fastest of `processors`.
pub fn fastest_mhz(processors: &[ProcessorSample]) -> Option<f64> {
    processors.iter().filter_map(|p| p.mhz).reduce(f64::max)
}

/// Processor use at one moment: a point of the CPU view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub total: Load,
    /// In the order of [`CpuSample::processors`].
    pub processors: Vec<ProcessorUse>,
    /// Average clock speed.
    pub mhz: Option<f64>,
}

impl CpuUsePoint {
    pub fn new(usage: CpuUsage, at: Instant, interval: Duration) -> Self {
        Self {
            at,
            interval,
            total: usage.total,
            processors: usage.processors,
            mhz: usage.mhz,
        }
    }
}

impl Timed for CpuUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type CpuHistory = History<CpuUsePoint>;

/// "2.21 GHz", "800 MHz".
pub fn format_mhz(mhz: f64) -> String {
    if mhz >= 1000. {
        format!("{:.2} GHz", mhz / 1000.)
    } else {
        format!("{mhz:.0} MHz")
    }
}

/// "3 d 04:12:55", or "04:12:55" under a day.
pub fn format_uptime(uptime: Duration) -> String {
    let s = uptime.as_secs();
    let clock = format!("{:02}:{:02}:{:02}", s / 3600 % 24, s / 60 % 60, s % 60);
    match s / 86_400 {
        0 => clock,
        days => format!("{days} d {clock}"),
    }
}

/// "1,234,567".
pub fn format_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;

    fn id(number: u8) -> ProcessorId {
        ProcessorId { group: 0, number }
    }

    fn ids(numbers: &[u8]) -> Vec<ProcessorId> {
        numbers.iter().map(|&n| id(n)).collect()
    }

    fn core(efficiency_class: u8, logical: &[u8]) -> Core {
        Core {
            efficiency_class,
            logical: ids(logical),
        }
    }

    fn cache(level: u8, kind: CacheKind, size: u64, logical: &[u8]) -> Cache {
        Cache {
            level,
            kind,
            line_size: 64,
            size,
            logical: ids(logical),
        }
    }

    #[test]
    fn line_size_uses_the_last_data_cache_of_each_processor() {
        assert_eq!(CpuInfo::default().last_level_line_size(), None);
        let mut info = hybrid();
        info.caches[0].line_size = 32;
        let last = info.caches.last_mut().unwrap();
        last.line_size = 128;
        assert_eq!(info.last_level_line_size(), Some(128));
        info.caches.last_mut().unwrap().logical = ids(&[0, 1]);
        assert_eq!(info.last_level_line_size(), None);
        info.caches.pop();
        assert_eq!(info.last_level_line_size(), Some(64));
        for invalid in [0, 3, 96] {
            info.caches.last_mut().unwrap().line_size = invalid;
            assert_eq!(info.last_level_line_size(), None);
        }
        info.caches.clear();
        assert_eq!(info.last_level_line_size(), None);
    }

    /// 2 P-cores with two threads each and 4 E-cores; an L2 per P-core and one
    /// shared by the E-cores.
    fn hybrid() -> CpuInfo {
        let all = [0, 1, 2, 3, 4, 5, 6, 7];
        CpuInfo {
            sockets: vec![Socket {
                name: Some("Test CPU".into()),
                logical: ids(&all),
            }],
            numa_nodes: vec![ids(&all)],
            max_mhz: None,
            cores: vec![
                core(1, &[0, 1]),
                core(1, &[2, 3]),
                core(0, &[4]),
                core(0, &[5]),
                core(0, &[6]),
                core(0, &[7]),
            ],
            caches: vec![
                cache(1, CacheKind::Data, 48 * KB, &[0, 1]),
                cache(1, CacheKind::Instruction, 64 * KB, &[0, 1]),
                cache(2, CacheKind::Unified, 2560 * KB, &[0, 1]),
                cache(1, CacheKind::Data, 48 * KB, &[2, 3]),
                cache(1, CacheKind::Instruction, 64 * KB, &[2, 3]),
                cache(2, CacheKind::Unified, 2560 * KB, &[2, 3]),
                cache(2, CacheKind::Unified, 4096 * KB, &[4, 5, 6, 7]),
                cache(3, CacheKind::Unified, 12288 * KB, &all),
            ],
        }
    }

    #[test]
    fn counts_processors_and_core_classes() {
        let info = hybrid();
        assert_eq!(info.logical_processors(), 8);
        assert!(info.has_smt());
        let classes: Vec<_> = info
            .core_classes()
            .iter()
            .map(|c| (c.tag, c.cores))
            .collect();
        assert_eq!(classes, [("Performance", 2), ("Efficient", 4)]);
        assert_eq!(info.core_of(id(3)).map(|(i, _)| i), Some(1));
        assert_eq!(info.core_of(id(9)), None);

        let uniform = CpuInfo {
            cores: vec![core(0, &[0]), core(0, &[1])],
            ..CpuInfo::default()
        };
        assert!(uniform.core_classes().is_empty());
        assert!(!uniform.has_smt());
    }

    #[test]
    fn three_core_classes_are_performance_mid_and_efficient() {
        let info = CpuInfo {
            cores: vec![core(0, &[0]), core(2, &[1]), core(1, &[2]), core(1, &[3])],
            ..CpuInfo::default()
        };
        let classes: Vec<_> = info
            .core_classes()
            .iter()
            .map(|c| (c.efficiency_class, c.tag, c.cores))
            .collect();
        assert_eq!(
            classes,
            [(2, "Performance", 1), (1, "Mid", 2), (0, "Efficient", 1)]
        );
    }

    #[test]
    fn splits_the_layout_by_socket() {
        let single = hybrid();
        assert_eq!(single.by_socket(), std::slice::from_ref(&single));
        assert_eq!(single.name(), Some("Test CPU"));

        let socket = |name: &str, logical: &[u8]| Socket {
            name: Some(name.into()),
            logical: ids(logical),
        };
        let dual = CpuInfo {
            sockets: vec![socket("A", &[0, 1, 2, 3]), socket("B", &[4, 5, 6, 7])],
            numa_nodes: vec![ids(&[0, 1, 2, 3]), ids(&[4, 5, 6, 7])],
            cores: vec![
                core(0, &[0, 1]),
                core(0, &[2, 3]),
                core(0, &[4, 5]),
                core(0, &[6, 7]),
            ],
            caches: vec![
                cache(2, CacheKind::Unified, 1024 * KB, &[0, 1]),
                cache(2, CacheKind::Unified, 1024 * KB, &[2, 3]),
                cache(3, CacheKind::Unified, 8192 * KB, &[0, 1, 2, 3]),
                cache(2, CacheKind::Unified, 1024 * KB, &[4, 5]),
                cache(2, CacheKind::Unified, 1024 * KB, &[6, 7]),
                cache(3, CacheKind::Unified, 8192 * KB, &[4, 5, 6, 7]),
            ],
            max_mhz: Some(4000.),
        };
        assert_eq!(dual.socket_of(id(5)), Some(1));
        let parts = dual.by_socket();
        assert_eq!(parts.len(), 2);
        let b = &parts[1];
        assert_eq!(b.name(), Some("B"));
        assert_eq!(b.cores, dual.cores[2..]);
        assert_eq!(b.caches, dual.caches[3..]);
        assert_eq!(b.numa_nodes, [ids(&[4, 5, 6, 7])]);
        assert_eq!(b.logical_processors(), 4);
        assert_eq!(b.max_mhz, Some(4000.));
    }

    #[test]
    fn max_speed_is_rated_or_seen() {
        assert_eq!(
            MaxSpeed::new(Some(5000.), Some(4800.)),
            Some(MaxSpeed::Rated(5000.))
        );
        assert_eq!(
            MaxSpeed::new(Some(0.), Some(4800.)),
            Some(MaxSpeed::Seen(4800.))
        );
        assert_eq!(MaxSpeed::new(None, None), None);
        let rated = MaxSpeed::new(Some(5000.), None);
        assert_eq!(speed_scale(Some(2200.), rated, Some(4800.)), Some(5000.));
        assert_eq!(speed_scale(Some(2200.), rated, Some(5050.)), Some(5050.));
        assert_eq!(speed_scale(Some(2200.), None, None), Some(2200.));
        assert_eq!(speed_scale(None, None, Some(0.)), None);
    }

    #[test]
    fn groups_caches_by_level_and_kind() {
        let groups = hybrid().cache_groups();
        let summary: Vec<_> = groups
            .iter()
            .map(|g| (g.name(), g.total / KB, g.sizes.clone()))
            .collect();
        assert_eq!(
            summary,
            [
                ("L1 instruction".to_string(), 128, vec![(2, 64 * KB)]),
                ("L1 data".to_string(), 96, vec![(2, 48 * KB)]),
                ("L2".to_string(), 9216, vec![(1, 4096 * KB), (2, 2560 * KB)]),
                ("L3".to_string(), 12288, vec![(1, 12288 * KB)]),
            ]
        );
    }

    #[test]
    fn load_is_clamped() {
        assert_eq!(Load::new(130., 20.), Load::new(100., 20.));
        let l = Load::new(30., 45.);
        assert_eq!((l.usage, l.kernel, l.user()), (30., 30., 0.));
        assert_eq!(Load::new(-1., -1.), Load::default());
    }

    #[test]
    fn formats() {
        assert_eq!(format_mhz(2208.), "2.21 GHz");
        assert_eq!(format_mhz(800.), "800 MHz");
        let s = Duration::from_secs;
        assert_eq!(format_uptime(s(59)), "00:00:59");
        assert_eq!(
            format_uptime(s(3 * 86_400 + 4 * 3600 + 12 * 60 + 55)),
            "3 d 04:12:55"
        );
        assert_eq!(format_count(0), "0");
        assert_eq!(format_count(999), "999");
        assert_eq!(format_count(1000), "1,000");
        assert_eq!(format_count(1_234_567), "1,234,567");
    }
}
