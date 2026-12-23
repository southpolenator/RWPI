//! System memory snapshot and its breakdown into user-facing categories.

use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};

/// System-wide memory counters, all in bytes.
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
pub struct MemoryCounters {
    /// RAM physically installed; `None` when firmware does not report it (some VMs).
    pub installed: Option<u64>,
    /// RAM usable by Windows.
    pub total: u64,
    /// Free and zeroed page lists.
    pub free: u64,
    /// Modified page list: dirty pages waiting to be written to disk.
    pub modified: u64,
    /// Standby list (cache) by priority group.
    pub standby_reserve: u64,
    pub standby_normal: u64,
    pub standby_core: u64,
    pub pool_nonpaged: u64,
    /// Resident part of the paged pool.
    pub pool_paged_resident: u64,
    pub driver_resident: u64,
    pub system_code_resident: u64,
    /// Active (in working set) part of the system file cache.
    pub system_cache_resident: u64,
    /// The "Memory Compression" process runs: memory compression is on (it can be
    /// turned off, `Disable-MMAgent -MemoryCompression`).
    pub compression_enabled: bool,
    /// Working set of the "Memory Compression" process: the part of the store in RAM.
    pub compression_store: u64,
    /// Contents of the compression store; `None` when they could not be queried.
    pub compression: Option<CompressionStats>,
    pub commit_total: u64,
    pub commit_limit: u64,
    pub commit_peak: u64,
    /// Page files; `None` when they could not be queried, all zero when there is
    /// none.
    pub page_file: Option<PageFileUsage>,
    /// System RAM resident for GPUs' and NPUs' work (their shared segments);
    /// `None` when unknown or there is no hardware adapter.
    pub graphics: Option<u64>,
    /// Kernel memory outside the pools, part of "Shared & other"; `None` where
    /// Windows does not report it.
    pub kernel_extras: Option<KernelExtras>,
    /// Hard-fault read operations per second; `None` until two samples exist.
    pub page_reads_per_sec: Option<f64>,
    /// Bytes of changed pages written to disk per second (page file and mapped
    /// files); `None` until two samples exist.
    pub bytes_written_per_sec: Option<f64>,
}

impl MemoryCounters {
    /// Windows runs without a page file. Unknown (the query failed) counts as
    /// having one.
    pub fn no_page_file(&self) -> bool {
        self.page_file.is_some_and(|p| p.size == 0)
    }

    pub fn standby(&self) -> u64 {
        self.standby_reserve + self.standby_normal + self.standby_core
    }

    /// Resident kernel-mode memory: pools, drivers and kernel code. The system file
    /// cache is not included; it is cached file data.
    pub fn kernel(&self) -> u64 {
        self.pool_nonpaged
            + self.pool_paged_resident
            + self.driver_resident
            + self.system_code_resident
    }

    /// Estimated data held by the part of the store in RAM, and the RAM it saves.
    /// `None` when the store's contents are unknown or it is empty.
    pub fn compression_in_ram(&self) -> Option<CompressionInRam> {
        let ratio = self.compression?.ratio()?;
        let data = (self.compression_store as f64 * ratio) as u64;
        Some(CompressionInRam {
            data,
            saved: data.saturating_sub(self.compression_store),
            ratio,
        })
    }

    /// Compressed data of the store that is not in RAM (written to the page file).
    /// A lower bound: free space inside resident store pages hides some of it.
    pub fn compression_not_in_ram(&self) -> Option<u64> {
        let stats = self.compression?;
        Some(stats.compressed_size.saturating_sub(self.compression_store))
    }
}

/// Totals of the memory compression store, in bytes.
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
pub struct CompressionStats {
    /// Data in the store, uncompressed.
    pub data_compressed: u64,
    /// The same data compressed: what the store holds, in RAM or not.
    pub compressed_size: u64,
}

impl CompressionStats {
    /// Uncompressed size per compressed byte; `None` for an empty store.
    pub fn ratio(&self) -> Option<f64> {
        (self.compressed_size > 0 && self.data_compressed > 0)
            .then(|| self.data_compressed as f64 / self.compressed_size as f64)
    }
}

/// What the part of the compression store in RAM holds. Windows does not report it
/// directly, so it is estimated with the store's overall ratio, as Task Manager does.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressionInRam {
    /// Data held, uncompressed.
    pub data: u64,
    /// RAM the data would take beyond the store's working set if not compressed.
    pub saved: u64,
    pub ratio: f64,
}

