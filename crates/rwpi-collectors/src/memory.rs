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
    use std::{mem::size_of, ptr};

    use anyhow::{bail, Context};
    use rwpi_core::memory::{MemoryCounters, MemorySnapshot, ProcessMemory};
    use windows::core::{w, PCWSTR};
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterValue,
        PdhOpenQueryW, PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT, PDH_FMT_COUNTERVALUE,
        PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY,
    };
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

    /// The process whose working set is the memory compression store.
    const COMPRESSION_PROCESS: &str = "Memory Compression";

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
        /// Reused buffer for the process list (u64 for alignment).
        process_buf: Vec<u64>,
    }

    impl MemoryCollector {
        pub fn new() -> anyhow::Result<Self> {
            let pdh = PdhQuery::open()?;
            // Rate counters need a previous sample; prime the query.
            pdh.collect()?;
            Ok(Self {
                pdh,
                process_buf: Vec::new(),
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
            let (processes, compression_store) = read_processes(&mut self.process_buf)?;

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

    /// `UNICODE_STRING` as embedded in `SYSTEM_PROCESS_INFORMATION`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UnicodeString {
        length: u16,
        _maximum_length: u16,
        buffer: *const u16,
    }

    /// Leading part of `SYSTEM_PROCESS_INFORMATION`. The public SDK hides most of these
    /// fields as `Reserved*`; this is the well-known layout (stable since Windows 7).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SystemProcessInfo {
        next_entry_offset: u32,
        _number_of_threads: u32,
        working_set_private_size: i64,
        _hard_fault_count: u32,
        _number_of_threads_high_watermark: u32,
        _cycle_time: u64,
        _create_time: i64,
        _user_time: i64,
        _kernel_time: i64,
        image_name: UnicodeString,
        _base_priority: i32,
        unique_process_id: usize,
        _inherited_from_unique_process_id: usize,
        _handle_count: u32,
        _session_id: u32,
        _unique_process_key: usize,
        _peak_virtual_size: usize,
        _virtual_size: usize,
        _page_fault_count: u32,
        _peak_working_set_size: usize,
        working_set_size: usize,
        _quota_peak_paged_pool_usage: usize,
        _quota_paged_pool_usage: usize,
        _quota_peak_non_paged_pool_usage: usize,
        _quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(std::mem::offset_of!(SystemProcessInfo, image_name) == 56);
        assert!(std::mem::offset_of!(SystemProcessInfo, unique_process_id) == 80);
        assert!(std::mem::offset_of!(SystemProcessInfo, working_set_size) == 144);
        assert!(std::mem::offset_of!(SystemProcessInfo, pagefile_usage) == 184);
    };

    /// Returns all processes (except Idle and the compression store) and the size of
    /// the compression store.
    fn read_processes(buf: &mut Vec<u64>) -> anyhow::Result<(Vec<ProcessMemory>, u64)> {
        const MAX_ATTEMPTS: usize = 8;
        let mut attempt = 0;
        loop {
            let len = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `len` bytes and `needed` is a valid out-pointer.
            let status = unsafe {
                NtQuerySystemInformation(
                    SystemProcessInformation,
                    buf.as_mut_ptr().cast(),
                    len,
                    &mut needed,
                )
            };
            attempt += 1;
            if status == STATUS_INFO_LENGTH_MISMATCH && attempt < MAX_ATTEMPTS {
                // Headroom for processes started between the two calls.
                let words = (needed as usize).div_ceil(size_of::<u64>()) + 8 * 1024;
                buf.resize(words, 0);
                continue;
            }
            status
                .ok()
                .context("NtQuerySystemInformation(SystemProcessInformation)")?;
            break;
        }

        let base = buf.as_ptr().cast::<u8>();
        let end = buf.len() * size_of::<u64>();
        let mut processes = Vec::new();
        let mut compression_store = 0;
        let mut offset = 0usize;
        loop {
            if offset + size_of::<SystemProcessInfo>() > end {
                bail!("process list truncated at offset {offset}");
            }
            // SAFETY: the record lies within the buffer (checked above), which the call
            // filled with a chain of SYSTEM_PROCESS_INFORMATION records; read_unaligned
            // has no alignment requirement.
            let info = unsafe { ptr::read_unaligned(base.add(offset).cast::<SystemProcessInfo>()) };
            let pid = info.unique_process_id as u32;
            if pid != 0 {
                let name = image_name(&info.image_name, base, end);
                let private = info.working_set_private_size.max(0) as u64;
                if name == COMPRESSION_PROCESS {
                    compression_store = info.working_set_size as u64;
                } else {
                    processes.push(ProcessMemory {
                        pid,
                        name,
                        private_working_set: private,
                        working_set: info.working_set_size as u64,
                        private_commit: info.pagefile_usage as u64,
                    });
                }
            }
            if info.next_entry_offset == 0 {
                break;
            }
            offset += info.next_entry_offset as usize;
        }
        Ok((processes, compression_store))
    }

    /// Reads an image name that must point into the process-list buffer.
    fn image_name(name: &UnicodeString, base: *const u8, end: usize) -> String {
        let start = (name.buffer as usize).wrapping_sub(base as usize);
        let len = name.length as usize;
        if name.buffer.is_null() || !start.is_multiple_of(2) || start.saturating_add(len) > end {
            return String::from("<unknown>");
        }
        // SAFETY: the string lies entirely within the buffer (checked above) and is
        // 2-byte aligned; the kernel wrote `len` bytes of UTF-16 there.
        let units = unsafe { std::slice::from_raw_parts(name.buffer, len / 2) };
        String::from_utf16_lossy(units)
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
