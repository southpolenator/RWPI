//! Graphics adapters (GPUs and NPUs) as the graphics kernel sees them: which
//! hardware adapters there are, the system RAM they hold for their work, and how
//! much of it each process holds. Everything works unelevated.
//!
//! An adapter's memory comes in segments: its own memory (VRAM of a discrete
//! card; for an integrated GPU, memory the firmware set aside, which Windows
//! reports as hardware reserved) and apertures, which are system RAM. Only the
//! apertures' resident bytes are RAM that Windows counts as in use.
//! `D3DKMTQueryStatistics` reads them per adapter (microseconds); PDH's
//! `GPU Process Memory(*)\Shared Usage` per process and adapter.

#[cfg(windows)]
pub use imp::{allocations, hardware_adapters, ram_resident, DeviceMemory};
#[cfg(not(windows))]
pub use stub::{allocations, hardware_adapters, ram_resident, DeviceMemory};

#[cfg(windows)]
pub(crate) mod imp {
    use std::collections::HashMap;
    use std::time::Duration;

    use anyhow::Context;
    use tracing::debug;
    use windows::core::{GUID, HSTRING, PCWSTR};
    use windows::Wdk::Graphics::Direct3D::{
        D3DKMTCloseAdapter, D3DKMTOpenAdapterFromLuid, D3DKMTQueryAdapterInfo,
        D3DKMTQueryStatistics, D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID,
        D3DKMT_QUERYADAPTERINFO, D3DKMT_QUERYSTATISTICS, D3DKMT_QUERYSTATISTICS_ADAPTER,
        D3DKMT_QUERYSTATISTICS_NODE, D3DKMT_QUERYSTATISTICS_SEGMENT, D3DKMT_QUERYSTATISTICS_TYPE,
        KMTQUERYADAPTERINFOTYPE,
    };
    use windows::Win32::Foundation::LUID;
    use windows::Win32::Graphics::DXCore::{
        DXCoreAdapterProperty, DXCoreCreateAdapterFactory, DriverDescription, DriverVersion,
        IDXCoreAdapter, IDXCoreAdapterFactory, IDXCoreAdapterList, InstanceLuid, IsHardware,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE, DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    };
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};

    use crate::collectors::pdh::{self, read_array};

    /// `DXCORE_HARDWARE_TYPE_ATTRIBUTE_NPU` (dxcore_interface.h, SDK 10.0.26100);
    /// missing from the `windows` crate.
    pub(crate) const NPU_ATTRIBUTE: GUID = GUID::from_u128(0xd46140c4_add7_451b_9e56_06fe8c3b58ed);
    /// `DXCORE_ADAPTER_ATTRIBUTE_D3D12_GENERIC_ML`; missing from the `windows`
    /// crate.
    pub(crate) const GENERIC_ML_ATTRIBUTE: GUID =
        GUID::from_u128(0xb71b0d41_1088_422f_a27c_0250b7d3a988);

    fn luid(id: u64) -> LUID {
        LUID {
            LowPart: id as u32,
            HighPart: (id >> 32) as i32,
        }
    }

    /// How PDH's GPU counters name an adapter: "luid_0x00000000_0x00044AB9".
    pub(crate) fn luid_instance(id: u64) -> String {
        format!("luid_0x{:08X}_0x{:08X}", id >> 32, id as u32)
    }

    /// Statistics of `kind` for the adapter `id`; `query` sets the query's
    /// parameters (node or segment).
    pub(crate) fn statistics(
        id: u64,
        kind: D3DKMT_QUERYSTATISTICS_TYPE,
        query: impl FnOnce(&mut D3DKMT_QUERYSTATISTICS),
    ) -> anyhow::Result<D3DKMT_QUERYSTATISTICS> {
        let mut stats = D3DKMT_QUERYSTATISTICS {
            Type: kind,
            AdapterLuid: luid(id),
            ..Default::default()
        };
        query(&mut stats);
        // SAFETY: `stats` is a valid, initialized query; the call writes only into
        // its result union.
        unsafe { D3DKMTQueryStatistics(&stats) }
            .ok()
            .with_context(|| {
                format!(
                    "D3DKMTQueryStatistics({}, type {})",
                    luid_instance(id),
                    kind.0
                )
            })?;
        Ok(stats)
    }

    /// Engines and memory segments of adapter `id`.
    pub(crate) fn adapter_counts(id: u64) -> anyhow::Result<(u32, u32)> {
        let stats = statistics(id, D3DKMT_QUERYSTATISTICS_ADAPTER, |_| {})?;
        // SAFETY: an adapter query fills `AdapterInformation`.
        let info = unsafe { stats.QueryResult.AdapterInformation };
        Ok((info.NodeCount, info.NbSegments))
    }

    /// An open adapter, for `D3DKMTQueryAdapterInfo`; closed on drop.
    pub(crate) struct AdapterHandle(u32);

    impl AdapterHandle {
        pub(crate) fn open(id: u64) -> anyhow::Result<Self> {
            let mut open = D3DKMT_OPENADAPTERFROMLUID {
                AdapterLuid: luid(id),
                hAdapter: 0,
            };
            // SAFETY: `open` is a valid in/out structure.
            unsafe { D3DKMTOpenAdapterFromLuid(&mut open) }
                .ok()
                .with_context(|| format!("D3DKMTOpenAdapterFromLuid({})", luid_instance(id)))?;
            Ok(Self(open.hAdapter))
        }

        /// Adapter information of `kind` into `data`, whose type the kind defines.
        pub(crate) fn query<T>(&self, kind: KMTQUERYADAPTERINFOTYPE, data: &mut T) -> bool {
            let mut query = D3DKMT_QUERYADAPTERINFO {
                hAdapter: self.0,
                Type: kind,
                pPrivateDriverData: std::ptr::from_mut(data).cast(),
                PrivateDriverDataSize: size_of::<T>() as u32,
            };
            // SAFETY: the handle is open and `data` is writable for the size given,
            // the size of the structure `kind` asks for.
            unsafe { D3DKMTQueryAdapterInfo(&mut query) }.is_ok()
        }
    }

    impl Drop for AdapterHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was opened by `open` and is closed once.
            let _ = unsafe { D3DKMTCloseAdapter(&D3DKMT_CLOSEADAPTER { hAdapter: self.0 }) };
        }
    }

    /// Running time between two readings of a running total in 100 ns units.
    /// Totals can be negative (measured: the GPU's 3D engine, for the window
    /// manager and the engine as a whole, by a fixed offset), so only differences
    /// mean anything; a total that went down counts as nothing.
    pub(crate) fn ran_between(before: i64, now: i64) -> Duration {
        let ticks = u64::try_from(now.wrapping_sub(before)).unwrap_or(0);
        Duration::from_nanos(ticks.saturating_mul(100))
    }

    /// One engine's (node's) running time, a running total over every process in
    /// 100 ns units (see [`ran_between`]), and its current and highest clock speed
    /// (Hz; 0 when not reported).
    pub(crate) fn node(id: u64, node: u32) -> anyhow::Result<(i64, u64, u64)> {
        let stats = statistics(id, D3DKMT_QUERYSTATISTICS_NODE, |s| {
            s.Anonymous.QueryNode.NodeId = node;
        })?;
        // SAFETY: a node query fills `NodeInformation`.
        let info = unsafe { stats.QueryResult.NodeInformation };
        Ok((
            info.GlobalInformation.RunningTime,
            info.NodePerfData.Frequency,
            info.NodePerfData.MaxFrequency,
        ))
    }

    /// The adapter's name, as its driver gives it.
    pub(crate) fn description(adapter: &IDXCoreAdapter) -> Option<String> {
        // SAFETY: the buffer is as large as DXCore says the property is.
        unsafe {
            let size = adapter.GetPropertySize(DriverDescription).ok()?;
            let mut text = vec![0u8; size];
            adapter
                .GetProperty(DriverDescription, size, text.as_mut_ptr().cast())
                .ok()?;
            let end = text.iter().position(|&b| b == 0).unwrap_or(text.len());
            Some(String::from_utf8_lossy(&text[..end]).trim().to_string())
        }
    }

    /// "32.0.101.8991"; `None` when the driver reports none.
    pub(crate) fn driver_version(adapter: &IDXCoreAdapter) -> Option<String> {
        property::<u64>(adapter, DriverVersion)
            .filter(|&v| v != 0)
            .map(|v| {
                format!(
                    "{}.{}.{}.{}",
                    v >> 48,
                    (v >> 32) & 0xffff,
                    (v >> 16) & 0xffff,
                    v & 0xffff
                )
            })
    }

    /// Bytes resident in a segment, and whether it is shared system memory (an
    /// aperture) rather than the adapter's own.
    pub(crate) fn segment(id: u64, segment: u32) -> anyhow::Result<(u64, bool)> {
        let stats = statistics(id, D3DKMT_QUERYSTATISTICS_SEGMENT, |s| {
            s.Anonymous.QuerySegment.SegmentId = segment;
        })?;
        // SAFETY: a segment query fills `SegmentInformation`.
        let info = unsafe { stats.QueryResult.SegmentInformation };
        Ok((info.BytesResident, info.Aperture != 0))
    }

    /// Bytes resident in adapter `id`'s own memory and in system RAM.
    pub(crate) fn resident(id: u64) -> anyhow::Result<(u64, u64)> {
        let (_, segments) = adapter_counts(id)?;
        let (mut dedicated, mut shared) = (0, 0);
        for s in 0..segments {
            match segment(id, s)? {
                (bytes, true) => shared += bytes,
                (bytes, false) => dedicated += bytes,
            }
        }
        Ok((dedicated, shared))
    }

    /// A fixed-size property of `adapter`; `None` when it has none.
    pub(crate) fn property<T: Copy + Default>(
        adapter: &IDXCoreAdapter,
        property: DXCoreAdapterProperty,
    ) -> Option<T> {
        let mut value = T::default();
        // SAFETY: `value` is writable for `size_of::<T>()` bytes, the size the
        // caller picked for the property.
        unsafe {
            if !adapter.IsPropertySupported(property) {
                return None;
            }
            adapter
                .GetProperty(
                    property,
                    size_of::<T>(),
                    std::ptr::from_mut(&mut value).cast(),
                )
                .ok()?;
        }
        Some(value)
    }

    /// The adapter's LUID as one number.
    pub(crate) fn adapter_id(adapter: &IDXCoreAdapter) -> Option<u64> {
        let luid: LUID = property(adapter, InstanceLuid)?;
        Some((u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart))
    }

    pub(crate) fn is_hardware(adapter: &IDXCoreAdapter) -> bool {
        property::<u8>(adapter, IsHardware).is_some_and(|h| h != 0)
    }

    pub(crate) fn factory() -> anyhow::Result<IDXCoreAdapterFactory> {
        // SAFETY: no preconditions; DXCore needs no COM initialization.
        unsafe { DXCoreCreateAdapterFactory() }.context("DXCoreCreateAdapterFactory")
    }

    /// The adapters with `attribute` that `keep` accepts; none when DXCore does not
    /// know the attribute (older Windows).
    pub(crate) fn adapters_with(
        factory: &IDXCoreAdapterFactory,
        attribute: GUID,
        keep: impl Fn(&IDXCoreAdapter) -> bool,
    ) -> Vec<IDXCoreAdapter> {
        // SAFETY: the attribute slice is valid for the call.
        let list: IDXCoreAdapterList = match unsafe { factory.CreateAdapterList(&[attribute]) } {
            Ok(list) => list,
            Err(e) => {
                debug!("no adapter list for attribute {attribute:?}: {e}");
                return Vec::new();
            }
        };
        // SAFETY: indices are below the list's count.
        unsafe {
            (0..list.GetAdapterCount())
                .filter_map(|i| list.GetAdapter::<IDXCoreAdapter>(i).ok())
                .filter(|a| keep(a))
                .collect()
        }
    }

    /// The LUIDs of every hardware GPU and NPU: adapters that do graphics,
    /// compute or machine learning, without software renderers (Microsoft Basic
    /// Render Driver), whose memory is ordinary process memory. Empty when they
    /// cannot be listed. A one-off query (~3 ms).
    pub fn hardware_adapters() -> Vec<u64> {
        let factory = match factory() {
            Ok(f) => f,
            Err(e) => {
                debug!("cannot list graphics adapters: {e:#}");
                return Vec::new();
            }
        };
        let mut ids: Vec<u64> = [
            DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
            DXCORE_ADAPTER_ATTRIBUTE_D3D12_CORE_COMPUTE,
            GENERIC_ML_ATTRIBUTE,
            NPU_ATTRIBUTE,
        ]
        .into_iter()
        .flat_map(|attribute| adapters_with(&factory, attribute, is_hardware))
        .filter_map(|a| adapter_id(&a))
        .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }

    /// Every GPU and NPU allocation with its size, creator, users and residency,
    /// from a short event trace of the graphics kernel replaying its state (see
    /// [`crate::model::gpu::split`] to share them out). Needs administrator rights.
    pub fn allocations() -> anyhow::Result<Vec<crate::model::gpu::GpuAllocation>> {
        crate::collectors::etw::gpu_allocations(Duration::from_millis(300), Duration::from_secs(5))
    }

    /// System RAM resident for `adapters`' work: their apertures' resident bytes.
    pub fn ram_resident(adapters: &[u64]) -> anyhow::Result<u64> {
        adapters
            .iter()
            .map(|&id| resident(id).map(|(_, shared)| shared))
            .sum()
    }

    /// System RAM each process holds for work on the given adapters, from PDH.
    /// Exact and additive for NPUs; not for GPUs, whose shared surfaces count in
    /// every process that opened them.
    pub struct DeviceMemory {
        query: pdh::Query,
        counters: Vec<PDH_HCOUNTER>,
    }

    impl DeviceMemory {
        /// Counts the memory of `adapters` (NPUs: see the type).
        pub fn new(adapters: &[u64]) -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let counters = adapters
                .iter()
                .map(|&id| {
                    let path = HSTRING::from(format!(
                        r"\GPU Process Memory(*{}*)\Shared Usage",
                        luid_instance(id)
                    ));
                    query.add(PCWSTR(path.as_ptr()))
                })
                .collect::<anyhow::Result<_>>()?;
            Ok(Self { query, counters })
        }

        /// Bytes of system RAM each PID holds for the adapters' work; PIDs without
        /// any are left out.
        pub fn by_pid(&self) -> anyhow::Result<HashMap<u32, u64>> {
            // PDH rejects a query with no counters, e.g. on a PC without an NPU.
            if self.counters.is_empty() {
                return Ok(HashMap::new());
            }
            self.query.collect()?;
            let mut by_pid = HashMap::new();
            for &counter in &self.counters {
                for (name, bytes) in read_array(counter, PDH_FMT(0))? {
                    if let Some(pid) = pid_of(&name) {
                        *by_pid.entry(pid).or_default() += bytes.max(0.) as u64;
                    }
                }
            }
            by_pid.retain(|_, bytes| *bytes > 0);
            Ok(by_pid)
        }
    }

    /// The PID at the start of a GPU counter instance name ("pid_1234_luid_…").
    pub(crate) fn pid_of(instance: &str) -> Option<u32> {
        instance
            .strip_prefix("pid_")?
            .split('_')
            .next()?
            .parse()
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn names_adapters_and_pids_as_pdh_does() {
            assert_eq!(luid_instance(0x44AB9), "luid_0x00000000_0x00044AB9");
            assert_eq!(
                luid_instance(0x0000_0001_8000_0001),
                "luid_0x00000001_0x80000001"
            );
            let l = luid(0x0000_0001_8000_0001);
            assert_eq!((l.HighPart, l.LowPart), (1, 0x8000_0001));
            assert_eq!(
                pid_of("pid_12296_luid_0x00000000_0x00044AB9_phys_0_eng_0_engtype_Neural"),
                Some(12296)
            );
            assert_eq!(pid_of("pid_4_luid_0x00000000_0x00044AB9_phys_0"), Some(4));
            assert_eq!(pid_of("luid_0x00000000_0x00044AB9_phys_0"), None);
        }

        /// Live: NPU memory per process adds up to about the NPUs' own (both change
        /// while they are read). A GPU's does not (shared surfaces count in every
        /// process that opened them: measured 6.5 GB over processes against 715
        /// MB resident), so only NPUs are counted per process.
        #[test]
        fn npu_memory_per_process_adds_up_to_the_npus() {
            let adapters = hardware_adapters();
            let npus: Vec<u64> = crate::collectors::npu::adapters()
                .iter()
                .map(|n| n.id)
                .collect();
            assert!(
                npus.iter().all(|id| adapters.contains(id)),
                "NPUs are hardware"
            );
            let all = ram_resident(&adapters).expect("adapter statistics");
            let total = ram_resident(&npus).expect("NPU statistics");
            let by_pid = DeviceMemory::new(&npus)
                .expect("PDH GPU counters")
                .by_pid()
                .expect("reading");
            let processes: u64 = by_pid.values().sum();
            eprintln!(
                "{} hardware adapters, {} MB in RAM; NPUs {} MB, their processes {} MB \
                 ({} of them)",
                adapters.len(),
                all >> 20,
                total >> 20,
                processes >> 20,
                by_pid.len()
            );
            let diff = total.abs_diff(processes);
            assert!(
                diff <= total / 10 + (64 << 20),
                "processes {processes} against the adapters' {total}"
            );
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use std::collections::HashMap;

    pub fn hardware_adapters() -> Vec<u64> {
        Vec::new()
    }

    pub fn ram_resident(_adapters: &[u64]) -> anyhow::Result<u64> {
        anyhow::bail!("graphics adapters are only available on Windows")
    }

    pub fn allocations() -> anyhow::Result<Vec<crate::model::gpu::GpuAllocation>> {
        anyhow::bail!("graphics adapters are only available on Windows")
    }

    pub struct DeviceMemory;

    impl DeviceMemory {
        pub fn new(_adapters: &[u64]) -> anyhow::Result<Self> {
            anyhow::bail!("graphics adapters are only available on Windows")
        }

        pub fn by_pid(&self) -> anyhow::Result<HashMap<u32, u64>> {
            anyhow::bail!("graphics adapters are only available on Windows")
        }
    }
}