/// Kernel memory outside the pools that Windows counts cheaply, in bytes; both
/// are in no working set and no other category, so in "Shared & other". The
/// exact figures are the page database's (`model::kernel::KernelPages`).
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
pub struct KernelExtras {
    /// Pages drivers allocated for MDLs and physically contiguous: about the
    /// page database's "Driver locked" (measured 663 against 650 MB). Not the
    /// GPU's and NPU's memory in RAM (3.8 GB of it with 500 MB of MDL pages).
    pub driver_locked: u64,
    /// The page database itself: an entry for every physical page.
    pub page_database: u64,
}

/// All page files together, in bytes. Zero when the system has no page file.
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
pub struct PageFileUsage {
    /// Current size on disk.
    pub size: u64,
    /// Space holding paged-out data.
    pub in_use: u64,
    /// Highest `in_use` since boot.
    pub peak: u64,
}

/// Memory use of one process, in bytes.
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
pub struct ProcessMemory {
    pub pid: u32,
    /// Image file name, e.g. `chrome.exe`.
    pub name: String,
    /// Private working set: resident pages no other process shares.
    pub private_working_set: u64,
    /// Full working set, including shared pages (these are counted in every process).
    pub working_set: u64,
    /// Private committed memory (may be partly paged out or compressed).
    pub private_commit: u64,
}

/// A consistent point-in-time view of system memory.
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
pub struct MemorySnapshot {
    pub counters: MemoryCounters,
    /// User-mode processes: all processes except kernel processes and the memory
    /// compression store.
    pub processes: Vec<ProcessMemory>,
    /// System and the minimal processes the kernel creates (Registry, Secure System),
    /// except the memory compression store.
    pub kernel_processes: Vec<ProcessMemory>,
}

/// Physical memory split into disjoint categories that add up to `counters.total`,
/// in three groups: in use, cache and free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryBreakdown {
    /// In use: private working sets of user-mode processes.
    pub process_private: u64,
    /// In use, not attributed elsewhere: shared EXE/DLL images, mapped files, page
    /// tables, driver-locked pages.
    pub shared_and_other: u64,
    /// In use: pools, drivers, kernel code and kernel processes.
    pub kernel: u64,
    /// In use: the resident part of the compression store.
    pub compression_store: u64,
    /// Resident system RAM reported by GPUs and NPUs, limited to the remainder
    /// after private working sets. The counters cannot identify overlapping pages.
    pub graphics: u64,
    /// In use: the active system file cache. It is in the system working set; only
    /// once trimmed to standby can it be reused.
    pub system_cache: u64,
    /// Cache: changed pages waiting to be saved.
    pub modified: u64,
    /// Cache: reusable at once.
    pub standby: u64,
    pub free: u64,
}

impl MemoryBreakdown {
    /// What Task Manager calls "In use": everything but free and cached pages.
    pub fn in_use(&self) -> u64 {
        self.process_private
            + self.shared_and_other
            + self.graphics
            + self.kernel
            + self.system_cache
            + self.compression_store
    }

    /// What Task Manager calls "Cached": the standby and modified lists.
    pub fn cache(&self) -> u64 {
        self.modified + self.standby
    }

    pub fn available(&self) -> u64 {
        self.standby + self.free
    }
}

impl MemorySnapshot {
    pub fn process_private_total(&self) -> u64 {
        self.processes.iter().map(|p| p.private_working_set).sum()
    }

    pub fn kernel_processes_private(&self) -> u64 {
        self.kernel_processes
            .iter()
            .map(|p| p.private_working_set)
            .sum()
    }

    /// Splits physical memory into categories.
    ///
    /// The counters come from different APIs and are not read atomically, so they
    /// can disagree slightly. Categories are filled in a fixed order and clamped to
    /// what is left, so the result always sums to exactly `counters.total`; the
    /// "shared and other" remainder absorbs the difference.
    pub fn breakdown(&self) -> MemoryBreakdown {
        let c = &self.counters;
        let mut left = c.total;
        let mut take = |want: u64| {
            let got = want.min(left);
            left -= got;
            got
        };
        let free = take(c.free);
        let standby = take(c.standby());
        let modified = take(c.modified);
        let system_cache = take(c.system_cache_resident);
        let kernel = take(c.kernel() + self.kernel_processes_private());
        let compression_store = take(c.compression_store);
        let process_private = take(self.process_private_total());
        // Overlap with private NPU buffers can reduce the shared remainder.
        let graphics = take(c.graphics.unwrap_or(0));
        MemoryBreakdown {
            process_private,
            graphics,
            shared_and_other: left,
            kernel,
            compression_store,
            system_cache,
            modified,
            standby,
            free,
        }
    }

