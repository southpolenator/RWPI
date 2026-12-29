//! The kernel's memory (see `model::kernel`): pool use by tag
//! (`SystemPoolTagInformation`, class 22), which driver files contain each tag,
//! and, with administrator rights, the physical page database
//! (`SystemSuperfetchInformation`, class 79, as RAMMap reads it) with the
//! large pool allocations (`SystemBigPoolInformation`, class 66) and the
//! drivers' load addresses, which Windows reports only to administrators.

#[cfg(windows)]
pub(crate) use imp::query as query_system;
#[cfg(windows)]
pub use imp::KernelCollector;

/// Nothing to read without Windows.
#[cfg(not(windows))]
#[derive(Default)]
pub struct KernelCollector;

#[cfg(not(windows))]
impl KernelCollector {
    pub fn read(&mut self, _elevated: bool) -> anyhow::Result<crate::model::kernel::KernelMemory> {
        anyhow::bail!("kernel memory is only available on Windows")
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::hash::BuildHasherDefault;
    use std::mem::size_of;
    use std::time::Instant;

    use anyhow::{bail, Context};
    use windows::core::{w, PCWSTR};
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID, NTSTATUS,
        STATUS_INFO_LENGTH_MISMATCH,
    };
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED,
        TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::ProcessStatus::{GetPerformanceInfo, PERFORMANCE_INFORMATION};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    use crate::collectors::drivers::{self, DriverFiles, FileStamp};
    use crate::model::drivers::Driver;
    use crate::model::hash::FastHasher;
    use crate::model::kernel::{
        BigPoolTag, ImagePages, KernelMemory, KernelPages, PoolTag, UsePages, USE_PAGED_POOL,
        USE_SYSTEM_PTE,
    };

    const POOL_TAG_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(22);
    const BIG_POOL_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(66);
    const SUPERFETCH_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(79);
    const PAGE: u64 = 4096;
    const KERNEL_SPACE: u64 = 0xFFFF_8000_0000_0000;

    /// Reads the kernel's memory; keeps what it read from driver files (their
    /// version resources, which tags they contain) to read only new or changed
    /// files next time.
    #[derive(Default)]
    pub struct KernelCollector {
        files: DriverFiles,
        tags: TagFiles,
    }

    impl KernelCollector {
        /// The drivers, pool use by tag with the drivers whose files contain
        /// each tag, and, `elevated` (this process has administrator rights),
        /// the physical pages. The first call reads every driver file (~1.3 s),
        /// later ones only new or changed files (~35 ms), so it belongs on a
        /// worker thread; the page database adds ~1.3 s.
        pub fn read(&mut self, elevated: bool) -> anyhow::Result<KernelMemory> {
            let drivers = drivers::loaded(&mut self.files)?;
            let tags = pool_tags()?;
            let start = Instant::now();
            let mut unreadable = Vec::new();
            let (found_in, found_in_code) =
                self.tags.find(&drivers.drivers, &tags, &mut unreadable);
            tracing::debug!("pool tag owners searched in {:?}", start.elapsed());
            let (paged_total, nonpaged_total) = pool_totals();
            let (pages, pages_missing) = if elevated {
                match kernel_pages() {
                    Ok(pages) => (Some(pages), None),
                    Err(e) => (None, Some(format!("{e:#}"))),
                }
            } else {
                (None, Some("needs administrator rights".into()))
            };
            Ok(KernelMemory {
                drivers,
                tags,
                found_in,
                found_in_code,
                unreadable,
                paged_total,
                nonpaged_total,
                pages,
                pages_missing,
            })
        }
    }
    type TagSet = HashSet<u32, BuildHasherDefault<FastHasher>>;

    /// Which tags each driver file contains, of those searched for so far.
    #[derive(Default)]
    struct TagFiles {
        files: HashMap<String, FileTags>,
    }

    struct FileTags {
        stamp: FileStamp,
        searched: TagSet,
        found: Found,
    }

    /// Tags found in a file.
    #[derive(Default)]
    struct Found {
        /// As the operand of an instruction that loads a constant (see
        /// [`tags_in`]): how code passes a tag to the allocator.
        in_code: TagSet,
        /// Anywhere, `in_code` included.
        anywhere: TagSet,
    }

