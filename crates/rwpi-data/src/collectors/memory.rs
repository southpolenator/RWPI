//! System memory collector.
//!
//! Reads everything without elevation: memory-list and kernel counters through PDH
//! (English counter names, so it works on localized Windows), commit through
//! `GetPerformanceInfo`, and per-process private working sets through
//! `NtQuerySystemInformation(SystemProcessInformation)`, which needs no process handles.

#[cfg(windows)]
pub(crate) use imp::performance_info;
#[cfg(windows)]
pub use imp::MemoryCollector;
#[cfg(not(windows))]
pub use stub::MemoryCollector;

#[cfg(windows)]
mod imp {
    use std::{ffi::c_void, mem::size_of, ptr};

    use crate::model::apps::is_kernel_process;
    use crate::model::memory::{
        CompressionStats, KernelExtras, MemoryCounters, MemorySnapshot, MemoryUsage, PageFileUsage,
    };
    use anyhow::Context;
    use tracing::debug;
    use windows::core::{w, PCWSTR};
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
    use windows::Win32::System::Performance::PDH_HCOUNTER;
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory;

    use crate::collectors::graphics;
    use crate::collectors::pdh::{self, read_double, read_large};
    use crate::collectors::process::{ProcessEntry, ProcessLister, COMPRESSION_PROCESS};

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
    /// Pages, not write operations (`Page Writes/sec`), so the rate converts to bytes.
    const PAGES_WRITTEN: PCWSTR = w!("\\Memory\\Pages Output/sec");

    pub struct MemoryCollector {
        pdh: PdhQuery,
        processes: ProcessLister,
        /// Hardware GPUs and NPUs, listed at the first snapshot.
        adapters: Option<Vec<u64>>,
    }

    impl MemoryCollector {
        pub fn new() -> anyhow::Result<Self> {
            let pdh = PdhQuery::open()?;
            // Rate counters need a previous sample; prime the query.
            pdh.collect()?;
            Ok(Self {
                pdh,
                processes: ProcessLister::default(),
                adapters: None,
            })
        }

        /// System RAM resident for GPUs' and NPUs' work; `None` without hardware
        /// adapters or when it cannot be read. An adapter that cannot be read (its
        /// driver restarted, which changes its LUID) has the adapters listed again.
        fn graphics(&mut self) -> Option<u64> {
            let adapters = self
                .adapters
                .get_or_insert_with(graphics::hardware_adapters);
            if adapters.is_empty() {
                return None;
            }
            match graphics::ram_resident(adapters) {
                Ok(bytes) => Some(bytes),
                Err(e) => {
                    debug!("graphics memory unavailable, listing adapters again: {e:#}");
                    let adapters = self.adapters.insert(graphics::hardware_adapters());
                    graphics::ram_resident(adapters).ok()
                }
            }
        }