    /// Processes grouped by image name, largest private working set first.
    pub fn applications(&self) -> Vec<AppMemory> {
        let mut apps: Vec<AppMemory> = Vec::new();
        for p in &self.processes {
            let key = app_key(&p.name);
            let app = match apps.iter_mut().find(|a| a.key == key) {
                Some(app) => app,
                None => {
                    apps.push(AppMemory {
                        key,
                        name: p.name.clone(),
                        ..Default::default()
                    });
                    apps.last_mut().expect("an element was just pushed")
                }
            };
            app.processes += 1;
            app.private_working_set += p.private_working_set;
            app.private_commit += p.private_commit;
        }
        apps.sort_by(|a, b| {
            b.private_working_set
                .cmp(&a.private_working_set)
                .then_with(|| a.key.cmp(&b.key))
        });
        apps
    }
}

/// Key that groups processes into applications: the image name, case-insensitively.
pub(crate) fn app_key(name: &str) -> String {
    name.to_lowercase()
}

/// Processes sharing one image name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppMemory {
    key: String,
    pub name: String,
    pub processes: usize,
    pub private_working_set: u64,
    pub private_commit: u64,
}

/// How installed RAM was used at one moment: the bands of the System view's chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryUsePoint {
    pub at: Instant,
    /// The sampling interval when it was taken; a longer pause between samples is
    /// a gap in the history.
    pub interval: Duration,
    /// Installed RAM that Windows cannot use (firmware, devices).
    pub hardware_reserved: u64,
    pub in_use: u64,
    pub cache: u64,
    pub free: u64,
}

impl MemoryUsePoint {
    pub fn new(usage: &MemoryUsage, at: Instant, interval: Duration) -> Self {
        // Clamped as in `MemorySnapshot::breakdown`, so the bands add up to the RAM.
        let free = usage.free.min(usage.total);
        let cache = usage.cache.min(usage.total - free);
        Self {
            at,
            interval,
            hardware_reserved: usage.installed.map_or(0, |i| i.saturating_sub(usage.total)),
            in_use: usage.total - free - cache,
            cache,
            free,
        }
    }

    /// In use as a share (0 to 1) of the RAM Windows can use, as Task Manager's
    /// memory percentage. Zero when no RAM is reported.
    pub fn in_use_share(&self) -> f64 {
        let usable = self.in_use + self.cache + self.free;
        if usable == 0 {
            0.
        } else {
            self.in_use as f64 / usable as f64
        }
    }
}

/// The few counters the usage chart needs, all cheap to read (no process list), so
/// they are sampled even while the System view is hidden.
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
pub struct MemoryUsage {
    pub installed: Option<u64>,
    pub total: u64,
    pub free: u64,
    /// Standby and modified lists.
    pub cache: u64,
}

impl From<&MemoryCounters> for MemoryUsage {
    fn from(c: &MemoryCounters) -> Self {
        Self {
            installed: c.installed,
            total: c.total,
            free: c.free,
            cache: c.standby() + c.modified,
        }
    }
}

impl Timed for MemoryUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

/// Memory use over the last minutes, oldest first.
pub type MemoryHistory = History<MemoryUsePoint>;