    impl TagFiles {
        /// For each tag, the load orders of the drivers whose file contains
        /// it as an instruction operand, or, if none does, anywhere; and which
        /// of the two it was. `None` when no driver file could be read. A file
        /// is read again only when it changed or tags it was not searched for
        /// appeared.
        fn find(
            &mut self,
            drivers: &[Driver],
            tags: &[PoolTag],
            unreadable: &mut Vec<u16>,
        ) -> (Vec<Option<Vec<u16>>>, Vec<bool>) {
            let wanted: TagSet = tags.iter().map(|t| u32::from_le_bytes(t.tag)).collect();
            let mut in_code: HashMap<u32, Vec<u16>> = HashMap::new();
            let mut anywhere: HashMap<u32, Vec<u16>> = HashMap::new();
            let mut searched_any = false;
            for driver in drivers {
                let Some(stamp) = FileStamp::of(&driver.path) else {
                    unreadable.push(driver.load_order);
                    continue;
                };
                let entry = self
                    .files
                    .get_mut(&driver.path)
                    .filter(|e| e.stamp == stamp);
                let entry = match entry {
                    Some(e) => e,
                    None => {
                        self.files.insert(
                            driver.path.clone(),
                            FileTags {
                                stamp,
                                searched: TagSet::default(),
                                found: Found::default(),
                            },
                        );
                        self.files
                            .get_mut(&driver.path)
                            .expect("inserted just above")
                    }
                };
                let missing: TagSet = wanted.difference(&entry.searched).copied().collect();
                if !missing.is_empty() {
                    let Ok(bytes) = std::fs::read(&driver.path) else {
                        unreadable.push(driver.load_order);
                        continue;
                    };
                    let found = tags_in(&bytes, &missing);
                    entry.found.in_code.extend(found.in_code);
                    entry.found.anywhere.extend(found.anywhere);
                    entry.searched.extend(missing);
                }
                searched_any = true;
                for tag in entry.found.in_code.intersection(&wanted) {
                    in_code.entry(*tag).or_default().push(driver.load_order);
                }
                for tag in entry.found.anywhere.intersection(&wanted) {
                    anywhere.entry(*tag).or_default().push(driver.load_order);
                }
            }
            self.files
                .retain(|path, _| drivers.iter().any(|d| &d.path == path));
            tags.iter()
                .map(|t| {
                    let tag = u32::from_le_bytes(t.tag);
                    match (in_code.get(&tag), searched_any) {
                        (Some(files), _) => (Some(files.clone()), true),
                        (None, true) => {
                            (Some(anywhere.get(&tag).cloned().unwrap_or_default()), false)
                        }
                        (None, false) => (None, false),
                    }
                })
                .unzip()
        }
    }

    /// Whether the bytes before position `i` of `bytes` are the start of an x64
    /// instruction that loads a 32-bit constant: `mov r32, imm32` (`B8`–`BF`,
    /// with or without a REX prefix: `mov r8d, 'tag'` passes a tag as the third
    /// argument, as `ExAllocatePool2` takes it, `mov edx, 'tag'` to
    /// `ExFreePoolWithTag`) or `mov dword ptr [rsp+disp], imm32` (`C7 44 24 d8`,
    /// `C7 84 24 d32`: arguments past the fourth).
    fn loads_constant(bytes: &[u8], i: usize) -> bool {
        let before = |n: usize| i.checked_sub(n).map(|j| bytes[j]);
        matches!(before(1), Some(0xB8..=0xBF))
            || (before(4) == Some(0xC7) && before(3) == Some(0x44) && before(2) == Some(0x24))
            || (before(7) == Some(0xC7) && before(6) == Some(0x84) && before(5) == Some(0x24))
    }

    /// The tags of `wanted` that occur in `bytes`: anywhere, and as a constant
    /// an instruction loads. A run-time tag can occur in an unrelated file by
    /// chance (a large driver's data, firmware it carries); preceded by such
    /// an instruction, about 1 in 30 as often.
    fn tags_in(bytes: &[u8], wanted: &TagSet) -> Found {
        tags_in_ranges(bytes, wanted, &code_ranges(bytes))
    }

