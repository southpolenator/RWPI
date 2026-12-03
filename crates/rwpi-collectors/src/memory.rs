//! System memory collector.
//!
//! Reads everything without elevation: memory-list and kernel counters through PDH
//! (English counter names, so it works on localized Windows), commit through
//! `GetPerformanceInfo`, and per-process private working sets through
//! `NtQuerySystemInformation(SystemProcessInformation)`, which needs no process handles.

#[cfg(windows)]
pub use imp::MemoryCollector;
#[cfg(not(windows))]
pub use stub::MemoryCollector;

#[cfg(windows)]
mod imp {
    use std::mem::size_of;

    use anyhow::{bail, Context};
    use rwpi_core::memory::{MemoryCounters, MemorySnapshot};
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT, PDH_FMT_COUNTERVALUE,
        PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    };
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

    use crate::process::{ProcessLister, COMPRESSION_PROCESS};

    /// Byte-valued PDH counters, in the order they are destructured in `snapshot`.
    const BYTE_COUNTERS: [PCWSTR; 10] = [
        w!("\\Memory\\Pool Nonpaged Bytes"),
        w!("\\Memory\\Pool Paged Resident Bytes"),
        w!("\\Memory\\System Driver Resident Bytes"),
        w!("\\Memory\\System Code Resident Bytes"),
        w!("\\Memory\\System Cache Resident Bytes"),
        w!("\\Memory\\Standby Cache Reserve Bytes"),
        w!("\\Memory\\Standby Cache Normal Priority Bytes"),
        w!("\\Memory\\Standby Cache Core Bytes"),
        w!("\\Memory\\Modified Page List Bytes"),
        w!("\\Memory\\Free & Zero Page List Bytes"),
    ];
    const PAGE_READS: PCWSTR = w!("\\Memory\\Page Reads/sec");

    pub struct MemoryCollector {
        pdh: PdhQuery,
        processes: ProcessLister,
    }

    impl MemoryCollector {
        pub fn new() -> anyhow::Result<Self> {
            let pdh = PdhQuery::open()?;
            // Rate counters need a previous sample; prime the query.
            pdh.collect()?;
            Ok(Self {
                pdh,
                processes: ProcessLister::default(),
            })
        }

        pub fn snapshot(&mut self) -> anyhow::Result<MemorySnapshot> {
            self.pdh.collect()?;
            let mut bytes = [0u64; BYTE_COUNTERS.len()];
            for (value, &counter) in bytes.iter_mut().zip(&self.pdh.bytes) {
                *value = read_large(counter)?;
            }
            let [pool_nonpaged, pool_paged_resident, driver_resident, system_code_resident, system_cache_resident, standby_reserve, standby_normal, standby_core, modified, free] =
                bytes;

            let perf = performance_info()?;
            let page = perf.PageSize as u64;
            let mut processes = self.processes.list()?;
            // The compression store is reported as a process but is system memory.
            let compression_store = processes
                .iter()
                .position(|p| p.name == COMPRESSION_PROCESS)
                .map(|i| processes.swap_remove(i).working_set)
                .unwrap_or(0);

            Ok(MemorySnapshot {
                counters: MemoryCounters {
                    installed: installed_memory(),
                    total: perf.PhysicalTotal as u64 * page,
                    free,
                    modified,
                    standby_reserve,
                    standby_normal,
                    standby_core,
                    pool_nonpaged,
                    pool_paged_resident,
                    driver_resident,
                    system_code_resident,
                    system_cache_resident,
                    compression_store,
                    commit_total: perf.CommitTotal as u64 * page,
                    commit_limit: perf.CommitLimit as u64 * page,
                    commit_peak: perf.CommitPeak as u64 * page,
                    page_reads_per_sec: read_double(self.pdh.page_reads),
                },
                processes,
            })
        }
    }

    struct PdhQuery {
        query: PDH_HQUERY,
        bytes: [PDH_HCOUNTER; BYTE_COUNTERS.len()],
        page_reads: PDH_HCOUNTER,
    }

    impl PdhQuery {
        fn open() -> anyhow::Result<Self> {
            let mut query = PDH_HQUERY::default();
            // SAFETY: `query` is a valid out-pointer; a null data source means live data.
            pdh_ok(unsafe { PdhOpenQueryW(PCWSTR::null(), 0, &mut query) })
                .context("PdhOpenQuery")?;
            // From here on `Drop` closes the query (and its counters) on any error.
            let mut this = Self {
                query,
                bytes: [PDH_HCOUNTER::default(); BYTE_COUNTERS.len()],
                page_reads: PDH_HCOUNTER::default(),
            };
            for (slot, path) in this.bytes.iter_mut().zip(BYTE_COUNTERS) {
                *slot = add_counter(query, path)?;
            }
            this.page_reads = add_counter(query, PAGE_READS)?;
            Ok(this)
        }

        fn collect(&self) -> anyhow::Result<()> {
            // SAFETY: `self.query` is an open query handle owned by `self`.
            pdh_ok(unsafe { PdhCollectQueryData(self.query) }).context("PdhCollectQueryData")
        }
    }

    impl Drop for PdhQuery {
        fn drop(&mut self) {
            // SAFETY: `self.query` is open and not used after this point.
            unsafe { PdhCloseQuery(self.query) };
        }
    }

    fn add_counter(query: PDH_HQUERY, path: PCWSTR) -> anyhow::Result<PDH_HCOUNTER> {
        let mut counter = PDH_HCOUNTER::default();
        // SAFETY: `query` is open, `path` is a static NUL-terminated string and
        // `counter` is a valid out-pointer.
        pdh_ok(unsafe { PdhAddEnglishCounterW(query, path, 0, &mut counter) }).with_context(
            // SAFETY: `path` comes from `w!`, a valid NUL-terminated UTF-16 literal.
            || format!("PdhAddEnglishCounter({})", unsafe { path.display() }),
        )?;
        Ok(counter)
    }

    fn pdh_ok(status: u32) -> anyhow::Result<()> {
        if status == 0 {
            Ok(())
        } else {
            bail!("PDH error {status:#010x}")
        }
    }

    fn formatted(counter: PDH_HCOUNTER, format: PDH_FMT) -> anyhow::Result<PDH_FMT_COUNTERVALUE> {
        let mut value = PDH_FMT_COUNTERVALUE::default();
        // SAFETY: `counter` belongs to an open query and `value` is a valid out-pointer.
        pdh_ok(unsafe { PdhGetFormattedCounterValue(counter, format, None, &mut value) })?;
        if value.CStatus != PDH_CSTATUS_VALID_DATA && value.CStatus != PDH_CSTATUS_NEW_DATA {
            bail!("PDH counter status {:#010x}", value.CStatus);
        }
        Ok(value)
    }

    fn read_large(counter: PDH_HCOUNTER) -> anyhow::Result<u64> {
        let value = formatted(counter, PDH_FMT_LARGE)?;
        // SAFETY: PDH_FMT_LARGE was requested, so `largeValue` is the initialized field.
        Ok(unsafe { value.Anonymous.largeValue }.max(0) as u64)
    }

    /// `None` while the rate cannot be computed yet (or the counter is unavailable).
    fn read_double(counter: PDH_HCOUNTER) -> Option<f64> {
        let value = formatted(counter, PDH_FMT_DOUBLE).ok()?;
        // SAFETY: PDH_FMT_DOUBLE was requested, so `doubleValue` is the initialized field.
        Some(unsafe { value.Anonymous.doubleValue })
    }

    fn performance_info() -> anyhow::Result<PERFORMANCE_INFORMATION> {
        let mut info = PERFORMANCE_INFORMATION::default();
        // SAFETY: `info` is a valid, writable PERFORMANCE_INFORMATION of the given size.
        unsafe { GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) }
            .context("GetPerformanceInfo")?;
        Ok(info)
    }

    fn installed_memory() -> Option<u64> {
        let mut kib = 0u64;
        // SAFETY: `kib` is a valid out-pointer.
        unsafe { GetPhysicallyInstalledSystemMemory(&mut kib) }.ok()?;
        Some(kib * 1024)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reads_live_snapshot() {
            let mut collector = MemoryCollector::new().expect("collector");
            let snap = collector.snapshot().expect("snapshot");
            let c = &snap.counters;
            assert!(c.total > 0);
            assert!(c.free + c.standby() + c.modified <= c.total);
            assert!(c.commit_total > 0 && c.commit_total <= c.commit_limit);
            assert!(snap.processes.iter().any(|p| p.pid == std::process::id()));
            let me = snap
                .processes
                .iter()
                .find(|p| p.pid == std::process::id())
                .expect("own process listed");
            assert!(me.private_working_set > 0 && me.private_working_set <= me.working_set);
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use rwpi_core::memory::MemorySnapshot;

    pub struct MemoryCollector;

    impl MemoryCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("memory collector is only available on Windows")
        }

        pub fn snapshot(&mut self) -> anyhow::Result<MemorySnapshot> {
            anyhow::bail!("memory collector is only available on Windows")
        }
    }
}
