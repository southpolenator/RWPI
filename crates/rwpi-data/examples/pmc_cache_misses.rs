//! Compare the cache misses attributed to each pinned thread against the
//! number of lines it touches. These are activity indicators, not DRAM bytes.
//!
//! Run as administrator for hardware counters or add `--baseline` to run
//! just the workloads and DRAM power measurements without tracing.
//! Use `--custom` to compare the Intel load and ownership events if registered.
//! `cargo run --release -p rwpi-data --example pmc_cache_misses`

#[cfg(not(windows))]
fn main() {
    eprintln!("this experiment needs Windows");
}

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    imp::run()
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::hint::black_box;
    use std::mem::size_of;
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context as _};
    use rwpi_data::collectors::energy::PowerCollector;
    use rwpi_data::collectors::etw::pmc::{profile_sources, CacheEvents};
    use rwpi_data::model::power::RailKind;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadAffinityMask,
    };

    // ---------------------------------------------------------------- topology

    struct Topology {
        /// (level, line size, cache size) of every distinct data or unified cache.
        caches: Vec<(u8, u16, u32)>,
        /// (efficiency class, affinity mask of the core's logical processors).
        cores: Vec<(u8, usize)>,
    }

    fn records(
        relation: windows::Win32::System::SystemInformation::LOGICAL_PROCESSOR_RELATIONSHIP,
    ) -> anyhow::Result<Vec<u64>> {
        let mut len = 0u32;
        // SAFETY: a size query with no buffer.
        let _ = unsafe { GetLogicalProcessorInformationEx(relation, None, &mut len) };
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` holds `len` bytes, 8-byte aligned.
        unsafe {
            GetLogicalProcessorInformationEx(relation, Some(buf.as_mut_ptr().cast()), &mut len)
        }
        .context("GetLogicalProcessorInformationEx")?;
        buf.truncate((len as usize).div_ceil(8));
        Ok(buf)
    }

    /// Calls `f` for every record in a `GetLogicalProcessorInformationEx` buffer.
    fn each_record(buf: &[u64], mut f: impl FnMut(&SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX)) {
        let bytes = buf.len() * 8;
        let mut offset = 0usize;
        while offset + size_of::<u32>() * 2 <= bytes {
            // SAFETY: records lie back to back inside the buffer Windows filled;
            // each states its own size.
            let record = unsafe {
                &*buf
                    .as_ptr()
                    .cast::<u8>()
                    .add(offset)
                    .cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>()
            };
            if record.Size == 0 {
                break;
            }
            f(record);
            offset += record.Size as usize;
        }
    }

    fn topology() -> anyhow::Result<Topology> {
        let mut caches = Vec::new();
        each_record(&records(RelationCache)?, |r| {
            // SAFETY: records of RelationCache hold the Cache member.
            let c = unsafe { &r.Anonymous.Cache };
            let entry = (c.Level, c.LineSize, c.CacheSize);
            // Type 2 is instruction-only.
            if c.Type.0 != 2 && !caches.contains(&entry) {
                caches.push(entry);
            }
        });
        caches.sort();
        let mut cores = Vec::new();
        each_record(&records(RelationProcessorCore)?, |r| {
            // SAFETY: records of RelationProcessorCore hold the Processor member.
            let p = unsafe { &r.Anonymous.Processor };
            if p.GroupMask[0].Group == 0 {
                cores.push((p.EfficiencyClass, p.GroupMask[0].Mask));
            }
        });
        Ok(Topology { caches, cores })
    }

    // -------------------------------------------------------------- workloads

    const MIB: usize = 1 << 20;
    /// Far larger than every cache (12 MB L3 and 8 MB memory-side cache on the
    /// development machine).
    const BUFFER: usize = 512 * MIB;
    const PASSES: usize = 4;
    const CHASE_REGION: usize = 256 * MIB;
    const CHASE_HOPS: usize = 16_000_000;

    struct Buffers {
        data: Vec<u64>,
        /// One `next line` index at the start of each cache line: a single
        /// random cycle through all lines (Sattolo), so every hop is a dependent
        /// load to an unpredictable line.
        chase: Vec<u64>,
    }

    fn buffers(line: usize) -> Buffers {
        let data = vec![1u64; BUFFER / 8];
        let per_line = line / 8;
        let lines = CHASE_REGION / line;
        let mut order: Vec<u32> = (0..lines as u32).collect();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for i in (1..lines).rev() {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            order.swap(i, (seed % i as u64) as usize);
        }
        let mut chase = vec![0u64; CHASE_REGION / 8];
        for w in 0..lines {
            let from = order[w] as usize;
            let to = order[(w + 1) % lines] as u64;
            chase[from * per_line] = to;
        }
        Buffers { data, chase }
    }

    #[derive(Clone, Copy)]
    enum Workload {
        CacheResident,
        SequentialRead,
        SequentialStores,
        WriteBytes,
        PointerChase,
    }

    impl Workload {
        const ALL: [Workload; 5] = [
            Workload::CacheResident,
            Workload::SequentialRead,
            Workload::SequentialStores,
            Workload::WriteBytes,
            Workload::PointerChase,
        ];

        fn name(self) -> &'static str {
            match self {
                Workload::CacheResident => "sum 16 KiB, L1-resident",
                Workload::SequentialRead => "sequential read",
                Workload::SequentialStores => "sequential stores (u64 loop)",
                Workload::WriteBytes => "write_bytes (memset)",
                Workload::PointerChase => "random pointer chase",
            }
        }

        /// Cache lines the workload brings in from memory if nothing is cached.
        fn expected_lines(self, line: usize) -> u64 {
            match self {
                Workload::CacheResident => 0,
                Workload::SequentialRead | Workload::SequentialStores | Workload::WriteBytes => {
                    (PASSES * BUFFER / line) as u64
                }
                Workload::PointerChase => CHASE_HOPS as u64,
            }
        }

        fn run(self, buffers: &mut Buffers, line: usize) -> u64 {
            match self {
                Workload::CacheResident => {
                    let small = &buffers.data[..16 * 1024 / 8];
                    let mut sum = 0u64;
                    for _ in 0..(PASSES * BUFFER / (16 * 1024)) {
                        sum = sum.wrapping_add(black_box(small).iter().sum::<u64>());
                    }
                    sum
                }
                Workload::SequentialRead => {
                    let mut sum = 0u64;
                    for _ in 0..PASSES {
                        sum = sum.wrapping_add(black_box(&buffers.data).iter().sum::<u64>());
                    }
                    sum
                }
                Workload::SequentialStores => {
                    for pass in 0..PASSES {
                        for (i, slot) in buffers.data.iter_mut().enumerate() {
                            // SAFETY: `slot` is a valid, exclusive reference;
                            // volatile keeps the compiler from turning the loop
                            // into a memset (which may use streaming stores).
                            unsafe { std::ptr::write_volatile(slot, (i + pass) as u64) };
                        }
                    }
                    buffers.data[0]
                }
                Workload::WriteBytes => {
                    for pass in 0..PASSES {
                        // SAFETY: writes exactly the buffer's own elements.
                        unsafe {
                            std::ptr::write_bytes(
                                buffers.data.as_mut_ptr(),
                                pass as u8,
                                buffers.data.len(),
                            )
                        };
                        black_box(&buffers.data);
                    }
                    buffers.data[0]
                }
                Workload::PointerChase => {
                    let per_line = line / 8;
                    let chase = black_box(&buffers.chase);
                    let mut at = 0u64;
                    for _ in 0..CHASE_HOPS {
                        at = chase[at as usize * per_line];
                    }
                    at
                }
            }
        }
    }

    struct Ran {
        workload: Workload,
        core: &'static str,
        repeats: u64,

        thread: u32,
        took: Duration,
    }

    /// Runs `workload` on a new thread pinned to `mask`; returns that thread's ID.
    fn run_pinned(
        workload: Workload,
        mask: usize,
        buffers: &mut Buffers,
        line: usize,
    ) -> anyhow::Result<(u32, Duration, u64)> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    // SAFETY: the pseudo handle of the calling thread.
                    if unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) } == 0 {
                        return Err(windows::core::Error::from_win32()).context("pinning workload");
                    }
                    // Let the scheduler move the thread before measuring.
                    std::thread::sleep(Duration::from_millis(20));
                    // SAFETY: no preconditions.
                    let thread = unsafe { GetCurrentThreadId() };
                    let started = Instant::now();
                    // Cover at least two meter updates even for the fastest loops.
                    let mut repeats = 0;
                    while started.elapsed() < Duration::from_millis(500) {
                        black_box(workload.run(buffers, line));
                        repeats += 1;
                    }
                    Ok((thread, started.elapsed(), repeats))
                })
                .join()
                .expect("workload threads do not panic")
        })
    }

    // ------------------------------------------------------------ snapshots

    fn process_names() -> HashMap<u32, String> {
        let mut names = HashMap::new();
        // SAFETY: no preconditions; the handle is closed below.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
            return names;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        // SAFETY: valid snapshot and entry with dwSize set.
        let mut ok = unsafe { Process32FirstW(snap, &mut entry) }.is_ok();
        while ok {
            let end = entry.szExeFile.iter().position(|&u| u == 0).unwrap_or(0);
            names.insert(
                entry.th32ProcessID,
                String::from_utf16_lossy(&entry.szExeFile[..end]),
            );
            // SAFETY: as above.
            ok = unsafe { Process32NextW(snap, &mut entry) }.is_ok();
        }
        // SAFETY: opened above.
        let _ = unsafe { CloseHandle(snap) };
        names
    }

    pub fn run() -> anyhow::Result<()> {
        let topology = topology()?;
        println!("Caches (level, line size, size):");
        for (level, line, size) in &topology.caches {
            println!("  L{level}: {line} B lines, {} KiB", size / 1024);
        }
        let lines: Vec<u16> = topology.caches.iter().map(|c| c.1).collect();
        let line = usize::from(*lines.last().context("no caches reported")?);
        if lines.iter().any(|&l| usize::from(l) != line) {
            println!("  (line sizes differ between levels; using the last level's)");
        }
        anyhow::ensure!(
            line >= 8 && line.is_power_of_two(),
            "invalid cache line size"
        );
        let processors: u32 = topology
            .cores
            .iter()
            .map(|(_, mask)| mask.count_ones())
            .sum();
        let max_class = topology.cores.iter().map(|c| c.0).max().unwrap_or(0);
        let min_class = topology.cores.iter().map(|c| c.0).min().unwrap_or(0);
        let lowest_bit = |mask: usize| 1usize << mask.trailing_zeros();
        // The last core of each class: core 0 is busiest with interrupts.
        let pick = |class: u8| {
            topology
                .cores
                .iter()
                .rev()
                .find(|c| c.0 == class)
                .map(|c| lowest_bit(c.1))
        };
        let mut placements: Vec<(&'static str, usize)> = Vec::new();
        if let Some(mask) = pick(max_class) {
            placements.push((
                if max_class == min_class {
                    "any"
                } else {
                    "P-core"
                },
                mask,
            ));
        }
        if max_class != min_class {
            if let Some(mask) = pick(min_class) {
                placements.push(("E-core", mask));
            }
        }
        println!(
            "{processors} logical processors; workloads run on {:?}",
            placements
        );

        let standard = ["LLCMisses", "CacheMisses"];
        let custom = ["MEM_LOAD_RETIRED.L3_MISS", "OFFCORE_REQUESTS.DEMAND_RFO"];
        let requested = match std::env::args().nth(1).as_deref() {
            None => &standard[..],
            Some("--baseline") => &[],
            Some("--custom") => &custom[..],
            _ => bail!("usage: pmc_cache_misses [--baseline | --custom]"),
        };
        let available = if requested.is_empty() {
            HashMap::new()
        } else {
            profile_sources()?
        };
        let mut names = Vec::new();
        let mut sources = Vec::new();
        for &name in requested {
            if let Some(&id) = available.get(name) {
                println!("{name}: profile source {id}");
                names.push(name);
                sources.push(id);
            } else {
                println!("{name}: unavailable");
            }
        }
        if !requested.is_empty() && sources.is_empty() {
            bail!("neither requested source is available");
        }
        let mut power = PowerCollector::new().ok();
        let mut watts = || {
            power
                .as_mut()
                .and_then(|p| p.usage().ok()?.of(RailKind::Memory))
                .map_or_else(|| "unavailable".to_string(), |w| format!("{w:.3} W"))
        };
        let mut buffers = buffers(line);
        let session = if sources.is_empty() {
            None
        } else {
            Some(
                CacheEvents::experiment(&sources)
                    .context("recording requires administrator rights and available PMCs")?,
            )
        };
        let traced = Instant::now();
        let _ = watts();
        std::thread::sleep(Duration::from_secs(1));
        println!("Idle system DRAM power: {}", watts());
        let mut ran = Vec::new();
        for &(core, mask) in &placements {
            for workload in Workload::ALL {
                let (thread, took, repeats) = run_pinned(workload, mask, &mut buffers, line)?;
                let watts = watts();
                println!(
                    "{core} {:<30} {:>7.1} ms/run, system DRAM {}",
                    workload.name(),
                    took.as_secs_f64() * 1000.0 / repeats as f64,
                    watts
                );
                ran.push(Ran {
                    core,
                    workload,
                    thread,
                    took,
                    repeats,
                });
            }
        }
        let Some(session) = session else {
            return Ok(());
        };
        std::thread::sleep(Duration::from_secs(1));
        let cpu = session.consumer_cpu()?;
        let seconds = traced.elapsed().as_secs_f64();
        let (report, lost, buffers_lost) = session.finish()?;
        println!(
            "Session {seconds:.2}s, consumer {:.2} CPU ms/s, {} switches, {} with counters, {} usable, {} resets, {lost} events and {buffers_lost} buffers lost",
            cpu.as_secs_f64() * 1000.0 / seconds,
            report.switches, report.with_counters, report.attributed, report.resets
        );
        if report.attributed == 0 {
            bail!("no usable context switches with counters");
        }
        let processes = process_names();
        for (i, name) in names.iter().enumerate() {
            println!("\n{name}: count, events/s, events per line touched, ratio after normalization to sequential reads on the same core class");
            let mut scale = None;
            for r in &ran {
                if matches!(r.workload, Workload::CacheResident) {
                    scale = None;
                }
                let Some(counts) = report.threads.get(&r.thread) else {
                    println!("{} {:<30} no sample", r.core, r.workload.name());
                    continue;
                };
                let count = counts[i];
                let expected = r.workload.expected_lines(line) * r.repeats;
                let ratio = (expected > 0).then(|| count as f64 / expected as f64);
                if matches!(r.workload, Workload::SequentialRead) {
                    scale = ratio.filter(|x| *x > 0.0);
                }
                let fmt = |x: Option<f64>| x.map_or_else(|| "-".into(), |v| format!("{v:.3}"));
                println!(
                    "{} {:<30} {count:>12} {:>12.0} {:>8} {:>8}",
                    r.core,
                    r.workload.name(),
                    count as f64 / r.took.as_secs_f64(),
                    fmt(ratio),
                    fmt(ratio.zip(scale).map(|(x, k)| x / k))
                );
            }
            let mut rows: Vec<_> = report.processes.iter().collect();
            rows.sort_by_key(|(_, counts)| std::cmp::Reverse(counts[i]));
            println!("PID   process                      {name}/s");
            for (&pid, counts) in rows.iter().take(15) {
                println!(
                    "{pid:>5} {:<28} {:>12.0}",
                    processes.get(&pid).map(String::as_str).unwrap_or("?"),
                    counts[i] as f64 / seconds
                );
            }
            println!(
                "All {:.0}/s, including unresolved {:.0}/s",
                report.total[i] as f64 / seconds,
                report.unknown[i] as f64 / seconds
            );
        }
        Ok(())
    }
}
