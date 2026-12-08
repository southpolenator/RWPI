//! Page-level working-set scan of all processes.
//!
//! For each process, `QueryWorkingSet` lists its resident pages with a "shareable"
//! flag and the kernel's share count. Shareable pages in file-backed regions
//! (`MEM_IMAGE`, `MEM_MAPPED`) are identified by mapped file and page offset, so
//! sharers can be counted exactly across processes; see `rwpi_core::attribution`.
//!
//! Needs `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`. Without elevation only the
//! user's own processes can be opened; elevated, `SeDebugPrivilege` is enabled so
//! everything except protected processes can be.

#[cfg(windows)]
pub use imp::WorkingSetCollector;
#[cfg(not(windows))]
pub use stub::WorkingSetCollector;

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::Instant;

    use anyhow::Context;
    use rwpi_core::attribution::{
        pages_shared_across_apps, AnonymousPage, FilePage, PageKind, PageScan, ProcessScan,
        SharedFilePage, WorkingSetScan,
    };
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BAD_LENGTH, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID,
    };
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_DEBUG_NAME,
        SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Memory::{
        VirtualQueryEx, MEMORY_BASIC_INFORMATION, MEM_IMAGE, MEM_MAPPED, PAGE_TYPE,
    };
    use windows::Win32::System::ProcessStatus::{GetMappedFileNameW, QueryWorkingSet};
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION,
        PROCESS_VM_READ,
    };

    use crate::identity::IdentityResolver;
    use crate::process::{ProcessLister, COMPRESSION_PROCESS};

    /// `PSAPI_WORKING_SET_BLOCK` bit fields.
    const SHARE_COUNT_SHIFT: usize = 5;
    const SHARE_COUNT_MASK: usize = 0b111;
    const SHARED_BIT: usize = 1 << 8;

    pub struct WorkingSetCollector {
        lister: ProcessLister,
        identity: IdentityResolver,
        page_size: u64,
        /// `PSAPI_WORKING_SET_INFORMATION`: entry count followed by the entries.
        ws_buf: Vec<usize>,
        name_buf: Vec<u16>,
        /// See [`WorkingSetScan::share_counts_exact`].
        share_counts_exact: bool,
        /// Pages read for hashing their contents.
        read_buf: Vec<u64>,
    }

    impl WorkingSetCollector {
        pub fn new() -> anyhow::Result<Self> {
            // The kernel reports real share counts of pagefile-backed pages only to
            // callers that can enable SeDebugPrivilege (administrators).
            let elevated = enable_debug_privilege();
            if elevated {
                tracing::info!("SeDebugPrivilege enabled; scanning all processes");
            } else {
                tracing::info!("not elevated; only the current user's processes are scanned");
            }
            let mut info = SYSTEM_INFO::default();
            // SAFETY: `info` is a valid, writable SYSTEM_INFO.
            unsafe { GetSystemInfo(&mut info) };
            Ok(Self {
                lister: ProcessLister::default(),
                identity: IdentityResolver::new(),
                page_size: u64::from(info.dwPageSize),
                ws_buf: Vec::new(),
                name_buf: vec![0; 1024],
                share_counts_exact: elevated,
                read_buf: Vec::new(),
            })
        }

        pub fn scan(&mut self) -> anyhow::Result<WorkingSetScan> {
            let start = Instant::now();
            let mut files = FileTable::default();
            let mut entries = self.lister.entries()?;
            entries.retain(|p| p.memory.name != COMPRESSION_PROCESS);
            let infos = self.identity.identify(&entries);
            let mut processes = Vec::with_capacity(entries.len());
            // Addresses of each process's `anonymous_pages`.
            let mut anonymous_vas = Vec::with_capacity(entries.len());
            for (p, info) in entries.into_iter().zip(infos) {
                let (pages, vas) = match self.scan_process(info.pid, &mut files) {
                    Ok((pages, vas)) => (Some(pages), vas),
                    Err(e) => {
                        tracing::trace!("cannot scan {} ({}): {e:#}", info.name, info.pid);
                        (None, Vec::new())
                    }
                };
                processes.push(ProcessScan {
                    info,
                    private_commit: p.memory.private_commit,
                    private_working_set: p.memory.private_working_set,
                    pages,
                });
                anonymous_vas.push(vas);
            }
            let mut scan = WorkingSetScan {
                page_size: self.page_size,
                files: files.paths,
                processes,
                share_counts_exact: self.share_counts_exact,
                duration: Default::default(),
            };
            self.hash_contents(&mut scan, &anonymous_vas);
            scan.duration = start.elapsed();
            Ok(scan)
        }

        /// Fills in the contents of the pages that need them; see
        /// [`pages_shared_across_apps`].
        fn hash_contents(&mut self, scan: &mut WorkingSetScan, anonymous_vas: &[Vec<usize>]) {
            let needed = pages_shared_across_apps(scan);
            let page_size = self.page_size as usize;
            for ((p, indices), all_vas) in scan.processes.iter_mut().zip(needed).zip(anonymous_vas)
            {
                let Some(pages) = p.pages.as_mut().filter(|_| !indices.is_empty()) else {
                    continue;
                };
                // SAFETY: OpenProcess has no memory-safety preconditions.
                let Ok(handle) = (unsafe { OpenProcess(PROCESS_VM_READ, false, p.info.pid) })
                else {
                    continue;
                };
                let handle = OwnedHandle(handle);
                let vas: Vec<usize> = indices.iter().map(|&i| all_vas[i]).collect();
                let hashes = hash_pages(handle.0, page_size, &vas, &mut self.read_buf);
                for (i, hash) in indices.into_iter().zip(hashes) {
                    pages.anonymous_pages[i].content = hash;
                }
            }
        }

        /// Scans one process's working set; also returns the addresses of its
        /// `anonymous_pages`, whose contents are not read yet.
        fn scan_process(
            &mut self,
            pid: u32,
            files: &mut FileTable,
        ) -> anyhow::Result<(PageScan, Vec<usize>)> {
            // SAFETY: OpenProcess has no memory-safety preconditions.
            let handle =
                unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
                    .context("OpenProcess")?;
            let handle = OwnedHandle(handle);
            let entries = query_working_set(handle.0, &mut self.ws_buf)?;
            // Entries hold the page address in their high bits; sorting by entry sorts
            // by address, so the pages of one region are visited consecutively and
            // each region is queried once.
            entries.sort_unstable();

            let page_mask = !(self.page_size as usize - 1);
            let mut scan = PageScan::default();
            let mut region: Option<Region> = None;
            let mut mapped_names: HashMap<usize, Option<u32>> = HashMap::new();
            let mut view_pages: HashMap<usize, usize> = HashMap::new();
            let mut anonymous_vas: Vec<usize> = Vec::new();
            for &e in entries.iter() {
                let va = e & page_mask;
                if !region.is_some_and(|r| r.contains(va)) {
                    region = query_region(handle.0, va).map(|mbi| {
                        let alloc = mbi.AllocationBase as usize;
                        let file = if mbi.Type == MEM_IMAGE || mbi.Type == MEM_MAPPED {
                            *mapped_names.entry(alloc).or_insert_with(|| {
                                mapped_file_name(handle.0, alloc, &mut self.name_buf)
                                    .map(|name| files.intern(name))
                            })
                        } else {
                            None
                        };
                        Region {
                            start: mbi.BaseAddress as usize,
                            end: mbi.BaseAddress as usize + mbi.RegionSize,
                            alloc,
                            region_type: mbi.Type,
                            file,
                        }
                    });
                }
                let kind = page_kind(region.map(|r| r.region_type), is_executable(e));
                if e & SHARED_BIT == 0 {
                    scan.private_pages[kind.index()] += 1;
                    continue;
                }
                let file_page = region.and_then(|r| {
                    let page = u32::try_from((va - r.alloc) as u64 / self.page_size).ok()?;
                    Some(FilePage {
                        file: r.file?,
                        page,
                    })
                });
                match file_page {
                    Some(page) => scan.file_pages.push(SharedFilePage { page, kind }),
                    None => {
                        // Pages of an unqueryable region get view size 0; they only
                        // match each other.
                        let (view_pages, page) = region.map_or((0, 0), |r| {
                            let view = *view_pages.entry(r.alloc).or_insert_with(|| {
                                allocation_size(handle.0, r.alloc) / self.page_size as usize
                            });
                            (view, (va - r.alloc) / self.page_size as usize)
                        });
                        anonymous_vas.push(va);
                        scan.anonymous_pages.push(AnonymousPage {
                            view_pages: u32::try_from(view_pages).unwrap_or(u32::MAX),
                            page: u32::try_from(page).unwrap_or(u32::MAX),
                            share_count: ((e >> SHARE_COUNT_SHIFT) & SHARE_COUNT_MASK) as u8,
                            // Read later, and only where needed; see `hash_contents`.
                            content: 0,
                        });
                    }
                }
            }
            // A file mapped twice at the same offset is one set of physical pages.
            scan.file_pages.sort_unstable_by_key(|p| p.page);
            scan.file_pages.dedup_by_key(|p| p.page);
            Ok((scan, anonymous_vas))
        }
    }

    /// Classifies a page by the type of its region and whether it is executable.
    fn page_kind(region_type: Option<PAGE_TYPE>, executable: bool) -> PageKind {
        match region_type {
            Some(t) if t == MEM_IMAGE && executable => PageKind::Code,
            Some(t) if t == MEM_IMAGE => PageKind::ImageData,
            Some(t) if t == MEM_MAPPED => PageKind::Mapped,
            _ if executable => PageKind::Jit,
            _ => PageKind::PrivateData,
        }
    }

    /// Whether a working-set entry's protection allows execution. The low three bits
    /// of the protection field are the memory manager's protection code:
    /// 2 = execute, 3 = execute/read, 6 = execute/read/write, 7 = execute/copy-on-write.
    fn is_executable(entry: usize) -> bool {
        matches!(entry & 0b111, 2 | 3 | 6 | 7)
    }

    #[derive(Clone, Copy)]
    struct Region {
        start: usize,
        end: usize,
        alloc: usize,
        region_type: PAGE_TYPE,
        file: Option<u32>,
    }

    impl Region {
        fn contains(&self, va: usize) -> bool {
            (self.start..self.end).contains(&va)
        }
    }

    /// Interns mapped-file paths into indices.
    #[derive(Default)]
    struct FileTable {
        paths: Vec<String>,
        index: HashMap<String, u32>,
    }

    impl FileTable {
        fn intern(&mut self, path: String) -> u32 {
            if let Some(&i) = self.index.get(&path) {
                return i;
            }
            let i = self.paths.len() as u32;
            self.paths.push(path.clone());
            self.index.insert(path, i);
            i
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by OpenProcess and is closed only here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// Fills `buf` with the process's working set and returns the entries.
    fn query_working_set(process: HANDLE, buf: &mut Vec<usize>) -> anyhow::Result<&mut [usize]> {
        if buf.len() < 2 {
            buf.resize(64 * 1024, 0);
        }
        loop {
            let bytes =
                u32::try_from(buf.len() * size_of::<usize>()).context("buffer too large")?;
            // SAFETY: `buf` is writable for `bytes` bytes and suitably aligned for
            // PSAPI_WORKING_SET_INFORMATION (a usize count followed by usize entries).
            match unsafe { QueryWorkingSet(process, buf.as_mut_ptr().cast(), bytes) } {
                Ok(()) => {
                    let n = buf[0].min(buf.len() - 1);
                    return Ok(&mut buf[1..1 + n]);
                }
                Err(e) if e.code() == ERROR_BAD_LENGTH.to_hresult() => {
                    // The count of entries is reported in the first word; leave
                    // headroom for pages faulted in before the next call.
                    let needed = buf[0];
                    buf.resize(needed + needed / 8 + 1024 + 1, 0);
                }
                Err(e) => return Err(e).context("QueryWorkingSet"),
            }
        }
    }

    fn query_region(process: HANDLE, va: usize) -> Option<MEMORY_BASIC_INFORMATION> {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `mbi` is a valid, writable MEMORY_BASIC_INFORMATION of the given size;
        // the address is only used as a lookup key in the target process.
        let written = unsafe {
            VirtualQueryEx(
                process,
                Some(va as *const c_void),
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (written != 0).then_some(mbi)
    }

    /// Most pages read with one `ReadProcessMemory` call. Each call has a high fixed
    /// cost (attaching to the target's address space), so consecutive pages are read
    /// together.
    const READ_RUN_PAGES: usize = 256;

    /// Hashes of the pages at `vas` (ascending), to tell views of different sections
    /// of the same size apart. Unreadable pages hash to 0.
    fn hash_pages(
        process: HANDLE,
        page_size: usize,
        vas: &[usize],
        buf: &mut Vec<u64>,
    ) -> Vec<u64> {
        let words = page_size / size_of::<u64>();
        let mut hashes = vec![0; vas.len()];
        let mut start = 0;
        while start < vas.len() {
            let mut end = start + 1;
            while end < vas.len()
                && end - start < READ_RUN_PAGES
                && vas[end] == vas[end - 1] + page_size
            {
                end += 1;
            }
            let run = &mut hashes[start..end];
            if read_memory(process, vas[start], run.len() * words, buf) {
                for (hash, data) in run.iter_mut().zip(buf.chunks_exact(words)) {
                    *hash = content_hash(data);
                }
            } else {
                // Part of the run may have left the working set; read page by page.
                for (hash, &va) in run.iter_mut().zip(&vas[start..end]) {
                    if read_memory(process, va, words, buf) {
                        *hash = content_hash(buf);
                    }
                }
            }
            start = end;
        }
        hashes
    }

    /// Reads `words` 64-bit words at `va` in `process` into `buf`.
    fn read_memory(process: HANDLE, va: usize, words: usize, buf: &mut Vec<u64>) -> bool {
        buf.resize(words, 0);
        // SAFETY: `buf` is writable for `words` words; the address is only read in
        // the target process, and a failed or partial read is reported as an error.
        unsafe {
            ReadProcessMemory(
                process,
                va as *const c_void,
                buf.as_mut_ptr().cast(),
                words * size_of::<u64>(),
                None,
            )
        }
        .is_ok()
    }

    /// Not cryptographic: a collision only makes two views look alike. Four
    /// independent FNV-1a lanes, so the multiplications do not wait on each other.
    fn content_hash(words: &[u64]) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut lanes = [0xcbf2_9ce4_8422_2325u64; 4];
        for chunk in words.as_chunks::<4>().0 {
            for (lane, &w) in lanes.iter_mut().zip(chunk) {
                *lane = (*lane ^ w).wrapping_mul(PRIME);
            }
        }
        lanes
            .iter()
            .fold(0, |h: u64, &lane| {
                (h.rotate_left(17) ^ lane).wrapping_mul(PRIME)
            })
            // 0 stands for unreadable.
            .max(1)
    }

    /// Size of the allocation (for a mapped view, the whole view) starting at `base`.
    fn allocation_size(process: HANDLE, base: usize) -> usize {
        let mut size = 0;
        while let Some(mbi) = query_region(process, base + size) {
            if mbi.AllocationBase as usize != base || mbi.RegionSize == 0 {
                break;
            }
            size += mbi.RegionSize;
        }
        size
    }

    fn mapped_file_name(process: HANDLE, address: usize, buf: &mut [u16]) -> Option<String> {
        // SAFETY: `buf` is a valid writable slice; the address is only used as a lookup
        // key in the target process.
        let len = unsafe { GetMappedFileNameW(process, address as *const c_void, buf) } as usize;
        (len != 0).then(|| String::from_utf16_lossy(&buf[..len.min(buf.len())]))
    }

    /// Enables SeDebugPrivilege if the token has it (elevated administrators).
    fn enable_debug_privilege() -> bool {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid out-pointer.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
        }
        .is_err()
        {
            return false;
        }
        let token = OwnedHandle(token);
        let mut luid = LUID::default();
        // SAFETY: SE_DEBUG_NAME is a static NUL-terminated string; `luid` is a valid
        // out-pointer.
        if unsafe { LookupPrivilegeValueW(None, SE_DEBUG_NAME, &mut luid) }.is_err() {
            return false;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: `token` is open with TOKEN_ADJUST_PRIVILEGES and `privileges` is a
        // valid TOKEN_PRIVILEGES; no previous state is requested.
        let adjusted =
            unsafe { AdjustTokenPrivileges(token.0, false, Some(&privileges), 0, None, None) };
        // AdjustTokenPrivileges succeeds even when the token lacks the privilege; that
        // case is only reported through the last error.
        // SAFETY: GetLastError has no preconditions.
        adjusted.is_ok() && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Memory::MEM_PRIVATE;

        #[test]
        fn classifies_pages() {
            assert_eq!(page_kind(Some(MEM_IMAGE), true), PageKind::Code);
            assert_eq!(page_kind(Some(MEM_IMAGE), false), PageKind::ImageData);
            assert_eq!(page_kind(Some(MEM_MAPPED), false), PageKind::Mapped);
            assert_eq!(page_kind(Some(MEM_PRIVATE), true), PageKind::Jit);
            assert_eq!(page_kind(Some(MEM_PRIVATE), false), PageKind::PrivateData);
            assert_eq!(page_kind(None, false), PageKind::PrivateData);
        }

        #[test]
        fn decodes_executable_protection() {
            // Bits 0..=4 are the protection; higher bits must not matter.
            assert!(is_executable(0x7ff0_1000 | 3));
            assert!(is_executable(6));
            assert!(!is_executable(0x7ff0_1000 | 4));
            assert!(!is_executable(1));
        }

        #[test]
        fn scans_own_process() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let scan = collector.scan().expect("scan");
            let me = scan
                .processes
                .iter()
                .find(|p| p.info.pid == std::process::id())
                .expect("own process listed");
            let pages = me.pages.as_ref().expect("own process is accessible");
            assert!(pages.private_pages[PageKind::PrivateData.index()] > 0);
            assert!(pages.file_pages.iter().any(|p| p.kind == PageKind::Code));
            // Every process maps ntdll.dll and has some of it resident.
            assert!(pages
                .file_pages
                .iter()
                .any(|p| scan.files[p.page.file as usize]
                    .to_lowercase()
                    .ends_with("\\ntdll.dll")));
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use rwpi_core::attribution::WorkingSetScan;

    pub struct WorkingSetCollector;

    impl WorkingSetCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("working-set scanning is only available on Windows")
        }

        pub fn scan(&mut self) -> anyhow::Result<WorkingSetScan> {
            anyhow::bail!("working-set scanning is only available on Windows")
        }
    }
}