        /// Just what the usage chart needs: PDH memory lists and total RAM, without
        /// the process list that makes up most of a snapshot's cost.
        pub fn usage(&mut self) -> anyhow::Result<MemoryUsage> {
            self.pdh.collect()?;
            let [.., standby_reserve, standby_normal, standby_core, modified, free] =
                self.pdh.bytes;
            let perf = performance_info()?;
            Ok(MemoryUsage {
                installed: installed_memory(),
                total: perf.PhysicalTotal as u64 * perf.PageSize as u64,
                free: read_large(free)?,
                cache: read_large(standby_reserve)?
                    + read_large(standby_normal)?
                    + read_large(standby_core)?
                    + read_large(modified)?,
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
            // The compression store and kernel processes are reported as processes
            // but are system memory.
            let mut compression_store = 0;
            let mut compression_enabled = false;
            let mut processes = Vec::new();
            let mut kernel_processes = Vec::new();
            for ProcessEntry {
                memory, parent_pid, ..
            } in self.processes.entries()?
            {
                if !is_kernel_process(memory.pid, parent_pid, &memory.name) {
                    processes.push(memory);
                } else if memory.name == COMPRESSION_PROCESS {
                    compression_store = memory.working_set;
                    compression_enabled = true;
                } else {
                    kernel_processes.push(memory);
                }
            }

            let graphics = self.graphics();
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
                    compression_enabled,
                    compression_store,
                    compression: compression_stats()
                        .inspect_err(|e| debug!("compression store contents unavailable: {e:#}"))
                        .ok(),
                    commit_total: perf.CommitTotal as u64 * page,
                    commit_limit: perf.CommitLimit as u64 * page,
                    commit_peak: perf.CommitPeak as u64 * page,
                    graphics,
                    page_file: page_file_usage(page)
                        .inspect_err(|e| debug!("page file usage unavailable: {e:#}"))
                        .ok(),
                    kernel_extras: kernel_extras(page),
                    page_reads_per_sec: read_double(self.pdh.page_reads),
                    bytes_written_per_sec: read_double(self.pdh.pages_written)
                        .map(|p| p * page as f64),
                },
                processes,
                kernel_processes,
            })
        }
    }

    struct PdhQuery {
        query: pdh::Query,
        bytes: [PDH_HCOUNTER; BYTE_COUNTERS.len()],
        page_reads: PDH_HCOUNTER,
        pages_written: PDH_HCOUNTER,
    }

    impl PdhQuery {
        fn open() -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let mut bytes = [PDH_HCOUNTER::default(); BYTE_COUNTERS.len()];
            for (slot, path) in bytes.iter_mut().zip(BYTE_COUNTERS) {
                *slot = query.add(path)?;
            }
            Ok(Self {
                bytes,
                page_reads: query.add(PAGE_READS)?,
                pages_written: query.add(PAGES_WRITTEN)?,
                query,
            })
        }

        fn collect(&self) -> anyhow::Result<()> {
            self.query.collect()
        }
    }

    pub(crate) fn performance_info() -> anyhow::Result<PERFORMANCE_INFORMATION> {
        let mut info = PERFORMANCE_INFORMATION::default();
        // SAFETY: `info` is a valid, writable PERFORMANCE_INFORMATION of the given size.
        unsafe { GetPerformanceInfo(&mut info, size_of::<PERFORMANCE_INFORMATION>() as u32) }
            .context("GetPerformanceInfo")?;
        Ok(info)
    }

    /// `SystemPerformanceInformation`: undocumented past its classic 312 bytes.
    const SYSTEM_PERFORMANCE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(2);
    /// Offsets of 64-bit page counts that newer Windows appends to it; names
    /// from System Informer's phnt. Checked against the page database on
    /// Windows 11 (build 26200, which returns 376 bytes): `MdlPagesAllocated` +
    /// `ContiguousPagesAllocated` was 663 MB against 650 MB driver locked,
    /// `PfnDatabaseCommittedPages` 382 MB for 8.2 M pages of 48 bytes.
    const MDL_PAGES: usize = 344;
    const PFN_DATABASE_PAGES: usize = 352;
    const CONTIGUOUS_PAGES: usize = 368;

    /// Driver-locked pages and the page database's size from
    /// `SystemPerformanceInformation` (~10 µs, unelevated); `None` where
    /// Windows does not return those fields.
    fn kernel_extras(page: u64) -> Option<KernelExtras> {
        // u64 for alignment; Windows returns 376 bytes, larger buffers are fine.
        let mut buf = [0u64; 128];
        let mut returned = 0u32;
        // SAFETY: `buf` is writable for the length given and `returned` is a
        // valid out-pointer.
        let status = unsafe {
            NtQuerySystemInformation(
                SYSTEM_PERFORMANCE_INFORMATION,
                buf.as_mut_ptr().cast(),
                size_of_val(&buf) as u32,
                &mut returned,
            )
        };
        if let Err(e) = status.ok() {
            debug!("SystemPerformanceInformation: {e}");
            return None;
        }
        let pages = |offset: usize| {
            (offset + 8 <= returned as usize).then(|| buf[offset / 8].saturating_mul(page))
        };
        Some(KernelExtras {
            driver_locked: pages(MDL_PAGES)?.saturating_add(pages(CONTIGUOUS_PAGES)?),
            page_database: pages(PFN_DATABASE_PAGES)?,
        })
    }

    /// `SystemPageFileInformation`; not named in the public SDK headers.
    const SYSTEM_PAGE_FILE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(18);

    /// Leading part of `SYSTEM_PAGEFILE_INFORMATION` (sizes in pages); the page file
    /// name follows and is not needed. Well-known layout, stable since Windows XP.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PageFileInfo {
        next_entry_offset: u32,
        total_size: u32,
        total_in_use: u32,
        peak_usage: u32,
    }

    /// Sums all page files. GetPerformanceInfo only reports the commit limit, which
    /// includes the page file but not how much of it holds data.
    fn page_file_usage(page: u64) -> anyhow::Result<PageFileUsage> {
        // u64 for alignment; one entry is ~40 bytes plus the file name.
        let mut buf = vec![0u64; 256];
        let returned = loop {
            let len = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
            let mut returned = 0u32;
            // SAFETY: `buf` is writable for `len` bytes and `returned` is a valid out-pointer.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_PAGE_FILE_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    len,
                    &mut returned,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH && buf.len() < 64 * 1024 {
                buf.resize(buf.len() * 4, 0);
                continue;
            }
            status
                .ok()
                .context("NtQuerySystemInformation(SystemPageFileInformation)")?;
            break returned as usize;
        };

        let base = buf.as_ptr().cast::<u8>();
        let end = returned.min(buf.len() * size_of::<u64>());
        let mut usage = PageFileUsage::default();
        let mut offset = 0usize;
        // Nothing is returned when the system has no page file.
        while offset + size_of::<PageFileInfo>() <= end {
            // SAFETY: the record lies within the filled part of the buffer (checked
            // above); read_unaligned has no alignment requirement.
            let info = unsafe { ptr::read_unaligned(base.add(offset).cast::<PageFileInfo>()) };
            usage.size += info.total_size as u64 * page;
            usage.in_use += info.total_in_use as u64 * page;
            usage.peak += info.peak_usage as u64 * page;
            if info.next_entry_offset == 0 {
                break;
            }
            offset += info.next_entry_offset as usize;
        }
        Ok(usage)
    }

    /// `SystemStoreInformation`; not named in the public SDK headers.
    const SYSTEM_STORE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(109);
    const SYSTEM_STORE_INFORMATION_VERSION: u32 = 1;
    /// Store information class `MemCompressionInfoRequest`.
    const MEM_COMPRESSION_INFO_REQUEST: u32 = 22;
    /// Request version since Windows 10; 24H2 also accepts version 4, which adds a
    /// memory partition handle.
    const COMPRESSION_INFO_VERSION: u32 = 3;

    /// `SYSTEM_STORE_INFORMATION`, the envelope of a store query.
    #[repr(C)]
    struct StoreInformation {
        version: u32,
        store_information_class: u32,
        data: *mut c_void,
        length: u32,
    }

    /// `SM_STORE_COMPRESSION_INFORMATION_REQUEST`, version 3. Undocumented; layout as
    /// declared by System Informer (phnt) and used by Task Manager.
    #[repr(C)]
    #[derive(Default)]
    struct CompressionInformation {
        /// Low 8 bits: version; the rest is spare.
        version: u32,
        _compression_pid: u32,
        _working_set_size: u32,
        total_data_compressed: usize,
        total_compressed_size: usize,
        _total_unique_data_compressed: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<CompressionInformation>() == 40);

    /// Totals of the memory compression store. Works unelevated.
    fn compression_stats() -> anyhow::Result<CompressionStats> {
        let mut info = CompressionInformation {
            version: COMPRESSION_INFO_VERSION,
            ..Default::default()
        };
        let mut request = StoreInformation {
            version: SYSTEM_STORE_INFORMATION_VERSION,
            store_information_class: MEM_COMPRESSION_INFO_REQUEST,
            data: ptr::from_mut(&mut info).cast(),
            length: size_of::<CompressionInformation>() as u32,
        };
        // SAFETY: `request` is a valid SYSTEM_STORE_INFORMATION whose `data` points
        // to `info`, writable for `length` bytes; both outlive the call.
        unsafe {
            NtQuerySystemInformation(
                SYSTEM_STORE_INFORMATION,
                ptr::from_mut(&mut request).cast(),
                size_of::<StoreInformation>() as u32,
                ptr::null_mut(),
            )
        }
        .ok()
        .context("NtQuerySystemInformation(SystemStoreInformation)")?;
        Ok(CompressionStats {
            data_compressed: info.total_data_compressed as u64,
            compressed_size: info.total_compressed_size as u64,
        })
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
            let usage = collector.usage().expect("usage");
            let snap = collector.snapshot().expect("snapshot");
            let c = &snap.counters;
            assert_eq!(usage.total, c.total);
            assert!(usage.free + usage.cache <= usage.total);
            assert!(c.total > 0);
            assert!(c.free + c.standby() + c.modified <= c.total);
            assert!(c.commit_total > 0 && c.commit_total <= c.commit_limit);
            let page_file = c.page_file.expect("page file usage readable");
            assert!(page_file.in_use <= page_file.size);
            // The commit limit is RAM plus page files (minus some reserved memory).
            assert!(page_file.size <= c.commit_limit);
            // GPU and NPU memory in RAM, where the machine has hardware adapters.
            assert!(c.graphics.is_none_or(|g| g <= c.total));
            // The page database has an entry of a few dozen bytes per page.
            if let Some(extras) = c.kernel_extras {
                let entries = c.total / 4096;
                assert!(
                    (entries * 24..=entries * 64).contains(&extras.page_database),
                    "{} bytes for {entries} pages",
                    extras.page_database
                );
                assert!(extras.driver_locked < c.total);
            }
            assert!(snap.processes.iter().any(|p| p.pid == std::process::id()));
            let me = snap
                .processes
                .iter()
                .find(|p| p.pid == std::process::id())
                .expect("own process listed");
            assert!(me.private_working_set > 0 && me.private_working_set <= me.working_set);
            // System is a kernel process; neither list holds the compression store.
            assert!(snap.kernel_processes.iter().any(|p| p.pid == 4));
            assert!(!snap.processes.iter().any(|p| p.pid == 4));
            assert!(!snap
                .processes
                .iter()
                .chain(&snap.kernel_processes)
                .any(|p| p.name == COMPRESSION_PROCESS));
        }

        #[test]
        fn reads_compression_store_contents() {
            // Windows Server can reject the store query when compression is
            // disabled. Check for the store independently of the query.
            let processes = ProcessLister::default().entries().expect("process list");
            if !processes
                .iter()
                .any(|p| p.memory.name == COMPRESSION_PROCESS)
            {
                eprintln!("skipped: no memory compression store");
                return;
            }
            let stats = compression_stats().expect("store information readable");
            assert!(stats.compressed_size <= stats.data_compressed);
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::memory::{MemorySnapshot, MemoryUsage};

    pub struct MemoryCollector;

    impl MemoryCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("memory collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<MemoryUsage> {
            anyhow::bail!("memory collector is only available on Windows")
        }

        pub fn snapshot(&mut self) -> anyhow::Result<MemorySnapshot> {
            anyhow::bail!("memory collector is only available on Windows")
        }
    }
}
