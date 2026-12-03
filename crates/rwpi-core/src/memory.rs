//! System memory snapshot and its breakdown into user-facing categories.

/// System-wide memory counters, all in bytes.
#[derive(Debug, Clone, Default, PartialEq)]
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
    /// Working set of the "Memory Compression" process.
    pub compression_store: u64,
    pub commit_total: u64,
    pub commit_limit: u64,
    pub commit_peak: u64,
    /// Page files; `None` when they could not be queried.
    pub page_file: Option<PageFileUsage>,
    /// Hard-fault read operations per second; `None` until two samples exist.
    pub page_reads_per_sec: Option<f64>,
}

impl MemoryCounters {
    pub fn standby(&self) -> u64 {
        self.standby_reserve + self.standby_normal + self.standby_core
    }

    pub fn kernel(&self) -> u64 {
        self.pool_nonpaged
            + self.pool_paged_resident
            + self.driver_resident
            + self.system_code_resident
            + self.system_cache_resident
    }
}

/// All page files together, in bytes. Zero when the system has no page file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PageFileUsage {
    /// Current size on disk.
    pub size: u64,
    /// Space holding paged-out data.
    pub in_use: u64,
    /// Highest `in_use` since boot.
    pub peak: u64,
}

/// Memory use of one process, in bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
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
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MemorySnapshot {
    pub counters: MemoryCounters,
    /// All user processes, excluding the memory compression store.
    pub processes: Vec<ProcessMemory>,
}

/// Physical memory split into disjoint categories that add up to `counters.total`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryBreakdown {
    /// Private working sets of all processes.
    pub process_private: u64,
    /// In-use memory not attributed elsewhere: shared EXE/DLL images, mapped files,
    /// page tables, driver-locked pages.
    pub shared_and_other: u64,
    pub kernel: u64,
    pub compression_store: u64,
    pub modified: u64,
    pub standby: u64,
    pub free: u64,
}

impl MemoryBreakdown {
    pub fn in_use(&self) -> u64 {
        self.process_private + self.shared_and_other + self.kernel + self.compression_store
    }

    pub fn available(&self) -> u64 {
        self.standby + self.free
    }
}

impl MemorySnapshot {
    pub fn process_private_total(&self) -> u64 {
        self.processes.iter().map(|p| p.private_working_set).sum()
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
        let kernel = take(c.kernel());
        let compression_store = take(c.compression_store);
        let process_private = take(self.process_private_total());
        MemoryBreakdown {
            process_private,
            shared_and_other: left,
            kernel,
            compression_store,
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
            compression_store: GB,
            ..Default::default()
        }
    }

    fn sum(b: &MemoryBreakdown) -> u64 {
        b.in_use() + b.modified + b.available()
    }

    #[test]
    fn breakdown_assigns_remainder_to_shared() {
        let snap = MemorySnapshot {
            counters: counters(),
            processes: vec![process("a.exe", 8 * GB), process("b.exe", 2 * GB)],
        };
        let b = snap.breakdown();
        assert_eq!(b.process_private, 10 * GB);
        assert_eq!(b.kernel, 2 * GB);
        assert_eq!(b.standby, 11 * GB);
        assert_eq!(
            b.shared_and_other,
            32 * GB - 3 * GB - GB - 11 * GB - 2 * GB - GB - 10 * GB
        );
        assert_eq!(sum(&b), 32 * GB);
        assert_eq!(b.available(), 14 * GB);
    }

    #[test]
    fn breakdown_clamps_inconsistent_counters() {
        let snap = MemorySnapshot {
            counters: counters(),
            processes: vec![process("huge.exe", 40 * GB)],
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
        };
        let apps = snap.applications();
        assert_eq!(apps.len(), 2);
        assert_eq!(apps[0].name, "chrome.exe");
        assert_eq!(apps[0].processes, 2);
        assert_eq!(apps[0].private_working_set, 350 * MB);
        assert_eq!(apps[1].name, "zed.exe");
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
