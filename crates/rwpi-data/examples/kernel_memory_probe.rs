//! Experiment: what Windows tells user mode about the kernel's RAM, and whether
//! it can be split by driver.
//!
//! 1. Pool use by tag (`SystemPoolTagInformation`, class 22): allocated bytes
//!    per 4-letter tag, paged and non-paged, against the pool totals.
//! 2. Big pool allocations (`SystemBigPoolInformation`, class 66): tag, size
//!    and address of each large allocation.
//! 3. Which driver files contain each big tag (as `findstr /m` would): the
//!    usual way to find a tag's owner without the WDK's `pooltag.txt`.
//! 4. Elevated only: the physical page database (`SystemSuperfetchInformation`,
//!    class 79, `SuperfetchPfnQuery`, as RAMMap): every physical page's use and
//!    list, and for kernel pages their address, matched to driver images and big
//!    pool allocations: RAM resident per driver image and per tag.
//!
//! Run: `cargo run --release -p rwpi-data --example kernel_memory_probe`, once
//! unelevated and once as administrator.

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    imp::run()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::mem::size_of;
    use std::time::Instant;

    use anyhow::{bail, Context};
    use rwpi_data::collectors::{drivers, elevation};
    use rwpi_data::model::drivers::Driver;
    use rwpi_data::model::memory::format_bytes;
    use windows::core::PCWSTR;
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

    const POOL_TAG_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(22);
    const BIG_POOL_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(66);
    const SUPERFETCH_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(79);
    const PAGE: u64 = 4096;
    const KERNEL_SPACE: u64 = 0xFFFF_8000_0000_0000;

    /// `SYSTEM_POOLTAG` (x64).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct PoolTag {
        tag: [u8; 4],
        paged_allocs: u32,
        paged_frees: u32,
        paged_used: usize,
        nonpaged_allocs: u32,
        nonpaged_frees: u32,
        nonpaged_used: usize,
    }
    const _: () = assert!(size_of::<PoolTag>() == 40);

    /// `SYSTEM_BIGPOOL_ENTRY`: the address's low bit says non-paged.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct BigPoolEntry {
        address: usize,
        size: usize,
        tag: [u8; 4],
    }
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

    /// `MMPFN_IDENTITY`.
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct PfnIdentity {
        u1: u64,
        page_frame_index: u64,
        u2: u64,
    }
    /// `PF_PFN_PRIO_REQUEST` up to `PageData`: version, flags, count and the
    /// 22 counters of `SYSTEM_MEMORY_LIST_INFORMATION`.
    const PFN_REQUEST_HEADER: usize = 4 + 4 + 8 + 22 * 8;

    const USES: [&str; 12] = [
        "Process private",
        "File",
        "Pagefile mapped",
        "Page table",
        "Paged pool",
        "Non-paged pool",
        "System PTE",
        "Session private",
        "Metafile",
        "AWE",
        "Driver locked",
        "Kernel stack",
    ];
    const LISTS: [&str; 8] = [
        "Zero",
        "Free",
        "Standby",
        "Modified",
        "ModifiedNoWrite",
        "Bad",
        "Active",
        "Transition",
    ];

    pub fn run() -> anyhow::Result<()> {
        let elevated = elevation::is_elevated();
        println!("elevated: {elevated}");
        if elevated {
            for name in ["SeDebugPrivilege", "SeProfileSingleProcessPrivilege"] {
                println!("  {name} enabled: {}", enable_privilege(name));
            }
        }
        let perf = performance();
        println!(
            "GetPerformanceInfo: paged pool {}, non-paged pool {}, system cache {}",
            format_bytes(perf.KernelPaged as u64 * PAGE),
            format_bytes(perf.KernelNonpaged as u64 * PAGE),
            format_bytes(perf.SystemCache as u64 * PAGE)
        );

        println!("\n== 1. Pool tags ==");
        let tags = match pool_tags() {
            Ok(tags) => tags,
            Err(e) => {
                println!("pool tags: {e:#}");
                Vec::new()
            }
        };
        let paged: u64 = tags.iter().map(|t| t.paged_used as u64).sum();
        let nonpaged: u64 = tags.iter().map(|t| t.nonpaged_used as u64).sum();
        println!(
            "{} tags; paged {} (vs {}), non-paged {} (vs {})",
            tags.len(),
            format_bytes(paged),
            format_bytes(perf.KernelPaged as u64 * PAGE),
            format_bytes(nonpaged),
            format_bytes(perf.KernelNonpaged as u64 * PAGE)
        );
        let mut by_total = tags.clone();
        by_total.sort_by_key(|t| std::cmp::Reverse(t.paged_used + t.nonpaged_used));
        println!("top 25 tags:   paged      non-paged   allocations");
        for t in by_total.iter().take(25) {
            println!(
                "  {:6} {:>10} {:>10}   {}",
                tag_name(t.tag),
                format_bytes(t.paged_used as u64),
                format_bytes(t.nonpaged_used as u64),
                (t.paged_allocs - t.paged_frees) + (t.nonpaged_allocs - t.nonpaged_frees),
            );
        }
        let top20: u64 = by_total
            .iter()
            .take(20)
            .map(|t| (t.paged_used + t.nonpaged_used) as u64)
            .sum();
        println!(
            "top 20 tags hold {:.0}% of pool",
            top20 as f64 * 100. / (paged + nonpaged).max(1) as f64
        );

        println!("\n== 2. Big pool ==");
        let big = match big_pool() {
            Ok(big) => big,
            Err(e) => {
                println!("big pool: {e:#}");
                Vec::new()
            }
        };
        let with_address = big.iter().filter(|b| b.address & !1 != 0).count();
        let big_paged: u64 = big
            .iter()
            .filter(|b| b.address & 1 == 0)
            .map(|b| b.size as u64)
            .sum();
        let big_nonpaged: u64 = big
            .iter()
            .filter(|b| b.address & 1 == 1)
            .map(|b| b.size as u64)
            .sum();
        println!(
            "{} allocations, {} with an address; paged {}, non-paged {} ({:.0}% / {:.0}% of the tags' totals)",
            big.len(),
            with_address,
            format_bytes(big_paged),
            format_bytes(big_nonpaged),
            big_paged as f64 * 100. / paged.max(1) as f64,
            big_nonpaged as f64 * 100. / nonpaged.max(1) as f64
        );

        println!("\n== 3. Owners of the top tags (driver files containing the tag) ==");
        let list = drivers::loaded(&mut drivers::DriverFiles::default())?;
        println!(
            "{} drivers, addresses hidden: {}",
            list.drivers.len(),
            list.addresses_hidden()
        );
        let files: Vec<(&Driver, Vec<u8>)> = list
            .drivers
            .iter()
            .filter_map(|d| std::fs::read(&d.path).ok().map(|bytes| (d, bytes)))
            .collect();
        println!("{} driver files readable", files.len());
        for t in by_total.iter().take(20) {
            let owners: Vec<&str> = files
                .iter()
                .filter(|(_, bytes)| bytes.windows(4).any(|w| w == t.tag))
                .map(|(d, _)| d.name.as_str())
                .collect();
            let shown: Vec<&str> = owners.iter().take(6).copied().collect();
            println!(
                "  {:6} {:>10}  {} file(s): {}{}",
                tag_name(t.tag),
                format_bytes((t.paged_used + t.nonpaged_used) as u64),
                owners.len(),
                shown.join(", "),
                if owners.len() > shown.len() {
                    ", …"
                } else {
                    ""
                }
            );
        }

        println!("\n== 4. Physical pages ==");
        if !elevated {
            println!("needs administrator rights; skipped");
            return Ok(());
        }
        match physical_pages(&list.drivers, &big) {
            Ok(()) => {}
            Err(e) => println!("page database: {e:#}"),
        }
        Ok(())
    }

    fn tag_name(tag: [u8; 4]) -> String {
        tag.iter()
            .map(|&b| {
                if b.is_ascii_graphic() || b == b' ' {
                    b as char
                } else {
                    '?'
                }
            })
            .collect()
    }

    fn performance() -> PERFORMANCE_INFORMATION {
        let mut perf = PERFORMANCE_INFORMATION {
            cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
            ..Default::default()
        };
        // SAFETY: `perf` is writable and its size is passed.
        let _ = unsafe { GetPerformanceInfo(&mut perf, perf.cb) };
        perf
    }

    /// Calls `NtQuerySystemInformation(class)` with a growing buffer.
    fn query(class: SYSTEM_INFORMATION_CLASS) -> anyhow::Result<Vec<u64>> {
        let mut buf: Vec<u64> = vec![0; 64 * 1024];
        loop {
            let bytes = (buf.len() * 8) as u32;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `bytes` bytes.
            let status = unsafe {
                NtQuerySystemInformation(class, buf.as_mut_ptr().cast(), bytes, &mut needed)
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let want = (needed as usize).max(buf.len() * 16).div_ceil(8) + 4096;
                buf.resize(want, 0);
                continue;
            }
            status.ok().with_context(|| format!("class {}", class.0))?;
            return Ok(buf);
        }
    }

    /// Records after a ULONG count, aligned to 8.
    fn records<T: Copy>(buf: &[u64]) -> Vec<T> {
        let count = (buf[0] & 0xFFFF_FFFF) as usize;
        let max = (buf.len() * 8 - 8) / size_of::<T>();
        let base = buf.as_ptr().cast::<u8>();
        (0..count.min(max))
            .map(|i| {
                // SAFETY: record `i` is within the buffer (bounded by `max`).
                unsafe {
                    base.add(8 + i * size_of::<T>())
                        .cast::<T>()
                        .read_unaligned()
                }
            })
            .collect()
    }

    fn pool_tags() -> anyhow::Result<Vec<PoolTag>> {
        let start = Instant::now();
        let buf = query(POOL_TAG_INFORMATION)?;
        let tags = records(&buf);
        println!("query took {:?}", start.elapsed());
        Ok(tags)
    }

    fn big_pool() -> anyhow::Result<Vec<BigPoolEntry>> {
        let start = Instant::now();
        let buf = query(BIG_POOL_INFORMATION)?;
        let big = records(&buf);
        println!("query took {:?}", start.elapsed());
        Ok(big)
    }

    fn enable_privilege(name: &str) -> bool {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess is a pseudo-handle; `token` is an out-pointer.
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
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        let mut luid = LUID::default();
        // SAFETY: `wide` is NUL-terminated; `luid` is an out-pointer.
        let found = unsafe { LookupPrivilegeValueW(None, PCWSTR(wide.as_ptr()), &mut luid) };
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: the token is open for adjusting; `privileges` is valid.
        let ok = found.is_ok()
            && unsafe { AdjustTokenPrivileges(token, false, Some(&privileges), 0, None, None) }
                .is_ok()
            // SAFETY: no preconditions.
            && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED;
        // SAFETY: the token was opened above.
        let _ = unsafe { CloseHandle(token) };
        ok
    }

    /// One superfetch request on `data`.
    fn superfetch(class: u32, data: &mut [u64]) -> NTSTATUS {
        let mut info = SuperfetchInformation {
            version: SUPERFETCH_VERSION,
            magic: SUPERFETCH_MAGIC,
            class,
            data: data.as_mut_ptr().cast(),
            length: (data.len() * 8) as u32,
        };
        let mut needed = 0u32;
        // SAFETY: `info` points at `data`, writable for `length` bytes.
        unsafe {
            NtQuerySystemInformation(
                SUPERFETCH_INFORMATION,
                (&mut info as *mut SuperfetchInformation).cast(),
                size_of::<SuperfetchInformation>() as u32,
                &mut needed,
            )
        }
    }

    /// The physical memory ranges, (first page, page count).
    fn memory_ranges() -> anyhow::Result<Vec<(u64, u64)>> {
        let mut data = vec![0u64; 16 * 1024];
        // Version 2: { Version, Flags, RangeCount, (pad), ranges }.
        data[0] = 2;
        let status = superfetch(SUPERFETCH_MEMORY_RANGES_QUERY, &mut data);
        if status.is_ok() {
            let count = (data[1] & 0xFFFF_FFFF) as usize;
            return Ok((0..count)
                .map(|i| (data[2 + 2 * i], data[3 + 2 * i]))
                .collect());
        }
        println!("ranges V2: {status:?}; trying V1");
        // Version 1: { Version, RangeCount, ranges }.
        data.fill(0);
        data[0] = 1;
        superfetch(SUPERFETCH_MEMORY_RANGES_QUERY, &mut data)
            .ok()
            .context("SuperfetchMemoryRangesQuery")?;
        let count = (data[0] >> 32) as usize;
        Ok((0..count)
            .map(|i| (data[1 + 2 * i], data[2 + 2 * i]))
            .collect())
    }

    /// The entry of `list` (sorted by start) whose range holds `va`.
    fn find<T>(list: &[(u64, u64, T)], va: u64) -> Option<usize> {
        let i = list.partition_point(|e| e.0 <= va);
        (i > 0 && va < list[i - 1].1).then(|| i - 1)
    }

    fn physical_pages(drivers: &[Driver], big: &[BigPoolEntry]) -> anyhow::Result<()> {
        let start = Instant::now();
        let ranges = memory_ranges()?;
        let total: u64 = ranges.iter().map(|r| r.1).sum();
        println!(
            "{} ranges, {} pages ({})",
            ranges.len(),
            total,
            format_bytes(total * PAGE)
        );
        // Driver images and big allocations by address, for lookups.
        let mut images: Vec<(u64, u64, &str)> = drivers
            .iter()
            .filter_map(|d| d.base.map(|b| (b, b + d.image_size, d.name.as_str())))
            .collect();
        images.sort();
        let image_area = (
            images.first().map_or(0, |i| i.0),
            images.iter().map(|i| i.1).max().unwrap_or(0),
        );
        let mut between_images = 0u64;
        let mut bigs: Vec<(u64, u64, [u8; 4])> = big
            .iter()
            .filter(|b| b.address & !1 != 0)
            .map(|b| {
                let a = (b.address & !1) as u64;
                (a, a + b.size as u64, b.tag)
            })
            .collect();
        bigs.sort();

        const CHUNK: usize = 64 * 1024;
        let words = (PFN_REQUEST_HEADER + CHUNK * size_of::<PfnIdentity>()).div_ceil(8);
        let mut buf = vec![0u64; words];
        let mut by_use_list = [[0u64; 8]; 16];
        // Per use: pages whose u2 is a kernel address, and in a driver image.
        let mut kernel_va = [0u64; 16];
        let mut in_image = [0u64; 16];
        let mut in_big = [0u64; 16];
        let mut per_driver: HashMap<&str, [u64; 16]> = HashMap::new();
        let mut per_big_tag: HashMap<[u8; 4], u64> = HashMap::new();
        let mut examples: HashMap<usize, Vec<(u64, u64, u64)>> = HashMap::new();
        for &(first, count) in &ranges {
            let mut pfn = first;
            while pfn < first + count {
                let n = CHUNK.min((first + count - pfn) as usize);
                buf.fill(0);
                // SAFETY: `buf` is large enough for the header and `n` entries;
                // the writes stay within it.
                let base = buf.as_mut_ptr().cast::<u8>();
                unsafe {
                    base.cast::<u32>().write(1); // Version
                    base.add(4).cast::<u32>().write(1); // RequestFlags: memory lists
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
                    // SAFETY: entry `i` is within the request written above.
                    let e = unsafe {
                        buf.as_ptr()
                            .cast::<u8>()
                            .add(PFN_REQUEST_HEADER + i * size_of::<PfnIdentity>())
                            .cast::<PfnIdentity>()
                            .read_unaligned()
                    };
                    let use_ = (e.u1 & 0xF) as usize;
                    let list = ((e.u1 >> 4) & 0x7) as usize;
                    by_use_list[use_][list] += 1;
                    if list != 6 {
                        continue;
                    }
                    let va = e.u2;
                    if va >= KERNEL_SPACE {
                        kernel_va[use_] += 1;
                        if let Some(d) = find(&images, va) {
                            in_image[use_] += 1;
                            per_driver.entry(images[d].2).or_default()[use_] += 1;
                        } else if use_ == 6 && (image_area.0..image_area.1).contains(&va) {
                            // Between the listed images: unlisted image pages?
                            between_images += 1;
                        }
                        // For file and pagefile-mapped pages the field is a file
                        // object or prototype PTE address, not the page's own.
                        let own_address = matches!(use_, 4 | 5 | 6 | 10);
                        if let Some(b) = find(&bigs, va).filter(|_| own_address) {
                            in_big[use_] += 1;
                            *per_big_tag.entry(bigs[b].2).or_default() += 1;
                        }
                    }
                    let ex = examples.entry(use_).or_default();
                    if ex.len() < 3 {
                        ex.push((e.page_frame_index, e.u1, e.u2));
                    }
                }
                pfn += n as u64;
            }
        }
        println!("page database read in {:?}", start.elapsed());
        println!("use              active     standby    modified   other   | active: kernel VA, in driver image, in big pool");
        for (u, &l) in by_use_list.iter().enumerate() {
            let name = USES
                .get(u)
                .map_or_else(|| format!("use {u}"), |n| n.to_string());
            let other: u64 = l.iter().sum::<u64>() - l[6] - l[2] - l[3];
            if l.iter().sum::<u64>() == 0 {
                continue;
            }
            println!(
                "  {:16} {:>10} {:>10} {:>10} {:>8} | {:>10} {:>10} {:>10}",
                name,
                format_bytes(l[6] * PAGE),
                format_bytes(l[2] * PAGE),
                format_bytes(l[3] * PAGE),
                format_bytes(other * PAGE),
                format_bytes(kernel_va[u] * PAGE),
                format_bytes(in_image[u] * PAGE),
                format_bytes(in_big[u] * PAGE),
            );
        }
        let _ = LISTS;
        println!(
            "System PTE pages in the image area ({:x}..{:x}) outside every listed image: {}",
            image_area.0,
            image_area.1,
            format_bytes(between_images * PAGE)
        );
        println!("examples (pfn, u1, u2) of active pages:");
        for (u, ex) in &examples {
            println!(
                "  {:16} {:x?}",
                USES.get(*u).copied().unwrap_or("(unnamed)"),
                ex
            );
        }
        let mut drivers: Vec<_> = per_driver.into_iter().collect();
        drivers.sort_by_key(|(_, uses)| std::cmp::Reverse(uses.iter().sum::<u64>()));
        let all: u64 = drivers.iter().map(|(_, u)| u.iter().sum::<u64>()).sum();
        println!(
            "resident in driver images: {} (top 20 by pages; uses)",
            format_bytes(all * PAGE)
        );
        for (name, uses) in drivers.iter().take(20) {
            let parts: Vec<String> = uses
                .iter()
                .enumerate()
                .filter(|(_, &n)| n > 0)
                .map(|(u, &n)| format!("{} {}", USES[u], format_bytes(n * PAGE)))
                .collect();
            println!(
                "  {:24} {:>10}  {}",
                name,
                format_bytes(uses.iter().sum::<u64>() * PAGE),
                parts.join(", ")
            );
        }
        let mut tags: Vec<_> = per_big_tag.into_iter().collect();
        tags.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
        println!("resident in big pool allocations, top 15 tags:");
        for (tag, n) in tags.iter().take(15) {
            let allocated: u64 = big
                .iter()
                .filter(|b| b.tag == *tag)
                .map(|b| b.size as u64)
                .sum();
            println!(
                "  {:6} resident {:>10} of {:>10} allocated",
                tag_name(*tag),
                format_bytes(n * PAGE),
                format_bytes(allocated)
            );
        }
        Ok(())
    }
}