    /// The byte ranges of a PE file's executable sections (as stored in the
    /// file); none when it is not a PE file. A driver's data (tables,
    /// firmware it carries) is outside them, so an instruction-like byte
    /// before a tag there means nothing.
    fn code_ranges(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
        const EXECUTE: u32 = 0x2000_0000; // IMAGE_SCN_MEM_EXECUTE
        let u16_at = |at: usize| {
            bytes
                .get(at..at + 2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
        };
        let u32_at = |at: usize| {
            bytes
                .get(at..at + 4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        };
        if bytes.get(..2) != Some(b"MZ") {
            return Vec::new();
        }
        let Some(pe) = u32_at(0x3C).map(|o| o as usize) else {
            return Vec::new();
        };
        if bytes.get(pe..pe + 4) != Some(b"PE\0\0") {
            return Vec::new();
        }
        let (Some(sections), Some(optional)) = (u16_at(pe + 6), u16_at(pe + 20)) else {
            return Vec::new();
        };
        let table = pe + 24 + usize::from(optional);
        (0..usize::from(sections))
            .filter_map(|i| {
                let s = table + i * 40;
                let (size, start, flags) = (u32_at(s + 16)?, u32_at(s + 20)?, u32_at(s + 36)?);
                let (start, end) = (start as usize, start as usize + size as usize);
                (flags & EXECUTE != 0 && end <= bytes.len()).then_some(start..end)
            })
            .collect()
    }

    /// [`tags_in`] with the executable ranges given.
    fn tags_in_ranges(bytes: &[u8], wanted: &TagSet, code: &[std::ops::Range<usize>]) -> Found {
        let mut first = [false; 256];
        for tag in wanted {
            first[(tag & 0xFF) as usize] = true;
        }
        let mut found = Found::default();
        for (i, &b) in bytes.iter().enumerate() {
            if !first[usize::from(b)] {
                continue;
            }
            let Some(window) = bytes.get(i..i + 4) else {
                break;
            };
            let value = u32::from_le_bytes([window[0], window[1], window[2], window[3]]);
            if wanted.contains(&value) {
                found.anywhere.insert(value);
                if loads_constant(bytes, i) && code.iter().any(|r| r.contains(&i)) {
                    found.in_code.insert(value);
                }
            }
        }
        found
    }

    /// `GetPerformanceInfo`'s pools: paged pool in RAM, non-paged pool, bytes.
    fn pool_totals() -> (u64, u64) {
        let mut perf = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `perf` is writable and its size is passed.
        if unsafe { GetPerformanceInfo(&mut perf, perf.cb) }.is_err() {
            return (0, 0);
        }
        let page = perf.PageSize as u64;
        (
            perf.KernelPaged as u64 * page,
            perf.KernelNonpaged as u64 * page,
        )
    }

    /// Calls `NtQuerySystemInformation(class)` with a buffer grown until the
    /// answer fits.
    pub(crate) fn query(class: SYSTEM_INFORMATION_CLASS) -> anyhow::Result<Vec<u64>> {
        let mut buf: Vec<u64> = vec![0; 32 * 1024];
        loop {
            let bytes = u32::try_from(buf.len() * 8).context("buffer too large")?;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `bytes` bytes; `needed` is an
            // out-pointer.
            let status = unsafe {
                NtQuerySystemInformation(class, buf.as_mut_ptr().cast(), bytes, &mut needed)
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                // The answer can grow between the calls: some room to spare.
                let want = (needed as usize).max(buf.len() * 8 * 2).div_ceil(8) + 4096;
                anyhow::ensure!(want < 1 << 28, "class {}: answer too large", class.0);
                buf.resize(want, 0);
                continue;
            }
            status
                .ok()
                .with_context(|| format!("NtQuerySystemInformation({})", class.0))?;
            return Ok(buf);
        }
    }

    /// Records of type `T` after a ULONG count, aligned to 8 (x64).
    fn records<T: Copy>(buf: &[u64]) -> Vec<T> {
        let Some(&head) = buf.first() else {
            return Vec::new();
        };
        let count = (head & 0xFFFF_FFFF) as usize;
        let max = (buf.len() * 8 - 8) / size_of::<T>();
        let base = buf.as_ptr().cast::<u8>();
        (0..count.min(max))
            .map(|i| {
                // SAFETY: record `i` lies within the buffer (bounded by `max`);
                // read_unaligned has no alignment requirement.
                unsafe {
                    base.add(8 + i * size_of::<T>())
                        .cast::<T>()
                        .read_unaligned()
                }
            })
            .collect()
    }

    /// `SYSTEM_POOLTAG` (x64).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PoolTagRecord {
        tag: [u8; 4],
        paged_allocs: u32,
        paged_frees: u32,
        paged_used: usize,
        nonpaged_allocs: u32,
        nonpaged_frees: u32,
        nonpaged_used: usize,
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<PoolTagRecord>() == 40);

    /// Pool use by tag; works unelevated (~0.5 ms for ~5,000 tags).
    fn pool_tags() -> anyhow::Result<Vec<PoolTag>> {
        let buf = query(POOL_TAG_INFORMATION)?;
        Ok(records::<PoolTagRecord>(&buf)
            .into_iter()
            .map(|r| PoolTag {
                tag: r.tag,
                paged: r.paged_used as u64,
                // Counters wrap; outstanding allocations are their difference.
                paged_allocations: u64::from(r.paged_allocs.wrapping_sub(r.paged_frees)),
                nonpaged: r.nonpaged_used as u64,
                nonpaged_allocations: u64::from(r.nonpaged_allocs.wrapping_sub(r.nonpaged_frees)),
            })
            .filter(|t| t.total() > 0 || t.allocations() > 0)
            .collect())
    }

    /// `SYSTEM_BIGPOOL_ENTRY`: the address's low bit says non-paged.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BigPoolEntry {
        address: usize,
        size: usize,
        tag: [u8; 4],
    }
    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<BigPoolEntry>() == 24);

    /// `SUPERFETCH_INFORMATION`.
    #[repr(C)]
    struct SuperfetchInformation {
        version: u32,
        magic: u32,
        class: u32,
        data: *mut u8,
        length: u32,
    }
    const SUPERFETCH_VERSION: u32 = 45;
    const SUPERFETCH_MAGIC: u32 = u32::from_le_bytes(*b"Chuk");
    const SUPERFETCH_PFN_QUERY: u32 = 6;
    const SUPERFETCH_MEMORY_RANGES_QUERY: u32 = 17;

    /// `MMPFN_IDENTITY`: `u1` holds the use (bits 0–3) and list (bits 4–6),
    /// `u2` the page's own kernel address for pool, system PTE and
    /// driver-locked pages (for file pages a file object or prototype PTE).
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PfnIdentity {
        u1: u64,
        page_frame_index: u64,
        u2: u64,
    }
    /// `PF_PFN_PRIO_REQUEST` up to its entries: version, flags, count and the
    /// 22 counters of `SYSTEM_MEMORY_LIST_INFORMATION`.
    const PFN_REQUEST_HEADER: usize = 4 + 4 + 8 + 22 * 8;
    const LIST_STANDBY: usize = 2;
    const LIST_MODIFIED: usize = 3;
    const LIST_ACTIVE: usize = 6;

    /// Enables a privilege the token has (administrators, LocalSystem);
    /// whether it is enabled.
    fn enable_privilege(name: PCWSTR) -> bool {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess is a pseudo-handle; `token` is an
        // out-pointer.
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
        let mut luid = LUID::default();
        // SAFETY: `name` is a static NUL-terminated string; `luid` is an
        // out-pointer.
        let found = unsafe { LookupPrivilegeValueW(None, name, &mut luid) }.is_ok();
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: the token is open for adjusting; `privileges` is valid. It
        // succeeds even when the token lacks the privilege, which only the
        // last error tells.
        let enabled = found
            && unsafe { AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None) }
                .is_ok()
            // SAFETY: no preconditions.
            && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED;
        // SAFETY: the token was opened above and is closed once.
        let _ = unsafe { CloseHandle(token) };
        enabled
    }

    /// One superfetch request on `data`.
    fn superfetch(class: u32, data: &mut [u64]) -> NTSTATUS {
        let mut info = SuperfetchInformation {
            version: SUPERFETCH_VERSION,
            magic: SUPERFETCH_MAGIC,
            class,
            data: data.as_mut_ptr().cast(),
            length: u32::try_from(data.len() * 8).unwrap_or(u32::MAX),
        };
        let mut needed = 0u32;
        // SAFETY: `info` points at `data`, writable for `length` bytes (at
        // most; a larger buffer is described as smaller).
        unsafe {
            NtQuerySystemInformation(
                SUPERFETCH_INFORMATION,
                (&mut info as *mut SuperfetchInformation).cast(),
                size_of::<SuperfetchInformation>() as u32,
                &mut needed,
            )
        }
    }

    /// The physical memory ranges: (first page, page count).
    fn memory_ranges() -> anyhow::Result<Vec<(u64, u64)>> {
        let mut data = vec![0u64; 16 * 1024];
        // Version 2: { Version, Flags, RangeCount, (pad), ranges }.
        data[0] = 2;
        if superfetch(SUPERFETCH_MEMORY_RANGES_QUERY, &mut data).is_ok() {
            let count = ((data[1] & 0xFFFF_FFFF) as usize).min((data.len() - 2) / 2);
            return Ok((0..count)
                .map(|i| (data[2 + 2 * i], data[3 + 2 * i]))
                .collect());
        }
        // Version 1 (older Windows): { Version, RangeCount, ranges }.
        data.fill(0);
        data[0] = 1;
        superfetch(SUPERFETCH_MEMORY_RANGES_QUERY, &mut data)
            .ok()
            .context("SuperfetchMemoryRangesQuery")?;
        let count = ((data[0] >> 32) as usize).min((data.len() - 1) / 2);
        Ok((0..count)
            .map(|i| (data[1 + 2 * i], data[2 + 2 * i]))
            .collect())
    }

    /// The entry of `list` (sorted by start, not overlapping) whose range
    /// holds `va`.
    fn find<T>(list: &[(u64, u64, T)], va: u64) -> Option<usize> {
        let i = list.partition_point(|e| e.0 <= va);
        (i > 0 && va < list[i - 1].1).then(|| i - 1)
    }

    /// Address ranges (start, end) of allocations, with their tag.
    type TaggedRanges = Vec<(u64, u64, [u8; 4])>;

    /// Large allocations by tag, and the address ranges of the paged ones whose
    /// address is known, sorted, to find their pages in the page database.
    fn big_pool(big: &[BigPoolEntry]) -> (HashMap<[u8; 4], BigPoolTag>, TaggedRanges) {
        let mut tags: HashMap<[u8; 4], BigPoolTag> = HashMap::new();
        let mut paged: TaggedRanges = Vec::new();
        for b in big {
            let entry = tags.entry(b.tag).or_insert_with(|| BigPoolTag {
                tag: b.tag,
                ..Default::default()
            });
            // A large allocation takes whole pages: counted so, its pages in RAM
            // never exceed it.
            let pages = (b.size as u64).next_multiple_of(PAGE);
            if b.address & 1 == 1 {
                entry.nonpaged_allocated += pages;
            } else {
                entry.paged_allocated += pages;
                let address = b.address as u64;
                if address != 0 {
                    paged.push((address, address + b.size as u64, b.tag));
                }
            }
        }
        paged.sort();
        (tags, paged)
    }

    /// Reads the physical page database: pages by use and list, each driver
    /// image's pages in RAM, each tag's large allocations and their pages in
    /// RAM. Needs administrator rights (`SeProfileSingleProcessPrivilege` for
    /// the page database, `SeDebugPrivilege` for kernel addresses); ~1.3 s
    /// for 32 GB of RAM.
    fn kernel_pages() -> anyhow::Result<KernelPages> {
        let start = Instant::now();
        anyhow::ensure!(
            enable_privilege(w!("SeProfileSingleProcessPrivilege")),
            "SeProfileSingleProcessPrivilege could not be enabled"
        );
        anyhow::ensure!(
            enable_privilege(w!("SeDebugPrivilege")),
            "SeDebugPrivilege could not be enabled"
        );
        let modules = drivers::modules()?;
        let mut images: Vec<(u64, u64, usize)> = modules
            .iter()
            .enumerate()
            .filter(|(_, m)| m.base != 0)
            .map(|(i, m)| (m.base, m.base + m.size, i))
            .collect();
        anyhow::ensure!(!images.is_empty(), "driver addresses are hidden");
        images.sort();
        let big: Vec<BigPoolEntry> = records(&query(BIG_POOL_INFORMATION)?);
        let (big_tags, paged_big) = big_pool(&big);
        anyhow::ensure!(
            big.is_empty() || !paged_big.is_empty(),
            "large pool allocations' addresses are hidden"
        );

        let ranges = memory_ranges()?;
        const CHUNK: usize = 64 * 1024;
        let words = (PFN_REQUEST_HEADER + CHUNK * size_of::<PfnIdentity>()).div_ceil(8);
        let mut buf = vec![0u64; words];
        let mut by_use = [[0u64; 8]; 16];
        let mut per_image = vec![0u64; modules.len()];
        let mut per_tag: HashMap<[u8; 4], u64> = HashMap::new();
        let mut total = 0u64;
        for &(first, count) in &ranges {
            total += count;
            let mut pfn = first;
            while pfn < first + count {
                let n = CHUNK.min((first + count - pfn) as usize);
                buf.fill(0);
                let base = buf.as_mut_ptr().cast::<u8>();
                // SAFETY: `buf` holds the header and `CHUNK` ≥ `n` entries; every
                // write stays within it.
                unsafe {
                    base.cast::<u32>().write(1); // Version
                    base.add(4).cast::<u32>().write(1); // RequestFlags
                    base.add(8).cast::<u64>().write(n as u64);
                    for i in 0..n {
                        base.add(PFN_REQUEST_HEADER + i * size_of::<PfnIdentity>())
                            .cast::<PfnIdentity>()
                            .write_unaligned(PfnIdentity {
                                page_frame_index: pfn + i as u64,
                                ..Default::default()
                            });
                    }
                }
                let used = (PFN_REQUEST_HEADER + n * size_of::<PfnIdentity>()).div_ceil(8);
                let status = superfetch(SUPERFETCH_PFN_QUERY, &mut buf[..used]);
                if status.is_err() {
                    bail!("SuperfetchPfnQuery at page {pfn}: {status:?}");
                }
                for i in 0..n {
                    // SAFETY: entry `i` lies within the request written above.
                    let e = unsafe {
                        buf.as_ptr()
                            .cast::<u8>()
                            .add(PFN_REQUEST_HEADER + i * size_of::<PfnIdentity>())
                            .cast::<PfnIdentity>()
                            .read_unaligned()
                    };
                    let page_use = (e.u1 & 0xF) as usize;
                    let list = ((e.u1 >> 4) & 0x7) as usize;
                    by_use[page_use][list] += 1;
                    if list != LIST_ACTIVE || e.u2 < KERNEL_SPACE {
                        continue;
                    }
                    // Only these uses keep the page's own address in u2.
                    match page_use as u8 {
                        USE_SYSTEM_PTE => {
                            if let Some(i) = find(&images, e.u2) {
                                per_image[images[i].2] += 1;
                            }
                        }
                        USE_PAGED_POOL => {
                            if let Some(i) = find(&paged_big, e.u2) {
                                *per_tag.entry(paged_big[i].2).or_default() += 1;
                            }
                        }
                        _ => {}
                    }
                }
                pfn += n as u64;
            }
        }
        let uses = by_use
            .iter()
            .enumerate()
            // Uses past the named ones too: one holds ~25 MB here.
            .filter(|(_, lists)| lists.iter().any(|&n| n > 0))
            .map(|(u, lists)| {
                let all: u64 = lists.iter().sum();
                let (active, standby, modified) = (
                    lists[LIST_ACTIVE],
                    lists[LIST_STANDBY],
                    lists[LIST_MODIFIED],
                );
                UsePages {
                    page_use: u as u8,
                    active: active * PAGE,
                    standby: standby * PAGE,
                    modified: modified * PAGE,
                    other: (all - active - standby - modified) * PAGE,
                }
            })
            .collect();
        let images = modules
            .iter()
            .zip(&per_image)
            .filter(|(_, &pages)| pages > 0)
            .map(|(m, &pages)| ImagePages {
                load_order: m.load_order,
                name: m.name.clone(),
                resident: pages * PAGE,
            })
            .collect();
        let big_pool = big_tags
            .into_values()
            .map(|mut b| {
                b.paged_resident = per_tag.get(&b.tag).copied().unwrap_or(0) * PAGE;
                b
            })
            .collect();
        Ok(KernelPages {
            total: total * PAGE,
            uses,
            images,
            big_pool,
            took_ms: start.elapsed().as_millis() as u64,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::collectors::elevation;
        use crate::collectors::privileged::{Host, Privileged};
        use crate::model::kernel::{Owner, USE_NONPAGED_POOL};

        #[test]
        fn finds_tags_anywhere_and_as_instruction_constants() {
            let abcd = u32::from_le_bytes(*b"Abcd");
            let zzzz = u32::from_le_bytes(*b"Zzzz");
            let wanted: TagSet = [abcd, zzzz].into_iter().collect();
            let found = tags_in(b"..xAbcdy..Abc", &wanted);
            assert_eq!(found.anywhere.len(), 1);
            assert!(found.anywhere.contains(&abcd));
            assert!(found.in_code.is_empty());
            // At the very end, and nothing past it.
            assert_eq!(tags_in(b"xxZzzz", &wanted).anywhere.len(), 1);
            assert!(tags_in(b"Zzz", &wanted).anywhere.is_empty());
            let all = |b: &[u8]| tags_in_ranges(b, &wanted, std::slice::from_ref(&(0..b.len())));
            // mov r8d, 'Abcd'; mov edx, 'Zzzz'.
            let code = [&[0x41, 0xB8][..], b"Abcd", &[0x90, 0xBA], b"Zzzz"].concat();
            assert_eq!(all(&code).in_code.len(), 2);
            // Outside the executable ranges: bytes only.
            assert!(
                tags_in_ranges(&code, &wanted, std::slice::from_ref(&(0..2)))
                    .in_code
                    .is_empty()
            );
            // mov dword ptr [rsp+20h], 'Abcd', with an 8- and a 32-bit offset.
            let code = [&[0xC7, 0x44, 0x24, 0x20][..], b"Abcd"].concat();
            assert!(all(&code).in_code.contains(&abcd));
            let code = [&[0xC7, 0x84, 0x24, 0x20, 0, 0, 0][..], b"Abcd"].concat();
            assert!(all(&code).in_code.contains(&abcd));
            // At the start of the file, with nothing before it.
            assert!(all(b"Abcd").in_code.is_empty());
        }

        /// The executable sections of a real driver file are found and lie
        /// within it; anything else has none.
        #[test]
        fn finds_the_executable_sections_of_a_driver() {
            let path = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
                + r"\System32\drivers\ntfs.sys";
            let bytes = std::fs::read(&path).expect("ntfs.sys");
            let code = code_ranges(&bytes);
            assert!(!code.is_empty());
            let total: usize = code.iter().map(|r| r.len()).sum();
            assert!(
                total > bytes.len() / 4 && total < bytes.len(),
                "{total} of {}",
                bytes.len()
            );
            assert!(code_ranges(b"MZ").is_empty());
            assert!(code_ranges(b"not a PE file at all").is_empty());
        }

        /// The live system: tags add up to about Windows' pool totals, most
        /// pool is in tags found in some driver's file, and searching again
        /// with what was found before gives the same owners.
        #[test]
        fn reads_pool_tags_and_their_owners() {
            // Through a host, as the app and the service read it.
            let host = Host::new();
            let mut privileged = host.client();
            let start = Instant::now();
            let first = privileged.kernel_memory().expect("kernel memory");
            let first_took = start.elapsed();
            // Another client of the host finds what the first one read.
            let mut other = host.client();
            let start = Instant::now();
            let again = other.kernel_memory().expect("kernel memory");
            eprintln!("first {first_took:?}, again {:?}", start.elapsed());
            let (paged, nonpaged) = first.tag_totals();
            eprintln!(
                "{} tags: paged {paged} (Windows {}), non-paged {nonpaged} (Windows {})",
                first.tags.len(),
                first.paged_total,
                first.nonpaged_total
            );
            assert!(first.tags.len() > 100);
            // Non-paged pool is all in RAM: the tags account for it, within
            // what changes between the two readings and the allocator's own
            // pages.
            let ratio = nonpaged as f64 / first.nonpaged_total as f64;
            assert!(
                (0.8..1.1).contains(&ratio),
                "non-paged by tags / total {ratio}"
            );
            let rows = first.tag_rows();
            let mut kinds: HashMap<String, (u64, usize)> = HashMap::new();
            for r in &rows {
                let how = if r.in_code { "code" } else { "bytes" };
                let kind = match r.owner {
                    Owner::Driver(_) => "one driver",
                    Owner::Likely(_) => "likely",
                    Owner::Company { .. } => "one company",
                    Owner::Several(_) => "several",
                    Owner::NotFound => "not found",
                    Owner::Unknown => "not searched",
                };
                let e = kinds.entry(format!("{kind} ({how})")).or_default();
                e.0 += r.tag.total();
                e.1 += 1;
            }
            eprintln!("pool by owner: {kinds:?}");
            let mut weak: Vec<_> = rows
                .iter()
                .filter(|r| !r.in_code && matches!(r.owner, Owner::Driver(_)))
                .collect();
            weak.sort_by_key(|r| std::cmp::Reverse(r.tag.total()));
            for r in weak.iter().take(25) {
                eprintln!(
                    "  bytes only: {} {} {} {:?}",
                    r.tag.name(),
                    r.tag.total(),
                    r.owner.label(),
                    r.description
                );
            }
            let mut top: Vec<_> = rows
                .iter()
                .filter(|r| matches!(r.owner, Owner::Several(_)))
                .collect();
            top.sort_by_key(|r| std::cmp::Reverse(r.tag.total()));
            for r in top.iter().take(12) {
                eprintln!(
                    "  several: {} {} {}",
                    r.tag.name(),
                    r.tag.total(),
                    r.owner.label()
                );
            }
            // Owners searched afresh equal those kept.
            let fresh = KernelCollector::default()
                .read(elevation::is_elevated())
                .expect("kernel memory");
            let owners = |m: &KernelMemory| -> HashMap<[u8; 4], Option<Vec<u16>>> {
                m.tags
                    .iter()
                    .zip(&m.found_in)
                    .map(|(t, f)| (t.tag, f.clone()))
                    .collect()
            };
            let (kept, fresh) = (owners(&again), owners(&fresh));
            let mut compared = 0;
            for (tag, found) in &kept {
                if let Some(f) = fresh.get(tag) {
                    assert_eq!(found, f, "{}", crate::model::kernel::tag_name(*tag));
                    compared += 1;
                }
            }
            assert!(compared > 100);
            assert_eq!(first.pages.is_some(), elevation::is_elevated());
        }

        /// Elevated: the page database's pool pages match Windows' pool
        /// totals, driver images are found, and large paged allocations are
        /// never more resident than allocated.
        #[test]
        fn reads_the_page_database_when_elevated() {
            if !elevation::is_elevated() {
                eprintln!("skipped: needs administrator rights");
                return;
            }
            let pages = kernel_pages().expect("page database");
            let (paged_committed, nonpaged) = pool_totals();
            eprintln!(
                "read in {} ms; paged pool {} vs {paged_committed} committed, non-paged {} vs {nonpaged}, images {}",
                pages.took_ms,
                pages.active(USE_PAGED_POOL),
                pages.active(USE_NONPAGED_POOL),
                pages.images_resident()
            );
            // The page scan and GetPerformanceInfo are separate readings.
            // On the hosted VM the scan counted 37 MiB more than the 213 MiB
            // reported pool. Bound that excess even for small pools.
            let active = pages.active(USE_NONPAGED_POOL);
            let tolerance = nonpaged * 15 / 100;
            assert!(nonpaged > 0 && active >= nonpaged - tolerance);
            assert!(active <= nonpaged + tolerance.max(64 * 1024 * 1024));
            // Committed paged pool is in RAM or paged out: never less than the
            // pages in RAM.
            assert!(pages.active(USE_PAGED_POOL) <= paged_committed + paged_committed / 20);
            assert!(pages.images.len() > 50);
            assert!(pages.images.iter().any(|i| i.load_order == 0));
            for b in &pages.big_pool {
                assert!(
                    b.paged_resident <= b.paged_allocated,
                    "{:?}: {} resident of {} allocated",
                    String::from_utf8_lossy(&b.tag),
                    b.paged_resident,
                    b.paged_allocated
                );
            }
        }

        /// Each large allocation counts in whole pages, so a tag's pages in RAM
        /// never exceed its allocations: two of 5,000 bytes take four pages, not
        /// the three that their 10,000 bytes rounded once would be. Non-paged
        /// ones are told by the address's low bit, and paged ones without an
        /// address (unelevated) have no range to look pages up in.
        #[test]
        fn large_allocations_count_in_whole_pages() {
            let entry = |address: usize, size: usize, tag: &[u8; 4]| BigPoolEntry {
                address,
                size,
                tag: *tag,
            };
            let base = 0xffff_9000_0000_0000_usize;
            let (tags, paged) = big_pool(&[
                entry(base + 0x10_000, 5_000, b"Two "),
                entry(base, 5_000, b"Two "),
                entry(base + 0x20_001, 100, b"NonP"),
                entry(0, 8_192, b"Hide"),
            ]);
            let page = PAGE as usize;
            assert_eq!(tags[b"Two "].paged_allocated, 4 * PAGE);
            assert_eq!(tags[b"Two "].nonpaged_allocated, 0);
            assert_eq!(tags[b"NonP"].nonpaged_allocated, PAGE);
            assert_eq!(tags[b"NonP"].paged_allocated, 0);
            assert_eq!(tags[b"Hide"].paged_allocated, 2 * PAGE);
            // Sorted by address, so `find` can search them; the hidden one and
            // the non-paged one are not there.
            assert_eq!(
                paged,
                [
                    (base as u64, (base + 5_000) as u64, *b"Two "),
                    (
                        (base + 0x10_000) as u64,
                        (base + 0x10_000 + 5_000) as u64,
                        *b"Two "
                    ),
                ]
            );
            // The second page of each, which holds the last 904 bytes, is found.
            assert!(find(&paged, (base + page) as u64).is_some());
            assert!(find(&paged, (base + 0x10_000 + page) as u64).is_some());
            assert!(find(&paged, (base + 2 * page) as u64).is_none());
        }

        /// The cost of each step of a kernel reading in this process: wall
        /// and processor time, memory held by the caches, the page database
        /// read's peak, the answer's size, and which driver files cannot be
        /// read and why. A measurement, not a check: run it unelevated,
        /// elevated and as LocalSystem with
        /// `cargo test --release -p rwpi-data measure_kernel_costs -- --ignored --nocapture --test-threads=1`.
        #[test]
        #[ignore = "measurement; prints costs"]
        fn measure_kernel_costs() {
            use std::os::windows::fs::OpenOptionsExt;
            use std::time::Duration;
            use windows::Win32::System::ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
            };
            use windows::Win32::System::Threading::GetProcessTimes;

            fn cpu() -> Duration {
                let (mut c, mut e, mut k, mut u) = Default::default();
                // SAFETY: the pseudo-handle of this process; out-pointers.
                unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) }
                    .expect("process times");
                let t = |f: windows::Win32::Foundation::FILETIME| {
                    (u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime)) * 100
                };
                Duration::from_nanos(t(k) + t(u))
            }
            /// Private commit now and at its peak, MB.
            fn commit() -> (f64, f64) {
                let mut m = PROCESS_MEMORY_COUNTERS::default();
                // SAFETY: the pseudo-handle of this process; `m` is the size given.
                unsafe {
                    GetProcessMemoryInfo(
                        GetCurrentProcess(),
                        &mut m,
                        size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
                    )
                }
                .expect("memory counters");
                let mb = |b: usize| b as f64 / 1048576.;
                (mb(m.PagefileUsage), mb(m.PeakPagefileUsage))
            }
            /// Runs `f` `n` times: wall time per run (median) and processor
            /// time per run (average: times advance in 15.6 ms ticks).
            fn cost<T>(name: &str, n: u32, mut f: impl FnMut() -> T) -> T {
                let mut walls = Vec::new();
                let cpu_start = cpu();
                let mut last = None;
                for _ in 0..n {
                    let start = Instant::now();
                    last = Some(f());
                    walls.push(start.elapsed());
                }
                let cpu_per = (cpu() - cpu_start) / n;
                walls.sort();
                eprintln!(
                    "{name:<44} wall {:>9.2?} (max {:>9.2?})  cpu {:>9.2?}  x{n}",
                    walls[walls.len() / 2],
                    walls[walls.len() - 1],
                    cpu_per
                );
                last.expect("ran at least once")
            }

            eprintln!(
                "user {:?}, elevated {}",
                std::env::var("USERNAME"),
                elevation::is_elevated()
            );
            let (before, peak_before) = commit();
            eprintln!("commit at start {before:.1} MB (peak {peak_before:.1} MB)");

            // First, while the peak is still the test's own.
            if elevation::is_elevated() {
                let pages = cost("page database (kernel_pages), first", 1, || {
                    kernel_pages().expect("page database")
                });
                let (now, peak) = commit();
                eprintln!(
                    "  peak commit +{:.1} MB during the read, +{:.1} MB held after; {} pages",
                    peak - before,
                    now - before,
                    pages.total / PAGE
                );
                cost("page database (kernel_pages), again", 3, || {
                    kernel_pages().expect("page database")
                });
            }

            cost("modules (SystemModuleInformation)", 50, || {
                drivers::modules().expect("modules")
            });
            let tags = cost("pool tags (SystemPoolTagInformation)", 50, || {
                pool_tags().expect("pool tags")
            });
            cost("big pool (SystemBigPoolInformation)", 50, || {
                query(BIG_POOL_INFORMATION).expect("big pool")
            });
            cost("pool totals (GetPerformanceInfo)", 50, pool_totals);

            let (c0, _) = commit();
            let mut files = DriverFiles::default();
            let list = cost("driver list + version resources, first", 1, || {
                drivers::loaded(&mut files).expect("drivers")
            });
            cost("driver list + version resources, again", 10, || {
                drivers::loaded(&mut files).expect("drivers")
            });
            let (c1, _) = commit();
            let mut tag_files = TagFiles::default();
            cost("tag search in driver files, first", 1, || {
                tag_files.find(&list.drivers, &tags, &mut Vec::new())
            });
            cost("tag search in driver files, again", 10, || {
                tag_files.find(&list.drivers, &tags, &mut Vec::new())
            });
            let (c2, _) = commit();
            eprintln!(
                "  caches held: version resources {:.2} MB, tag search {:.2} MB",
                c1 - c0,
                c2 - c1
            );

            let host = Host::new();
            let mut privileged = host.client();
            let memory = cost("whole reading through a host, first", 1, || {
                privileged.kernel_memory().expect("kernel memory")
            });
            let mut other = host.client();
            cost("whole reading, another client", 3, || {
                other.kernel_memory().expect("kernel memory")
            });
            let mut pages_only = memory.clone();
            pages_only.pages = None;
            eprintln!(
                "answer size (postcard): whole {} KB, without the pages {} KB, pages {} KB",
                postcard::to_allocvec(&memory).expect("encode").len() / 1024,
                postcard::to_allocvec(&pages_only).expect("encode").len() / 1024,
                memory
                    .pages
                    .as_ref()
                    .map(|p| postcard::to_allocvec(p).expect("encode").len() / 1024)
                    .unwrap_or(0),
            );

            // Which files cannot be read, and whether backup semantics (which
            // pass file permissions, elevated) read them.
            let backup = elevation::is_elevated() && enable_privilege(w!("SeBackupPrivilege"));
            const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
            let mut unreadable = 0;
            for d in &list.drivers {
                let plain = std::fs::read(&d.path);
                let Err(e) = plain else { continue };
                unreadable += 1;
                let with_backup = backup.then(|| {
                    std::fs::OpenOptions::new()
                        .read(true)
                        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                        .open(&d.path)
                        .and_then(|mut f| {
                            let mut v = Vec::new();
                            std::io::Read::read_to_end(&mut f, &mut v).map(|_| v.len())
                        })
                });
                eprintln!(
                    "  unreadable {:<28} {:?} backup: {:?}  ({})",
                    d.name,
                    e.raw_os_error(),
                    with_backup.map(|r| r.map_err(|e| e.raw_os_error())),
                    d.path
                );
            }
            eprintln!(
                "{unreadable} of {} driver files unreadable",
                list.drivers.len()
            );
        }
    }
}
