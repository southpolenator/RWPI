//! GPUs: which there are, their engines and how busy each is, their memory and,
//! where the driver reports them, temperature, power and fan. Everything works
//! unelevated.
//!
//! DXCore lists the hardware adapters that do graphics (not NPUs, not the
//! software renderer). The graphics kernel names each engine (node) and counts
//! its running time, a running total (`D3DKMTQueryStatistics`, see
//! [`crate::collectors::graphics`]), so utilization per engine is computed between readings.
//! Sensors come from `D3DKMTQueryAdapterInfo(KMTQAITYPE_ADAPTERPERFDATA)`; drivers
//! can leave zeros for unsupported sensors. A fan can also be stopped.

#[cfg(all(windows, test))]
pub(crate) use imp::running_totals;
#[cfg(windows)]
pub use imp::{adapters, GpuCollector};
#[cfg(not(windows))]
pub use stub::{adapters, GpuCollector};

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use crate::model::gpu::{EngineInfo, EngineKind, GpuInfo, GpuSensors, GpuUsage, GpuUse};
    use anyhow::Context;
    use tracing::{debug, warn};
    use windows::Wdk::Graphics::Direct3D::{
        D3DKMT_ADAPTER_PERFDATA, D3DKMT_ADAPTER_PERFDATACAPS, D3DKMT_NODEMETADATA,
        DXGK_ENGINE_TYPE, DXGK_ENGINE_TYPE_3D, DXGK_ENGINE_TYPE_COPY, DXGK_ENGINE_TYPE_CRYPTO,
        DXGK_ENGINE_TYPE_OVERLAY, DXGK_ENGINE_TYPE_SCENE_ASSEMBLY, DXGK_ENGINE_TYPE_VIDEO_DECODE,
        DXGK_ENGINE_TYPE_VIDEO_ENCODE, DXGK_ENGINE_TYPE_VIDEO_PROCESSING,
        KMTQAITYPE_ADAPTERPERFDATA, KMTQAITYPE_ADAPTERPERFDATA_CAPS, KMTQAITYPE_NODEMETADATA,
    };
    use windows::Win32::Graphics::DXCore::{
        DedicatedAdapterMemory, IDXCoreAdapter, IsIntegrated, SharedSystemMemory,
        DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    };

    use crate::collectors::graphics::imp::{
        adapter_counts, adapter_id, adapters_with, description, driver_version, factory,
        is_hardware, node, property, ran_between, resident, AdapterHandle,
    };

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speeds (the
    /// UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);

    fn kind(engine: DXGK_ENGINE_TYPE) -> EngineKind {
        match engine {
            DXGK_ENGINE_TYPE_3D => EngineKind::ThreeD,
            DXGK_ENGINE_TYPE_VIDEO_DECODE => EngineKind::VideoDecode,
            DXGK_ENGINE_TYPE_VIDEO_ENCODE => EngineKind::VideoEncode,
            DXGK_ENGINE_TYPE_VIDEO_PROCESSING => EngineKind::VideoProcessing,
            DXGK_ENGINE_TYPE_SCENE_ASSEMBLY => EngineKind::SceneAssembly,
            DXGK_ENGINE_TYPE_COPY => EngineKind::Copy,
            DXGK_ENGINE_TYPE_OVERLAY => EngineKind::Overlay,
            DXGK_ENGINE_TYPE_CRYPTO => EngineKind::Crypto,
            _ => EngineKind::Other,
        }
    }

    /// Engine `node` of an open adapter, from the driver's metadata.
    fn engine(handle: &AdapterHandle, node: u32) -> EngineInfo {
        let mut metadata = D3DKMT_NODEMETADATA {
            NodeOrdinalAndAdapterIndex: node,
            ..Default::default()
        };
        if !handle.query(KMTQAITYPE_NODEMETADATA, &mut metadata) {
            return EngineInfo {
                kind: EngineKind::Other,
                driver_name: String::new(),
            };
        }
        // Copied out first: the structure is packed.
        let (name, engine_type) = ({ metadata.NodeData.FriendlyName }, {
            metadata.NodeData.EngineType
        });
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        EngineInfo {
            kind: kind(engine_type),
            driver_name: String::from_utf16_lossy(&name[..end]).trim().to_string(),
        }
    }

    fn describe(adapter: &IDXCoreAdapter) -> anyhow::Result<GpuInfo> {
        let id = adapter_id(adapter).context("adapter without a LUID")?;
        let (nodes, _) = adapter_counts(id)?;
        let handle = AdapterHandle::open(id)?;
        Ok(GpuInfo {
            id,
            name: description(adapter).unwrap_or_else(|| "GPU".into()),
            integrated: property::<u8>(adapter, IsIntegrated).is_some_and(|i| i != 0),
            engines: (0..nodes).map(|n| engine(&handle, n)).collect(),
            dedicated_memory: property(adapter, DedicatedAdapterMemory).unwrap_or(0),
            shared_memory: property(adapter, SharedSystemMemory).unwrap_or(0),
            driver_version: driver_version(adapter),
        })
    }

    /// The GPUs of this machine: hardware adapters that do graphics; empty when
    /// they cannot be listed. A one-off query (a few ms).
    pub fn adapters() -> Vec<GpuInfo> {
        let factory = match factory() {
            Ok(f) => f,
            Err(e) => {
                debug!("cannot list GPUs: {e:#}");
                return Vec::new();
            }
        };
        adapters_with(
            &factory,
            DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
            is_hardware,
        )
        .iter()
        .filter_map(|a| {
            describe(a)
                .inspect_err(|e| warn!("cannot describe a GPU: {e:#}"))
                .ok()
        })
        .collect()
    }

    struct SensorReader {
        handle: AdapterHandle,
        has_fan: bool,
    }

    impl SensorReader {
        fn open(id: u64) -> anyhow::Result<Self> {
            let handle = AdapterHandle::open(id)?;
            let mut caps = D3DKMT_ADAPTER_PERFDATACAPS::default();
            let has_fan =
                handle.query(KMTQAITYPE_ADAPTERPERFDATA_CAPS, &mut caps) && caps.MaxFanRPM > 0;
            Ok(Self { handle, has_fan })
        }

        fn performance_data(&self) -> Option<D3DKMT_ADAPTER_PERFDATA> {
            let mut perf = D3DKMT_ADAPTER_PERFDATA::default();
            self.handle
                .query(KMTQAITYPE_ADAPTERPERFDATA, &mut perf)
                .then_some(perf)
        }

        fn read(&mut self) -> GpuSensors {
            sensor_values(self.performance_data(), &mut self.has_fan)
        }
    }

    fn sensor_values(perf: Option<D3DKMT_ADAPTER_PERFDATA>, has_fan: &mut bool) -> GpuSensors {
        let Some(perf) = perf else {
            return GpuSensors::default();
        };
        // Even without a maximum, a running fan establishes support for later stops.
        *has_fan |= perf.FanRPM > 0;
        GpuSensors {
            temperature: (perf.Temperature > 0).then_some(perf.Temperature as f32 / 10.),
            power: (perf.Power > 0).then_some(perf.Power as f32 / 10.),
            fan_rpm: has_fan.then_some(perf.FanRPM),
            memory_frequency: (perf.MemoryFrequency > 0).then_some(perf.MemoryFrequency),
        }
    }

    /// One GPU at one moment.
    struct Reading {
        /// Running time per engine, running totals (see `ran_between`).
        busy: Vec<i64>,
        dedicated: u64,
        shared: u64,
        sensors: GpuSensors,
    }

    /// Running time of each of `gpu`'s engines, running totals.
    #[cfg(test)]
    pub(crate) fn running_totals(gpu: &GpuInfo) -> anyhow::Result<Vec<i64>> {
        (0..gpu.engines.len() as u32)
            .map(|n| node(gpu.id, n).map(|(time, _, _)| time))
            .collect()
    }

    pub struct GpuCollector {
        gpus: Vec<GpuInfo>,
        /// Kept open for the sensors; `None` where opening failed.
        sensors: Vec<Option<SensorReader>>,
        /// The previous reading of each GPU's engines, and when.
        previous: Option<(Instant, Vec<Vec<i64>>)>,
        /// The GPUs were listed again since [`take_relisted`](Self::take_relisted).
        relisted: bool,
    }

    fn open_all(gpus: &[GpuInfo]) -> Vec<Option<SensorReader>> {
        gpus.iter()
            .map(|g| {
                SensorReader::open(g.id)
                    .inspect_err(|e| debug!("GPU sensors unavailable: {e:#}"))
                    .ok()
            })
            .collect()
    }

    impl GpuCollector {
        /// Samples `gpus`, from [`adapters`].
        pub fn new(gpus: Vec<GpuInfo>) -> Self {
            Self {
                sensors: open_all(&gpus),
                gpus,
                previous: None,
                relisted: false,
            }
        }

        /// The GPUs as listed again after one went away (its driver restarted,
        /// which gives it a new LUID), once.
        pub fn take_relisted(&mut self) -> Option<Vec<GpuInfo>> {
            std::mem::take(&mut self.relisted).then(|| self.gpus.clone())
        }

        /// Use since the previous reading (over a fresh 200 ms span the first
        /// time, or after a pause). A GPU that cannot be read has the GPUs listed
        /// again.
        pub fn usage(&mut self) -> anyhow::Result<GpuUsage> {
            match self.try_usage() {
                Ok(usage) => Ok(usage),
                Err(e) => {
                    debug!("GPU statistics unavailable, listing GPUs again: {e:#}");
                    self.gpus = adapters();
                    self.sensors = open_all(&self.gpus);
                    self.previous = None;
                    self.relisted = true;
                    self.try_usage()
                }
            }
        }

        fn read_all(&mut self) -> anyhow::Result<Vec<Reading>> {
            self.gpus
                .iter()
                .zip(&mut self.sensors)
                .map(|(gpu, sensors)| {
                    let busy = (0..gpu.engines.len() as u32)
                        .map(|n| node(gpu.id, n).map(|(time, _, _)| time))
                        .collect::<anyhow::Result<_>>()?;
                    let (dedicated, shared) = resident(gpu.id)?;
                    Ok(Reading {
                        busy,
                        dedicated,
                        shared,
                        sensors: sensors.as_mut().map(SensorReader::read).unwrap_or_default(),
                    })
                })
                .collect()
        }

        fn try_usage(&mut self) -> anyhow::Result<GpuUsage> {
            let fits = |busy: &Vec<Vec<i64>>| {
                busy.len() == self.gpus.len()
                    && busy
                        .iter()
                        .zip(&self.gpus)
                        .all(|(b, g)| b.len() == g.engines.len())
            };
            let (start, before) = match self
                .previous
                .take()
                .filter(|(at, busy)| at.elapsed() <= MAX_RATE_SPAN && fits(busy))
            {
                Some(previous) => previous,
                None => {
                    let busy = self.read_all()?.into_iter().map(|r| r.busy).collect();
                    (Instant::now(), busy)
                }
            };
            if let Some(left) = MIN_RATE_SPAN.checked_sub(start.elapsed()) {
                std::thread::sleep(left);
            }
            let readings = self.read_all()?;
            let now = Instant::now();
            let span = (now - start).as_secs_f64();
            let gpus = self
                .gpus
                .iter()
                .zip(&readings)
                .zip(&before)
                .map(|((info, r), before)| GpuUse {
                    id: info.id,
                    engines: r
                        .busy
                        .iter()
                        .zip(before)
                        .map(|(now, before)| {
                            let busy = ran_between(*before, *now).as_secs_f64();
                            (busy / span * 100.).clamp(0., 100.) as f32
                        })
                        .collect(),
                    dedicated: r.dedicated,
                    shared: r.shared,
                    sensors: r.sensors,
                })
                .collect();
            self.previous = Some((now, readings.into_iter().map(|r| r.busy).collect()));
            Ok(GpuUsage { gpus })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn sensor_units_and_stopped_fan() {
            let zero = Some(D3DKMT_ADAPTER_PERFDATA::default());
            let mut has_fan = false;
            assert_eq!(sensor_values(zero, &mut has_fan), GpuSensors::default());

            let running = D3DKMT_ADAPTER_PERFDATA {
                Temperature: 667,
                Power: 1004,
                FanRPM: 1857,
                MemoryFrequency: 10_801_000_000,
                ..Default::default()
            };
            assert_eq!(
                sensor_values(Some(running), &mut has_fan),
                GpuSensors {
                    temperature: Some(66.7),
                    power: Some(100.4),
                    fan_rpm: Some(1857),
                    memory_frequency: Some(10_801_000_000),
                }
            );
            assert_eq!(sensor_values(None, &mut has_fan), GpuSensors::default());
            assert_eq!(sensor_values(zero, &mut has_fan).fan_rpm, Some(0));
        }

        #[test]
        #[ignore = "manual comparison with the card vendor's monitoring tool"]
        fn sensor_readings() -> anyhow::Result<()> {
            for gpu in adapters() {
                let mut reader = SensorReader::open(gpu.id)?;
                println!("{} {:?}", gpu.name, gpu.driver_version);
                println!("Fan advertised: {}", reader.has_fan);
                let perf = reader.performance_data();
                println!("{perf:?}");
                println!("{:?}", sensor_values(perf, &mut reader.has_fan));
            }
            Ok(())
        }

        /// Live: every GPU listed has its engines named and can be sampled, with
        /// sensible figures.
        #[test]
        fn samples_every_gpu_listed() {
            let gpus = adapters();
            for gpu in &gpus {
                assert!(!gpu.engines.is_empty(), "{gpu:?}");
                assert!(!gpu.name.is_empty());
                eprintln!(
                    "{} (integrated {}): {}",
                    gpu.name,
                    gpu.integrated,
                    gpu.engine_names().join(", ")
                );
            }
            let mut collector = GpuCollector::new(gpus.clone());
            let usage = collector.usage().expect("GPU usage");
            assert_eq!(usage.gpus.len(), gpus.len());
            for (u, info) in usage.gpus.iter().zip(&gpus) {
                assert_eq!(u.engines.len(), info.engines.len());
                assert!(u.engines.iter().all(|e| (0. ..=100.).contains(e)), "{u:?}");
            }
            let again = collector.usage().expect("second reading");
            assert_eq!(again.gpus.len(), gpus.len());
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::gpu::{GpuInfo, GpuUsage};

    pub fn adapters() -> Vec<GpuInfo> {
        Vec::new()
    }

    pub struct GpuCollector;

    impl GpuCollector {
        pub fn new(_gpus: Vec<GpuInfo>) -> Self {
            Self
        }

        pub fn take_relisted(&mut self) -> Option<Vec<GpuInfo>> {
            None
        }

        pub fn usage(&mut self) -> anyhow::Result<GpuUsage> {
            anyhow::bail!("the GPU collector is only available on Windows")
        }
    }
}
