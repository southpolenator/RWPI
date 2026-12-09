//! Processor data model: topology and caches, utilization and speed samples.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::history::{History, Timed};

/// A logical processor as Windows numbers it: processor group and number within
/// the group (a group holds up to 64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cache {
    pub level: u8,
    pub kind: CacheKind,
    pub size: u64,
}

/// What does not change while Windows runs: the processor's name and layout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuInfo {
    /// Brand string, e.g. "Intel(R) Core(TM) Ultra 7 268V".
    pub name: Option<String>,
    pub sockets: usize,
    pub numa_nodes: usize,
    pub cores: Vec<Core>,
    pub caches: Vec<Cache>,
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
    /// "P", "E": tags the cores of this class in per-processor lists.
    pub short: &'static str,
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
                let (label, short) = match i {
                    0 => ("performance", "P"),
                    i if i == last => ("efficient", "E"),
                    _ => ("mid", "M"),
                };
                CoreClass {
                    efficiency_class,
                    cores,
                    label,
                    short,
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

/// How busy a processor was since the previous sample, in percent of its time.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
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

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessorSample {
    pub id: ProcessorId,
    pub load: Load,
    /// Current clock speed; `None` when Windows does not report it.
    pub mhz: Option<f64>,
}

/// One sample of the processors and the system's activity.
#[derive(Debug, Clone, PartialEq)]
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

/// The loads the CPU view's charts need, all cheap to read (no speeds or process
/// counts), so they are sampled even while the view is hidden.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuUsage {
    pub total: Load,
    /// In the order of [`CpuSample::processors`].
    pub processors: Vec<Load>,
}

impl From<&CpuSample> for CpuUsage {
    fn from(sample: &CpuSample) -> Self {
        Self {
            total: sample.total,
            processors: sample.processors.iter().map(|p| p.load).collect(),
        }
    }
}

/// Processor use at one moment: a point of the CPU view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct CpuUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub total: Load,
    /// In the order of [`CpuSample::processors`].
    pub processors: Vec<Load>,
}

impl CpuUsePoint {
    pub fn new(usage: CpuUsage, at: Instant, interval: Duration) -> Self {
        Self {
            at,
            interval,
            total: usage.total,
            processors: usage.processors,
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

    fn core(efficiency_class: u8, logical: &[u8]) -> Core {
        Core {
            efficiency_class,
            logical: logical.iter().map(|&n| id(n)).collect(),
        }
    }

    /// 2 P-cores with two threads each and 4 E-cores; an L2 per P-core and one
    /// shared by the E-cores.
    fn hybrid() -> CpuInfo {
        let cache = |level, kind, size| Cache { level, kind, size };
        CpuInfo {
            name: Some("Test CPU".into()),
            sockets: 1,
            numa_nodes: 1,
            cores: vec![
                core(1, &[0, 1]),
                core(1, &[2, 3]),
                core(0, &[4]),
                core(0, &[5]),
                core(0, &[6]),
                core(0, &[7]),
            ],
            caches: vec![
                cache(1, CacheKind::Data, 48 * KB),
                cache(1, CacheKind::Instruction, 64 * KB),
                cache(2, CacheKind::Unified, 2560 * KB),
                cache(1, CacheKind::Data, 48 * KB),
                cache(1, CacheKind::Instruction, 64 * KB),
                cache(2, CacheKind::Unified, 2560 * KB),
                cache(2, CacheKind::Unified, 4096 * KB),
                cache(3, CacheKind::Unified, 12288 * KB),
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
            .map(|c| (c.short, c.cores))
            .collect();
        assert_eq!(classes, [("P", 2), ("E", 4)]);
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
            .map(|c| (c.efficiency_class, c.short, c.cores))
            .collect();
        assert_eq!(classes, [(2, "P", 1), (1, "M", 2), (0, "E", 1)]);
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
