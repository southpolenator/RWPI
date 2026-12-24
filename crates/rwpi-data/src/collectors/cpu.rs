//! Processor information and utilization.
//!
//! Everything works unelevated. The layout (cores, caches, sockets, NUMA nodes)
//! comes from `GetLogicalProcessorInformationEx`, the name from the registry.
//! Utilization and speed come from the PDH `Processor Information` counters, as in
//! Task Manager: "% Processor Utility" counts work done relative to the nominal
//! speed, so a processor in turbo is not shown idler than it is; current speed is
//! "% Processor Performance" of the nominal "Processor Frequency". Process, thread
//! and handle counts come from `GetPerformanceInfo`, uptime from `GetTickCount64`.

#[cfg(windows)]
pub use imp::{cpu_info, CpuCollector};
#[cfg(not(windows))]
pub use stub::{cpu_info, CpuCollector};

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::mem::{offset_of, size_of};
    use std::ptr;
    use std::time::{Duration, Instant};

    use crate::model::cpu::{
        fastest_mhz, Cache, CacheKind, Core, CpuInfo, CpuSample, CpuUsage, Load, ProcessorId,
        ProcessorSample, ProcessorUse, Socket,
    };
    use anyhow::{bail, Context};
    use tracing::debug;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};
    use windows::Win32::System::Power::{
        CallNtPowerInformation, ProcessorInformation, PROCESSOR_POWER_INFORMATION,
    };
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    use windows::Win32::System::SystemInformation::{
        CacheData, CacheInstruction, CacheTrace, GetLogicalProcessorInformationEx, GetTickCount64,
        RelationAll, RelationCache, RelationNumaNode, RelationNumaNodeEx, RelationProcessorCore,
        RelationProcessorPackage, CACHE_RELATIONSHIP, GROUP_AFFINITY,
        LOGICAL_PROCESSOR_RELATIONSHIP, NUMA_NODE_RELATIONSHIP, PROCESSOR_CACHE_TYPE,
        PROCESSOR_RELATIONSHIP, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    use windows::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};

    use crate::collectors::memory::performance_info;
    use crate::collectors::pdh::{self, read_array, PDH_FMT_NOCAP100};

    const UTILITY: PCWSTR = w!(r"\Processor Information(*)\% Processor Utility");
    // "% Privileged Utility" does not split the utility consistently (measured: 16 of
    // 19 % while the time counters said 4.7 of 10.8 %), so the kernel share comes
    // from the time counters and is applied to the utility.
    const TIME: PCWSTR = w!(r"\Processor Information(*)\% Processor Time");
    const PRIVILEGED_TIME: PCWSTR = w!(r"\Processor Information(*)\% Privileged Time");
    const PERFORMANCE: PCWSTR = w!(r"\Processor Information(*)\% Processor Performance");
    const FREQUENCY: PCWSTR = w!(r"\Processor Information(*)\Processor Frequency");

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speeds (the
    /// UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);

    pub struct CpuCollector {
        query: pdh::Query,
        utility: PDH_HCOUNTER,
        time: Option<PDH_HCOUNTER>,
        privileged_time: Option<PDH_HCOUNTER>,
        performance: Option<PDH_HCOUNTER>,
        frequency: Option<PDH_HCOUNTER>,
        /// Base speed of each logical processor, read once; empty when unknown.
        nominal_mhz: Vec<f64>,
        /// When the query last collected, the start of the next sample's rates.
        collected: Option<Instant>,
    }

    impl CpuCollector {
        /// Opening the query takes ~0.5 s.
        pub fn new() -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            // Kernel share and speed are extras; utilization is the point.
            let optional = |path| {
                query
                    .add(path)
                    .inspect_err(|e| debug!("CPU counter unavailable: {e:#}"))
                    .ok()
            };
            Ok(Self {
                utility: query.add(UTILITY)?,
                time: optional(TIME),
                privileged_time: optional(PRIVILEGED_TIME),
                performance: optional(PERFORMANCE),
                frequency: optional(FREQUENCY),
                nominal_mhz: nominal_mhz(),
                query,
                collected: None,
            })
        }

        /// The loads and speeds only, for the charts: no process counts.
        pub fn usage(&mut self) -> anyhow::Result<CpuUsage> {
            let combined = self.read()?;
            let fastest_mhz = fastest_mhz(&combined.processors);
            Ok(CpuUsage {
                total: combined.total,
                processors: combined.processors.iter().map(ProcessorUse::from).collect(),
                mhz: combined.mhz,
                fastest_mhz,
            })
        }

        pub fn sample(&mut self) -> anyhow::Result<CpuSample> {
            let combined = self.read()?;
            let perf = performance_info()?;
            Ok(CpuSample {
                total: combined.total,
                processors: combined.processors,
                mhz: combined.mhz,
                base_mhz: combined.base_mhz,
                processes: perf.ProcessCount,
                threads: perf.ThreadCount,
                handles: perf.HandleCount,
                // SAFETY: no preconditions.
                uptime: Duration::from_millis(unsafe { GetTickCount64() }),
            })
        }

        /// Collects and reads the loads and speeds. A rate PDH could not compute
        /// is measured once more over a fresh span.
        fn read(&mut self) -> anyhow::Result<Combined> {
            match self.try_read() {
                Err(e) if pdh::is_rate_glitch(&e) => {
                    debug!("CPU rates not computable, measuring afresh: {e:#}");
                    self.collected = None;
                    self.try_read()
                }
                result => result,
            }
        }

        fn try_read(&mut self) -> anyhow::Result<Combined> {
            self.collect_rates()?;
            // An optional counter that fails only loses its extra, except for a
            // rate glitch, which is passed on to be retried.
            let optional = |counter: Option<PDH_HCOUNTER>, flags| match counter {
                None => Ok(Vec::new()),
                Some(counter) => match read_array(counter, flags) {
                    Err(e) if pdh::is_rate_glitch(&e) => Err(e),
                    Err(e) => {
                        debug!("CPU counter unreadable: {e:#}");
                        Ok(Vec::new())
                    }
                    values => values,
                },
            };
            // Percentages are capped at 100 unless asked otherwise; performance is
            // above 100 % in turbo.
            Ok(combine(
                &Arrays {
                    utility: read_array(self.utility, PDH_FMT(0))?,
                    time: optional(self.time, PDH_FMT(0))?,
                    privileged_time: optional(self.privileged_time, PDH_FMT(0))?,
                    performance: optional(self.performance, PDH_FMT_NOCAP100)?,
                    frequency: optional(self.frequency, PDH_FMT(0))?,
                },
                &self.nominal_mhz,
            ))
        }

        /// Collects so that the rates cover the time since the previous sample, or
        /// a fresh short span when that was too long ago (sampling was paused) or
        /// too recent. Waiting out the short span happens rarely: on the first
        /// sample and after a pause or a rate glitch.
        fn collect_rates(&mut self) -> anyhow::Result<()> {
            let start = match self.collected.filter(|t| t.elapsed() <= MAX_RATE_SPAN) {
                Some(start) => start,
                None => {
                    self.query.collect()?;
                    Instant::now()
                }
            };
            if let Some(left) = MIN_RATE_SPAN.checked_sub(start.elapsed()) {
                std::thread::sleep(left);
            }
            self.query.collect()?;
            self.collected = Some(Instant::now());
            Ok(())
        }
    }

    /// What a `Processor Information` instance stands for.
    #[derive(Debug, PartialEq, Eq)]
    enum Instance {
        /// `_Total`: all processors.
        Total,
        /// `group,number`.
        Processor(ProcessorId),
        /// `group,_Total`, and anything unexpected.
        Other,
    }

    fn parse_instance(name: &str) -> Instance {
        if name == "_Total" {
            return Instance::Total;
        }
        let parsed = name
            .split_once(',')
            .and_then(|(g, n)| Some((g.parse().ok()?, n.parse().ok()?)));
        match parsed {
            Some((group, number)) => Instance::Processor(ProcessorId { group, number }),
            None => Instance::Other,
        }
    }

    #[derive(Debug, Default, PartialEq)]
    struct Combined {
        total: Load,
        processors: Vec<ProcessorSample>,
        mhz: Option<f64>,
        base_mhz: Option<f64>,
    }

    /// Each counter's values by instance name; empty when unavailable.
    #[derive(Default)]
    struct Arrays {
        utility: Vec<(String, f64)>,
        time: Vec<(String, f64)>,
        privileged_time: Vec<(String, f64)>,
        performance: Vec<(String, f64)>,
        frequency: Vec<(String, f64)>,
    }

    /// One instance's counter values.
    #[derive(Default)]
    struct Values {
        utility: Option<f64>,
        time: Option<f64>,
        privileged_time: Option<f64>,
        performance: Option<f64>,
        frequency: Option<f64>,
    }

    impl Values {
        fn load(&self) -> Load {
            let usage = self.utility.unwrap_or(0.);
            let kernel_share = match (self.privileged_time, self.time) {
                (Some(privileged), Some(time)) if time > 0. => privileged / time,
                _ => 0.,
            };
            Load::new(usage, usage * kernel_share)
        }

        fn mhz(&self) -> Option<f64> {
            Some(self.frequency? * self.performance? / 100.)
        }
    }

    /// Base speed of each logical processor in system-wide order, from the power
    /// manager, as Task Manager shows it; empty if unavailable. PDH's
    /// `Processor Frequency` is meant to be the same, but now and then reports
    /// less for a processor (measured 2024 instead of 2200 MHz for processor 0,
    /// for seconds), which moved the base and current speed with it.
    fn nominal_mhz() -> Vec<f64> {
        // SAFETY: no preconditions.
        let count = unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) } as usize;
        let mut info = vec![PROCESSOR_POWER_INFORMATION::default(); count];
        let Ok(len) = u32::try_from(size_of_val(info.as_slice())) else {
            return Vec::new();
        };
        // SAFETY: `info` is writable for `len` bytes; no input buffer is needed.
        let status = unsafe {
            CallNtPowerInformation(
                ProcessorInformation,
                None,
                0,
                Some(info.as_mut_ptr().cast()),
                len,
            )
        };
        if status.is_err() || info.iter().any(|p| p.MaxMhz == 0) {
            debug!("processor base speeds unavailable: {status:?}");
            return Vec::new();
        }
        info.iter().map(|p| f64::from(p.MaxMhz)).collect()
    }

    /// Joins the counter arrays by instance. A processor appears when its
    /// utilization could be read. `nominal_mhz`, one per processor in
    /// (group, number) order, replaces `Processor Frequency` when given.
    fn combine(arrays: &Arrays, nominal_mhz: &[f64]) -> Combined {
        let mut total = Values::default();
        let mut processors: BTreeMap<ProcessorId, Values> = BTreeMap::new();
        /// Which of an instance's [`Values`] a counter array fills.
        type Field = fn(&mut Values) -> &mut Option<f64>;
        let fields: [(&[(String, f64)], Field); 5] = [
            (&arrays.utility, |v| &mut v.utility),
            (&arrays.time, |v| &mut v.time),
            (&arrays.privileged_time, |v| &mut v.privileged_time),
            (&arrays.performance, |v| &mut v.performance),
            (&arrays.frequency, |v| &mut v.frequency),
        ];
        for (array, field) in fields {
            for (name, value) in array {
                let values = match parse_instance(name) {
                    Instance::Total => &mut total,
                    Instance::Processor(id) => processors.entry(id).or_default(),
                    Instance::Other => continue,
                };
                *field(values) = Some(*value);
            }
        }
        if !nominal_mhz.is_empty() && nominal_mhz.len() == processors.len() {
            for (values, &mhz) in processors.values_mut().zip(nominal_mhz) {
                values.frequency = Some(mhz);
            }
            total.frequency = Some(nominal_mhz.iter().sum::<f64>() / nominal_mhz.len() as f64);
        }
        Combined {
            total: total.load(),
            mhz: total.mhz(),
            base_mhz: total.frequency,
            processors: processors
                .into_iter()
                .filter(|(_, v)| v.utility.is_some())
                .map(|(id, v)| ProcessorSample {
                    id,
                    load: v.load(),
                    mhz: v.mhz(),
                })
                .collect(),
        }
    }

    /// Name, cores, caches, sockets and NUMA nodes. Cheap (well under a
    /// millisecond); read once.
    pub fn cpu_info() -> anyhow::Result<CpuInfo> {
        let mut len = 0u32;
        // SAFETY: a null buffer asks for the size needed, written to `len`. This call
        // fails with ERROR_INSUFFICIENT_BUFFER by design.
        let _ = unsafe { GetLogicalProcessorInformationEx(RelationAll, None, &mut len) };
        if len == 0 {
            bail!("GetLogicalProcessorInformationEx returned no size");
        }
        // u64 for the records' alignment.
        let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `buf` is writable for at least `len` bytes and suitably aligned.
        unsafe {
            GetLogicalProcessorInformationEx(RelationAll, Some(buf.as_mut_ptr().cast()), &mut len)
        }
        .context("GetLogicalProcessorInformationEx")?;
        // SAFETY: the first `len` bytes of `buf` (at most its size) were filled.
        let bytes = unsafe {
            std::slice::from_raw_parts(
                buf.as_ptr().cast::<u8>(),
                (len as usize).min(buf.len() * size_of::<u64>()),
            )
        };
        let mut info = parse_topology(bytes);
        // The registry numbers processors system-wide, in (group, number) order.
        let mut all: Vec<ProcessorId> = info.cores.iter().flat_map(|c| c.logical.clone()).collect();
        all.sort();
        for socket in &mut info.sockets {
            let index = socket
                .logical
                .first()
                .and_then(|first| all.iter().position(|id| id == first))
                .unwrap_or(0);
            socket.name = processor_name(index);
        }
        info.max_mhz = rated_max_mhz();
        Ok(info)
    }

    /// The maximum (turbo) frequency from CPUID leaf 0x16, which Intel processors
    /// since Skylake report. AMD processors do not, and hypervisors (also the one
    /// under Windows with virtualization-based security) may hide it: then zero.
    fn rated_max_mhz() -> Option<f64> {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::__cpuid;
            if __cpuid(0).eax < 0x16 {
                return None;
            }
            let mhz = __cpuid(0x16).ebx & 0xffff;
            (mhz > 0).then_some(f64::from(mhz))
        }
        #[cfg(not(target_arch = "x86_64"))]
        None
    }

    /// Plain-old-data Windows structures, for which any bytes are a valid value.
    trait Pod: Copy {}
    impl Pod for u32 {}
    impl Pod for PROCESSOR_RELATIONSHIP {}
    impl Pod for CACHE_RELATIONSHIP {}
    impl Pod for NUMA_NODE_RELATIONSHIP {}
    impl Pod for GROUP_AFFINITY {}

    /// Reads a `T` at `offset`, if it lies within `bytes`.
    fn read_at<T: Pod>(bytes: &[u8], offset: usize) -> Option<T> {
        let end = offset.checked_add(size_of::<T>())?;
        (end <= bytes.len()).then(|| {
            // SAFETY: the range was checked to lie within `bytes`; `T` is plain old
            // data, and `read_unaligned` has no alignment requirement.
            unsafe { ptr::read_unaligned(bytes.as_ptr().add(offset).cast::<T>()) }
        })
    }

    /// The logical processors in `count` group masks starting at `offset` (at
    /// least one: older Windows reports a count of 0 for a cache's single mask).
    fn masked_processors(record: &[u8], offset: usize, count: u16) -> Vec<ProcessorId> {
        (0..usize::from(count.max(1)))
            .filter_map(|i| {
                read_at::<GROUP_AFFINITY>(record, offset + i * size_of::<GROUP_AFFINITY>())
            })
            .flat_map(|mask| {
                (0..usize::BITS as u8)
                    .filter(move |bit| mask.Mask >> bit & 1 == 1)
                    .map(move |number| ProcessorId {
                        group: mask.Group,
                        number,
                    })
            })
            .collect()
    }

    /// Parses the variable-size records of `GetLogicalProcessorInformationEx`.
    fn parse_topology(bytes: &[u8]) -> CpuInfo {
        let header = offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
        let mut info = CpuInfo::default();
        let mut offset = 0;
        while let (Some(relationship), Some(size)) = (
            read_at::<u32>(bytes, offset),
            read_at::<u32>(bytes, offset + 4),
        ) {
            let size = size as usize;
            let Some(record) = bytes.get(offset..offset + size).filter(|_| size > header) else {
                break;
            };
            offset += size;
            let relationship = LOGICAL_PROCESSOR_RELATIONSHIP(relationship as i32);
            if relationship == RelationProcessorCore {
                if let Some(core) = read_at::<PROCESSOR_RELATIONSHIP>(record, header) {
                    info.cores.push(Core {
                        efficiency_class: core.EfficiencyClass,
                        logical: masked_processors(
                            record,
                            header + offset_of!(PROCESSOR_RELATIONSHIP, GroupMask),
                            core.GroupCount,
                        ),
                    });
                }
            } else if relationship == RelationProcessorPackage {
                if let Some(package) = read_at::<PROCESSOR_RELATIONSHIP>(record, header) {
                    info.sockets.push(Socket {
                        name: None,
                        logical: masked_processors(
                            record,
                            header + offset_of!(PROCESSOR_RELATIONSHIP, GroupMask),
                            package.GroupCount,
                        ),
                    });
                }
            } else if relationship == RelationNumaNode || relationship == RelationNumaNodeEx {
                if let Some(node) = read_at::<NUMA_NODE_RELATIONSHIP>(record, header) {
                    info.numa_nodes.push(masked_processors(
                        record,
                        header + offset_of!(NUMA_NODE_RELATIONSHIP, Anonymous),
                        node.GroupCount,
                    ));
                }
            } else if relationship == RelationCache {
                if let Some(cache) = read_at::<CACHE_RELATIONSHIP>(record, header) {
                    info.caches.push(Cache {
                        level: cache.Level,
                        kind: cache_kind(cache.Type),
                        line_size: cache.LineSize,
                        size: u64::from(cache.CacheSize),
                        logical: masked_processors(
                            record,
                            header + offset_of!(CACHE_RELATIONSHIP, Anonymous),
                            cache.GroupCount,
                        ),
                    });
                }
            }
        }
        info.cores.sort_by_key(|c| c.logical.first().copied());
        info.sockets.sort_by_key(|s| s.logical.first().copied());
        info.numa_nodes.sort_by_key(|n| n.first().copied());
        info
    }

    fn cache_kind(kind: PROCESSOR_CACHE_TYPE) -> CacheKind {
        if kind == CacheInstruction {
            CacheKind::Instruction
        } else if kind == CacheData {
            CacheKind::Data
        } else if kind == CacheTrace {
            CacheKind::Trace
        } else {
            CacheKind::Unified
        }
    }

    /// The brand string of logical processor `index` (numbered system-wide), as
    /// the firmware reports it.
    fn processor_name(index: usize) -> Option<String> {
        let key: Vec<u16> = format!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\{index}")
            .encode_utf16()
            .chain([0])
            .collect();
        let mut buf = [0u16; 128];
        let mut size = size_of_val(&buf) as u32;
        // SAFETY: `key` is NUL-terminated and alive for the call; `buf` is writable
        // for `size` bytes; the pointers are valid.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                w!("ProcessorNameString"),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status != ERROR_SUCCESS {
            debug!("processor name unavailable: {status:?}");
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        // Some firmware pads the name with spaces.
        let name = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!name.is_empty()).then_some(name)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn id(group: u16, number: u8) -> ProcessorId {
            ProcessorId { group, number }
        }

        #[test]
        fn parses_instance_names() {
            assert_eq!(parse_instance("_Total"), Instance::Total);
            assert_eq!(parse_instance("0,_Total"), Instance::Other);
            assert_eq!(parse_instance("0,7"), Instance::Processor(id(0, 7)));
            assert_eq!(parse_instance("1,63"), Instance::Processor(id(1, 63)));
            assert_eq!(parse_instance("cpu"), Instance::Other);
        }

        #[test]
        fn combines_counters_by_instance() {
            let a = |items: &[(&str, f64)]| -> Vec<(String, f64)> {
                items.iter().map(|&(n, v)| (n.to_string(), v)).collect()
            };
            let arrays = Arrays {
                utility: a(&[
                    ("0,1", 40.),
                    ("_Total", 30.),
                    ("0,_Total", 30.),
                    ("0,0", 20.),
                    ("0,2", 10.),
                ]),
                // The kernel's share of the time is applied to the utility.
                time: a(&[("0,0", 10.), ("_Total", 20.), ("0,1", 40.)]),
                privileged_time: a(&[("0,0", 5.), ("_Total", 5.), ("0,1", 10.)]),
                performance: a(&[("_Total", 150.), ("0,0", 100.)]),
                frequency: a(&[("_Total", 2000.), ("0,0", 2000.), ("0,1", 1800.)]),
            };
            let c = combine(&arrays, &[]);
            assert_eq!(c.total, Load::new(30., 7.5));
            assert_eq!(c.mhz, Some(3000.));
            assert_eq!(c.base_mhz, Some(2000.));
            let processors: Vec<_> = c.processors.iter().map(|p| (p.id, p.load, p.mhz)).collect();
            assert_eq!(
                processors,
                [
                    (id(0, 0), Load::new(20., 10.), Some(2000.)),
                    (id(0, 1), Load::new(40., 10.), None),
                    // No time counters: no kernel share.
                    (id(0, 2), Load::new(10., 0.), None),
                ]
            );

            // Base speeds from the power manager replace `Processor Frequency`.
            let c = combine(&arrays, &[2200., 2200., 2200.]);
            assert_eq!(c.base_mhz, Some(2200.));
            assert_eq!(c.mhz, Some(3300.));
            assert_eq!(c.processors[0].mhz, Some(2200.));
            assert_eq!(c.processors[1].mhz, None);
            // One per processor or not at all.
            assert_eq!(combine(&arrays, &[2200.]).base_mhz, Some(2000.));
        }

        #[test]
        fn base_speed_is_steady() {
            let nominal = nominal_mhz();
            let info = cpu_info().expect("cpu info");
            assert_eq!(nominal.len(), info.logical_processors());
            assert!(nominal.iter().all(|&mhz| mhz > 0.));
            assert_eq!(nominal_mhz(), nominal);
        }

        #[test]
        fn reads_live_topology() {
            let info = cpu_info().expect("cpu info");
            let logical = info.logical_processors();
            assert!(!info.sockets.is_empty() && !info.numa_nodes.is_empty());
            // Every processor is in exactly one socket and one NUMA node, and every
            // cache serves some.
            let socket_total: usize = info.sockets.iter().map(|s| s.logical.len()).sum();
            let node_total: usize = info.numa_nodes.iter().map(Vec::len).sum();
            assert_eq!((socket_total, node_total), (logical, logical));
            for core in &info.cores {
                assert!(core.logical.iter().all(|id| info.socket_of(*id).is_some()));
            }
            assert!(info.caches.iter().all(|c| !c.logical.is_empty()));
            assert!(!info.cores.is_empty() && logical >= info.cores.len());
            // Available parallelism is limited to this process's processor group.
            let available = std::thread::available_parallelism()
                .expect("parallelism")
                .get();
            assert!(logical >= available, "{logical} < {available}");
            let groups = info.cache_groups();
            assert!(groups.iter().any(|g| g.level == 1), "{groups:?}");
            assert!(info.sockets.iter().all(|s| s.name.is_some()));
        }

        #[test]
        fn usage_lines_up_with_samples() {
            let mut collector = CpuCollector::new().expect("collector");
            let sample = collector.sample().expect("sample");
            let usage = collector.usage().expect("usage");
            assert_eq!(usage.processors.len(), sample.processors.len());
            assert!((0. ..=100.).contains(&usage.total.usage));
            assert!(usage.total.kernel <= usage.total.usage);
            assert_eq!(
                CpuUsage::from(&sample).processors.len(),
                usage.processors.len()
            );
        }

        #[test]
        fn samples_every_logical_processor() {
            let info = cpu_info().expect("cpu info");
            let mut collector = CpuCollector::new().expect("collector");
            for _ in 0..2 {
                let sample = collector.sample().expect("sample");
                assert_eq!(sample.processors.len(), info.logical_processors());
                let mut ids: Vec<_> = info
                    .cores
                    .iter()
                    .flat_map(|c| &c.logical)
                    .copied()
                    .collect();
                ids.sort();
                let sampled: Vec<_> = sample.processors.iter().map(|p| p.id).collect();
                assert_eq!(sampled, ids);
                assert!((0. ..=100.).contains(&sample.total.usage));
                assert!(sample.total.kernel <= sample.total.usage);
                assert!(sample.processes > 0 && sample.threads > sample.processes);
                assert!(sample.uptime > Duration::ZERO);
            }
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::cpu::{CpuInfo, CpuSample, CpuUsage};

    pub struct CpuCollector;

    impl CpuCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("CPU collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<CpuUsage> {
            anyhow::bail!("CPU collector is only available on Windows")
        }

        pub fn sample(&mut self) -> anyhow::Result<CpuSample> {
            anyhow::bail!("CPU collector is only available on Windows")
        }
    }

    pub fn cpu_info() -> anyhow::Result<CpuInfo> {
        anyhow::bail!("CPU information is only available on Windows")
    }
}
