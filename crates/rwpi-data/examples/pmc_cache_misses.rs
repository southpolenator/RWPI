//! Experiment: can hardware performance counters, read through ETW, tell how
//! much a process or thread reads from DRAM?
//!
//! A kernel trace session records every context switch with the processor's
//! last-level-cache (LLC) counters attached (`TracePmcCounterListInfo`,
//! `TracePmcEventListInfo`). The counters run per logical processor, so the
//! difference between two consecutive switches on one processor is what the
//! thread switched out at the second one did while it ran; adding the
//! differences up per thread and process gives LLC misses per thread and process,
//! and misses × cache-line size estimates bytes read from memory.
//!
//! To check the figures against known traffic, this program runs workloads of
//! its own on its own threads, each pinned once to a performance core and once to
//! an efficiency core, and compares the misses counted for that thread with the
//! cache lines it touched. It then lists the processes with the most misses over
//! the whole session.
//!
//! Needs administrator rights:
//! `cargo run --release -p rwpi-collectors --example pmc_cache_misses`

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
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context as _};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, WIN32_ERROR};
    use windows::Win32::System::Diagnostics::Etw::{
        CloseTrace, ControlTraceW, OpenTraceW, ProcessTrace, StartTraceW, ThreadGuid,
        TracePmcCounterListInfo, TracePmcEventListInfo, TraceProfileSourceListInfo,
        TraceQueryInformation, TraceSetInformation, CLASSIC_EVENT_ID, CONTROLTRACE_HANDLE,
        EVENT_HEADER_EXT_TYPE_PMC_COUNTERS, EVENT_RECORD, EVENT_TRACE_CONTROL,
        EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_QUERY, EVENT_TRACE_CONTROL_STOP,
        EVENT_TRACE_FLAG_CSWITCH, EVENT_TRACE_FLAG_THREAD, EVENT_TRACE_LOGFILEW,
        EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, EVENT_TRACE_SYSTEM_LOGGER_MODE,
        PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
        PROFILE_SOURCE_INFO, WNODE_FLAG_TRACED_GUID,
    };
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
        PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationCache, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetCurrentThreadId, SetThreadAffinityMask,
    };

    const SESSION: &str = "RWPI-PMC-experiment";
    const NAME_LEN: usize = 260;
    /// Classic kernel thread events (`ThreadGuid`): start, end, and the rundown of
    /// threads already running at the start and end of the session.
    const OPCODE_THREAD_START: u8 = 1;
    const OPCODE_THREAD_END: u8 = 2;
    const OPCODE_THREAD_DC_START: u8 = 3;
    const OPCODE_THREAD_DC_END: u8 = 4;
    const OPCODE_CSWITCH: u8 = 36;
    /// `INVALID_PROCESSTRACE_HANDLE`.
    const INVALID_TRACE: u64 = u64::MAX;

    /// The counters, by the names `wpr -pmcsources` shows. The first is the one
    /// the experiment is about.
    const COUNTERS: [&str; 4] = [
        "LLCMisses",
        "LLCReference",
        "InstructionRetired",
        "UnhaltedCoreCycles",
    ];
    const MISSES: usize = 0;
    const REFERENCES: usize = 1;
    const INSTRUCTIONS: usize = 2;
    const CYCLES: usize = 3;
    type Counts = [u64; COUNTERS.len()];

    #[repr(C)]
    struct Properties {
        header: EVENT_TRACE_PROPERTIES,
        name: [u16; NAME_LEN],
        log_file: [u16; NAME_LEN],
    }

    impl Properties {
        fn new() -> Box<Self> {
            let mut p = Box::new(Properties {
                header: EVENT_TRACE_PROPERTIES::default(),
                name: [0; NAME_LEN],
                log_file: [0; NAME_LEN],
            });
            p.header.Wnode.BufferSize = size_of::<Properties>() as u32;
            p.header.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
            p.header.LogFileNameOffset = std::mem::offset_of!(Properties, log_file) as u32;
            p
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn check(error: WIN32_ERROR, what: &str) -> anyhow::Result<()> {
        if error == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(windows::core::Error::from(error.to_hresult())).context(what.to_string())
        }
    }

    fn control(
        session: CONTROLTRACE_HANDLE,
        name: &[u16],
        code: EVENT_TRACE_CONTROL,
    ) -> (WIN32_ERROR, Box<Properties>) {
        let mut properties = Properties::new();
        // SAFETY: `properties` is a valid EVENT_TRACE_PROPERTIES with room for the
        // names; `name` is NUL-terminated and outlives the call.
        let status =
            unsafe { ControlTraceW(session, PCWSTR(name.as_ptr()), &mut properties.header, code) };
        (status, properties)
    }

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

    // ------------------------------------------------------- profile sources

    /// Profile source IDs by name, as Windows lists them.
    fn profile_sources() -> anyhow::Result<HashMap<String, u32>> {
        let mut buf = vec![0u64; 8192];
        let mut returned = 0u32;
        // SAFETY: the buffer is writable for its whole length, 8-byte aligned.
        let status = unsafe {
            TraceQueryInformation(
                CONTROLTRACE_HANDLE::default(),
                TraceProfileSourceListInfo,
                buf.as_mut_ptr().cast(),
                (buf.len() * 8) as u32,
                Some(&mut returned),
            )
        };
        check(status, "TraceQueryInformation(TraceProfileSourceListInfo)")?;
        let base = buf.as_ptr().cast::<u8>();
        let end = returned as usize;
        let mut sources = HashMap::new();
        let mut offset = 0usize;
        loop {
            if offset + size_of::<PROFILE_SOURCE_INFO>() > end {
                break;
            }
            // SAFETY: entries lie inside the `returned` bytes Windows filled.
            let info = unsafe { &*base.add(offset).cast::<PROFILE_SOURCE_INFO>() };
            let name_offset = offset + std::mem::offset_of!(PROFILE_SOURCE_INFO, Description);
            let entry_end = if info.NextEntryOffset == 0 {
                end
            } else {
                offset + info.NextEntryOffset as usize
            };
            let mut name = Vec::new();
            let mut at = name_offset;
            while at + 2 <= entry_end {
                // SAFETY: inside the entry; may be unaligned for u16.
                let unit = unsafe { base.add(at).cast::<u16>().read_unaligned() };
                if unit == 0 {
                    break;
                }
                name.push(unit);
                at += 2;
            }
            sources.insert(String::from_utf16_lossy(&name), info.Source);
            if info.NextEntryOffset == 0 {
                break;
            }
            offset += info.NextEntryOffset as usize;
        }
        Ok(sources)
    }

    // ----------------------------------------------------------- the consumer

    #[derive(Default)]
    struct State {
        /// Counter values at the last context switch, per processor.
        last: HashMap<u16, Counts>,
        /// Counts per thread ID.
        threads: HashMap<u32, Counts>,
        /// Owning process of each thread, from thread events.
        thread_pids: HashMap<u32, u32>,
        cswitches: u64,
        cswitches_with_counters: u64,
        /// Context switches whose counters were below the previous ones on the
        /// same processor (counter reset or wrap), skipped.
        went_backwards: u64,
        counter_count_seen: Option<usize>,
    }

    fn state() -> &'static Mutex<State> {
        static STATE: OnceLock<Mutex<State>> = OnceLock::new();
        STATE.get_or_init(Mutex::default)
    }

    fn read_u32(record: &EVENT_RECORD, offset: usize) -> Option<u32> {
        if usize::from(record.UserDataLength) < offset + 4 {
            return None;
        }
        // SAFETY: inside the event's user data, which ETW keeps valid for the
        // callback; may be unaligned.
        Some(unsafe {
            record
                .UserData
                .cast::<u8>()
                .add(offset)
                .cast::<u32>()
                .read_unaligned()
        })
    }

    unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
        // SAFETY: ETW passes a valid record for the duration of the call.
        let record = unsafe { &*record };
        if record.EventHeader.ProviderId != ThreadGuid {
            return;
        }
        let opcode = record.EventHeader.EventDescriptor.Opcode;
        let mut state = state().lock().unwrap_or_else(PoisonError::into_inner);
        match opcode {
            OPCODE_THREAD_START
            | OPCODE_THREAD_END
            | OPCODE_THREAD_DC_START
            | OPCODE_THREAD_DC_END => {
                // Thread_TypeGroup1: ProcessId, TThreadId, …
                if let (Some(pid), Some(tid)) = (read_u32(record, 0), read_u32(record, 4)) {
                    state.thread_pids.insert(tid, pid);
                }
            }
            OPCODE_CSWITCH => {
                state.cswitches += 1;
                // CSwitch: NewThreadId, OldThreadId, …
                let Some(old_thread) = read_u32(record, 4) else {
                    return;
                };
                let mut values: Option<Counts> = None;
                for i in 0..usize::from(record.ExtendedDataCount) {
                    // SAFETY: ExtendedData has ExtendedDataCount items.
                    let item = unsafe { &*record.ExtendedData.add(i) };
                    if u32::from(item.ExtType) != EVENT_HEADER_EXT_TYPE_PMC_COUNTERS {
                        continue;
                    }
                    let n = usize::from(item.DataSize) / 8;
                    state.counter_count_seen = Some(n);
                    let mut counts = Counts::default();
                    for (k, slot) in counts.iter_mut().enumerate().take(n) {
                        // SAFETY: DataPtr points at DataSize bytes of u64 values.
                        *slot = unsafe { (item.DataPtr as *const u64).add(k).read_unaligned() };
                    }
                    values = Some(counts);
                }
                let Some(now) = values else {
                    return;
                };
                state.cswitches_with_counters += 1;
                // SAFETY: both union members are plain integers; ProcessorIndex
                // covers more than 256 processors.
                let processor = unsafe { record.BufferContext.Anonymous.ProcessorIndex };
                if let Some(before) = state.last.insert(processor, now) {
                    if now.iter().zip(&before).any(|(n, b)| n < b) {
                        state.went_backwards += 1;
                        return;
                    }
                    let sums = state.threads.entry(old_thread).or_default();
                    for k in 0..sums.len() {
                        sums[k] += now[k] - before[k];
                    }
                }
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- session

    struct Session {
        name: Vec<u16>,
        handle: CONTROLTRACE_HANDLE,
        trace: PROCESSTRACE_HANDLE,
        consumer: Option<std::thread::JoinHandle<()>>,
    }

    impl Session {
        fn start(sources: &[u32], processors: u32) -> anyhow::Result<Self> {
            let name = wide(SESSION);
            // A session left behind by an earlier run that did not end cleanly.
            let _ = control(
                CONTROLTRACE_HANDLE::default(),
                &name,
                EVENT_TRACE_CONTROL_STOP,
            );

            let mut properties = Properties::new();
            let p = &mut properties.header;
            p.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            p.Wnode.ClientContext = 1;
            p.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
            p.EnableFlags = EVENT_TRACE_FLAG_CSWITCH | EVENT_TRACE_FLAG_THREAD;
            p.BufferSize = 256;
            p.MinimumBuffers = 4 * processors;
            p.MaximumBuffers = 4 * processors + 256;
            p.FlushTimer = 1;
            p.LogFileNameOffset = 0;
            let mut handle = CONTROLTRACE_HANDLE::default();
            // SAFETY: valid properties with room for the name; `name` is
            // NUL-terminated.
            let status =
                unsafe { StartTraceW(&mut handle, PCWSTR(name.as_ptr()), &mut properties.header) };
            check(status, "StartTraceW (needs administrator rights)")?;

            let configured = (|| {
                let events = [CLASSIC_EVENT_ID {
                    EventGuid: ThreadGuid,
                    Type: OPCODE_CSWITCH,
                    Reserved: [0; 7],
                }];
                // SAFETY: the arrays outlive the calls and their sizes are given.
                check(
                    unsafe {
                        TraceSetInformation(
                            handle,
                            TracePmcEventListInfo,
                            events.as_ptr().cast(),
                            size_of::<CLASSIC_EVENT_ID>() as u32,
                        )
                    },
                    "TraceSetInformation(TracePmcEventListInfo)",
                )?;
                // SAFETY: as above.
                check(
                    unsafe {
                        TraceSetInformation(
                            handle,
                            TracePmcCounterListInfo,
                            sources.as_ptr().cast(),
                            std::mem::size_of_val(sources) as u32,
                        )
                    },
                    "TraceSetInformation(TracePmcCounterListInfo)",
                )?;

                let mut logger_name = name.clone();
                let mut logfile = EVENT_TRACE_LOGFILEW {
                    LoggerName: PWSTR(logger_name.as_mut_ptr()),
                    ..Default::default()
                };
                logfile.Anonymous1.ProcessTraceMode =
                    PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
                logfile.Anonymous2.EventRecordCallback = Some(on_event);
                // SAFETY: `logfile` is valid and its name outlives the call.
                let trace = unsafe { OpenTraceW(&mut logfile) };
                if trace.Value == INVALID_TRACE {
                    bail!("OpenTraceW: {}", windows::core::Error::from_win32());
                }
                let value = trace.Value;
                let consumer = std::thread::spawn(move || {
                    let trace = PROCESSTRACE_HANDLE { Value: value };
                    // SAFETY: opened by OpenTraceW; returns when the session stops.
                    let status = unsafe { ProcessTrace(&[trace], None, None) };
                    if status != ERROR_SUCCESS {
                        eprintln!("ProcessTrace ended: {status:?}");
                    }
                });
                Ok((trace, consumer))
            })();
            match configured {
                Ok((trace, consumer)) => Ok(Session {
                    name,
                    handle,
                    trace,
                    consumer: Some(consumer),
                }),
                Err(e) => {
                    let _ = control(handle, &name, EVENT_TRACE_CONTROL_STOP);
                    Err(e)
                }
            }
        }

        /// Stops the session once every event has been handled; returns
        /// (events lost, real-time buffers lost).
        fn stop(mut self) -> (u32, u32) {
            let _ = control(self.handle, &self.name, EVENT_TRACE_CONTROL_FLUSH);
            let (_, query) = control(self.handle, &self.name, EVENT_TRACE_CONTROL_QUERY);
            let lost = (query.header.EventsLost, query.header.RealTimeBuffersLost);
            let _ = control(self.handle, &self.name, EVENT_TRACE_CONTROL_STOP);
            if let Some(consumer) = self.consumer.take() {
                let _ = consumer.join();
            }
            // SAFETY: opened by OpenTraceW, closed only here.
            let _ = unsafe { CloseTrace(self.trace) };
            lost
        }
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
        thread: u32,
        took: Duration,
    }

    /// Runs `workload` on a new thread pinned to `mask`; returns that thread's ID.
    fn run_pinned(
        workload: Workload,
        mask: usize,
        buffers: &mut Buffers,
        line: usize,
    ) -> (u32, Duration) {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    // SAFETY: the pseudo handle of the calling thread.
                    unsafe { SetThreadAffinityMask(GetCurrentThread(), mask) };
                    // Let the scheduler move the thread before measuring.
                    std::thread::sleep(Duration::from_millis(20));
                    // SAFETY: no preconditions.
                    let thread = unsafe { GetCurrentThreadId() };
                    let started = Instant::now();
                    black_box(workload.run(buffers, line));
                    (thread, started.elapsed())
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

    fn thread_pids() -> HashMap<u32, u32> {
        let mut pids = HashMap::new();
        // SAFETY: no preconditions; the handle is closed below.
        let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else {
            return pids;
        };
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        // SAFETY: valid snapshot and entry with dwSize set.
        let mut ok = unsafe { Thread32First(snap, &mut entry) }.is_ok();
        while ok {
            pids.insert(entry.th32ThreadID, entry.th32OwnerProcessID);
            // SAFETY: as above.
            ok = unsafe { Thread32Next(snap, &mut entry) }.is_ok();
        }
        // SAFETY: opened above.
        let _ = unsafe { CloseHandle(snap) };
        pids
    }

    // -------------------------------------------------------------------- run

    fn mb(bytes: f64) -> String {
        format!("{:.1} MB", bytes / 1e6)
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

        let available = profile_sources()?;
        let mut sources = Vec::new();
        for name in COUNTERS {
            let id = *available
                .get(name)
                .with_context(|| format!("profile source {name} not offered by this machine"))?;
            sources.push(id);
        }
        println!("Profile sources {COUNTERS:?} = {sources:?}");

        println!(
            "Preparing buffers ({} MiB + {} MiB)…",
            BUFFER / MIB,
            CHASE_REGION / MIB
        );
        let mut buffers = buffers(line);
        let mut pids = thread_pids();
        let mut names = process_names();

        let session = Session::start(&sources, processors)?;
        let traced = Instant::now();
        // Idle background first, so the workloads stand out against it.
        std::thread::sleep(Duration::from_secs(2));
        let mut ran = Vec::new();
        for (core, mask) in &placements {
            for workload in Workload::ALL {
                let (thread, took) = run_pinned(workload, *mask, &mut buffers, line);
                ran.push(Ran {
                    workload,
                    core,
                    thread,
                    took,
                });
            }
        }
        std::thread::sleep(Duration::from_secs(1));
        let duration = traced.elapsed().as_secs_f64();
        let (events_lost, buffers_lost) = session.stop();

        pids.extend(thread_pids());
        names.extend(process_names());
        let state = state().lock().unwrap_or_else(PoisonError::into_inner);
        pids.extend(state.thread_pids.iter().map(|(t, p)| (*t, *p)));

        println!();
        println!(
            "Session {duration:.1} s: {} context switches, {} with counters ({:?} values each), {} skipped (counters went backwards); events lost {events_lost}, buffers lost {buffers_lost}",
            state.cswitches,
            state.cswitches_with_counters,
            state.counter_count_seen,
            state.went_backwards
        );
        if state.cswitches_with_counters == 0 {
            bail!("no context switch carried counter values: PMCs are not available here");
        }

        println!();
        println!("Workloads (one thread each; expected = cache lines touched beyond the caches):");
        println!(
            "  {:<6} {:<30} {:>9} {:>12} {:>12} {:>7} {:>10} {:>10} {:>6}",
            "core",
            "workload",
            "time",
            "expected",
            "LLC misses",
            "ratio",
            "miss×line",
            "MB/s",
            "IPC"
        );
        for r in &ran {
            let counts = state.threads.get(&r.thread).copied().unwrap_or_default();
            let expected = r.workload.expected_lines(line);
            let ratio = if expected > 0 {
                format!("{:.2}", counts[MISSES] as f64 / expected as f64)
            } else {
                "-".to_string()
            };
            let bytes = (counts[MISSES] * line as u64) as f64;
            let ipc = counts[INSTRUCTIONS] as f64 / counts[CYCLES].max(1) as f64;
            println!(
                "  {:<6} {:<30} {:>7.0}ms {:>12} {:>12} {:>7} {:>10} {:>10.0} {:>6.2}",
                r.core,
                r.workload.name(),
                r.took.as_secs_f64() * 1e3,
                expected,
                counts[MISSES],
                ratio,
                mb(bytes),
                bytes / 1e6 / r.took.as_secs_f64(),
                ipc
            );
        }

        let mut per_process: HashMap<u32, Counts> = HashMap::new();
        let mut unknown = Counts::default();
        let mut total = Counts::default();
        for (thread, counts) in &state.threads {
            for k in 0..total.len() {
                total[k] += counts[k];
            }
            let target = match pids.get(thread) {
                Some(pid) => per_process.entry(*pid).or_default(),
                None => &mut unknown,
            };
            for k in 0..target.len() {
                target[k] += counts[k];
            }
        }
        let mut rows: Vec<_> = per_process.into_iter().collect();
        rows.sort_by_key(|(_, c)| std::cmp::Reverse(c[MISSES]));
        println!();
        println!(
            "Processes by LLC misses over the whole session (miss×line averaged over {duration:.1} s):"
        );
        println!(
            "  {:>7} {:<28} {:>12} {:>10} {:>9} {:>12}",
            "PID", "process", "LLC misses", "miss×line", "MB/s", "miss/ref"
        );
        let row = |pid: String, name: &str, c: &Counts| {
            let bytes = (c[MISSES] * line as u64) as f64;
            println!(
                "  {:>7} {:<28} {:>12} {:>10} {:>9.1} {:>11.1}%",
                pid,
                name,
                c[MISSES],
                mb(bytes),
                bytes / 1e6 / duration,
                100.0 * c[MISSES] as f64 / c[REFERENCES].max(1) as f64
            );
        };
        for (pid, c) in rows.iter().take(15) {
            let name = names.get(pid).map(String::as_str).unwrap_or("?");
            row(pid.to_string(), name, c);
        }
        row("-".into(), "(thread not resolved)", &unknown);
        row("-".into(), "(all)", &total);
        Ok(())
    }
}