/// Formats a byte count with binary units, e.g. `16.2 GB`, `412 MB`.
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value >= 100.0 {
        format!("{value:.0} {}", UNITS[unit])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;
    const MB: u64 = 1 << 20;

    fn process(name: &str, private: u64) -> ProcessMemory {
        ProcessMemory {
            pid: 0,
            name: name.into(),
            private_working_set: private,
            working_set: private,
            private_commit: private,
        }
    }

    fn counters() -> MemoryCounters {
        MemoryCounters {
            total: 32 * GB,
            free: 3 * GB,
            modified: GB,
            standby_reserve: 2 * GB,
            standby_normal: 8 * GB,
            standby_core: GB,
            pool_nonpaged: GB,
            pool_paged_resident: GB,
            system_cache_resident: GB,
            compression_store: GB,
            ..Default::default()
        }
    }

    fn sum(b: &MemoryBreakdown) -> u64 {
        b.in_use() + b.cache() + b.free
    }

    #[test]
    fn breakdown_assigns_remainder_to_shared() {
        let snap = MemorySnapshot {
            counters: counters(),
            processes: vec![process("a.exe", 8 * GB), process("b.exe", 2 * GB)],
            kernel_processes: vec![process("Secure System", 100 * MB)],
        };
        let b = snap.breakdown();
        assert_eq!(b.process_private, 10 * GB);
        assert_eq!(b.kernel, 2 * GB + 100 * MB);
        assert_eq!(b.system_cache, GB);
        assert_eq!(b.standby, 11 * GB);
        assert_eq!(b.cache(), 12 * GB);
        assert_eq!(b.in_use(), 32 * GB - 3 * GB - 12 * GB);
        assert_eq!(
            b.shared_and_other,
            32 * GB - 3 * GB - 13 * GB - (2 * GB + 100 * MB) - GB - 10 * GB
        );
        assert_eq!(sum(&b), 32 * GB);
        assert_eq!(b.available(), 14 * GB);
    }

    #[test]
    fn graphics_memory_comes_out_of_the_remainder_and_is_clamped() {
        let snap = |graphics| MemorySnapshot {
            counters: MemoryCounters {
                graphics,
                ..counters()
            },
            processes: vec![process("a.exe", 8 * GB)],
            ..Default::default()
        };
        let without = snap(None).breakdown();
        let with = snap(Some(2 * GB)).breakdown();
        assert_eq!(with.graphics, 2 * GB);
        assert_eq!(with.shared_and_other, without.shared_and_other - 2 * GB);
        assert_eq!(with.in_use(), without.in_use());
        assert_eq!(sum(&with), 32 * GB);
        // More than is left: the remainder goes to it, nothing beyond.
        let huge = snap(Some(100 * GB)).breakdown();
        assert_eq!(huge.graphics, without.shared_and_other);
        assert_eq!(huge.shared_and_other, 0);
        assert_eq!(sum(&huge), 32 * GB);
    }

    #[test]
    fn breakdown_clamps_inconsistent_counters() {
        let snap = MemorySnapshot {
            counters: counters(),
            processes: vec![process("huge.exe", 40 * GB)],
            ..Default::default()
        };
        let b = snap.breakdown();
        assert_eq!(b.shared_and_other, 0);
        assert_eq!(sum(&b), 32 * GB);
    }

    #[test]
    fn breakdown_of_empty_snapshot_is_zero() {
        assert_eq!(
            MemorySnapshot::default().breakdown(),
            MemoryBreakdown::default()
        );
    }

    #[test]
    fn applications_group_by_name_case_insensitively() {
        let snap = MemorySnapshot {
            counters: counters(),
            processes: vec![
                process("chrome.exe", 100 * MB),
                process("zed.exe", 300 * MB),
                process("Chrome.exe", 250 * MB),
            ],
            ..Default::default()
        };
        let apps = snap.applications();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "chrome.exe");
        assert_eq!(apps[0].processes, 2);
        assert_eq!(apps[0].private_working_set, 350 * MB);
        assert_eq!(apps[1].name, "zed.exe");
    }

    #[test]
    fn compression_estimates_data_in_ram_with_overall_ratio() {
        let c = MemoryCounters {
            compression_store: GB,
            compression: Some(CompressionStats {
                data_compressed: 6 * GB,
                compressed_size: 2 * GB,
            }),
            ..Default::default()
        };
        let in_ram = c.compression_in_ram().expect("store has contents");
        assert_eq!(in_ram.ratio, 3.0);
        assert_eq!(in_ram.data, 3 * GB);
        assert_eq!(in_ram.saved, 2 * GB);
        assert_eq!(c.compression_not_in_ram(), Some(GB));
    }

    #[test]
    fn a_page_file_of_size_zero_is_none_and_an_unknown_one_is_not() {
        let mut c = MemoryCounters::default();
        assert!(!c.no_page_file(), "unknown");
        c.page_file = Some(PageFileUsage::default());
        assert!(c.no_page_file());
        c.page_file = Some(PageFileUsage {
            size: GB,
            ..PageFileUsage::default()
        });
        assert!(!c.no_page_file());
    }

    #[test]
    fn empty_or_unknown_compression_store_has_no_estimate() {
        let mut c = MemoryCounters::default();
        assert_eq!(c.compression_in_ram(), None);
        assert_eq!(c.compression_not_in_ram(), None);
        c.compression = Some(CompressionStats::default());
        assert_eq!(c.compression_in_ram(), None);
        assert_eq!(c.compression_not_in_ram(), Some(0));
    }

    /// A point taken at `at` with a 1 s sampling interval.
    fn use_point(at: Instant, in_use: u64) -> MemoryUsePoint {
        MemoryUsePoint {
            at,
            interval: Duration::from_secs(1),
            hardware_reserved: 0,
            in_use,
            cache: 0,
            free: 0,
        }
    }

    #[test]
    fn use_point_splits_installed_ram() {
        let snap = MemorySnapshot {
            counters: MemoryCounters {
                installed: Some(32 * GB),
                total: 31 * GB,
                free: 2 * GB,
                standby_normal: 10 * GB,
                modified: GB,
                ..Default::default()
            },
            ..Default::default()
        };
        let p = MemoryUsePoint::new(
            &MemoryUsage::from(&snap.counters),
            Instant::now(),
            Duration::from_secs(1),
        );
        assert_eq!(p.in_use, snap.breakdown().in_use());
        assert_eq!(p.hardware_reserved, GB);
        assert_eq!(p.cache, 11 * GB);
        assert_eq!(p.free, 2 * GB);
        assert_eq!(p.in_use, 18 * GB);
        assert_eq!(p.hardware_reserved + p.in_use + p.cache + p.free, 32 * GB);
        // Of the 31 GB Windows can use, not the 32 GB installed.
        assert!((p.in_use_share() - 18. / 31.).abs() < 1e-12);
    }

    #[test]
    fn in_use_share_of_no_ram_is_zero() {
        let p = MemoryUsePoint::new(&MemoryUsage::default(), Instant::now(), Duration::ZERO);
        assert_eq!(p.in_use_share(), 0.);
    }

    #[test]
    fn history_keeps_its_span_and_one_older_point() {
        let start = Instant::now();
        let s = Duration::from_secs;
        let mut h = MemoryHistory::new(s(10));
        for i in 0..=20 {
            h.push(use_point(start + s(i), i));
        }
        // 10..=20 are within the span; 9 stays so the chart reaches its left edge.
        let kept: Vec<u64> = h.points().iter().map(|p| p.in_use).collect();
        assert_eq!(kept, (9..=20).collect::<Vec<_>>());
    }

    #[test]
    fn history_runs_split_at_gaps() {
        let start = Instant::now();
        let s = Duration::from_secs;
        let mut h = MemoryHistory::new(s(600));
        // Up to three intervals (3 s) apart is one run.
        for i in [0, 1, 4, 30, 31, 100] {
            h.push(use_point(start + s(i), i));
        }
        // Then sampling slows to 4 s: 4 s apart is no gap.
        for i in [104, 108] {
            h.push(MemoryUsePoint {
                interval: s(4),
                ..use_point(start + s(i), i)
            });
        }
        let runs: Vec<Vec<u64>> = h
            .runs()
            .map(|r| r.iter().map(|p| p.in_use).collect())
            .collect();
        assert_eq!(runs, [vec![0, 1, 4], vec![30, 31], vec![100, 104, 108]]);
    }

    #[test]
    fn nearest_point_is_none_in_gaps() {
        let start = Instant::now();
        let s = Duration::from_secs;
        let mut h = MemoryHistory::new(s(600));
        for i in [0, 1, 2, 30] {
            h.push(use_point(start + s(i), i));
        }
        let near = |ms| {
            h.nearest(start + Duration::from_millis(ms))
                .map(|p| p.in_use)
        };
        assert_eq!(near(1_400), Some(1));
        assert_eq!(near(3_500), Some(2));
        assert_eq!(near(15_000), None);
        assert_eq!(near(29_000), Some(30));
    }

    #[test]
    fn formats_bytes() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1023), "1023 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(412 * MB), "412 MB");
        assert_eq!(format_bytes(16 * GB + GB / 5), "16.2 GB");
    }
}
