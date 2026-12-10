//! NPUs (neural processing units): which there are and how busy they are.
//! Everything works unelevated.
//!
//! DXCore lists the NPUs: adapters with the NPU hardware-type attribute
//! (Windows 11 24H2 on), or before it, machine-learning adapters without
//! graphics. Their use comes from the graphics kernel's statistics
//! (`D3DKMTQueryStatistics`, see [`crate::graphics`]), which Windows keeps for
//! NPUs as for GPUs: each engine's (node's) running time, a running total, and
//! clock speed, and the memory resident in each segment.

#[cfg(all(windows, test))]
pub(crate) use imp::running_total;
#[cfg(windows)]
pub use imp::{adapters, NpuCollector};
#[cfg(not(windows))]
pub use stub::{adapters, NpuCollector};

#[cfg(windows)]
mod imp {
    use std::time::{Duration, Instant};

    use anyhow::Context;
    use rwpi_core::npu::{utilization, NpuInfo, NpuUsage, NpuUse};
    use tracing::{debug, warn};
    use windows::Wdk::Graphics::Direct3D::D3DKMT_QUERYSTATISTICS_NODE;
    use windows::Win32::Graphics::DXCore::{
        DedicatedAdapterMemory, DriverDescription, DriverVersion, IDXCoreAdapter,
        SharedSystemMemory, DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS,
    };

    use crate::graphics::imp::{
        adapter_counts, adapter_id, adapters_with, factory, is_hardware, property, resident,
        statistics, GENERIC_ML_ATTRIBUTE, NPU_ATTRIBUTE,
    };

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speed (4 s).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(10);

    /// Running time is counted in 100 ns units.
    fn from_100ns(ticks: i64) -> Duration {
        Duration::from_nanos(u64::try_from(ticks).unwrap_or(0).saturating_mul(100))
    }

    /// One engine's running time (a running total) and clock speeds (Hz).
    fn node(id: u64, node: u32) -> anyhow::Result<(Duration, u64, u64)> {
        let stats = statistics(id, D3DKMT_QUERYSTATISTICS_NODE, |s| {
            s.Anonymous.QueryNode.NodeId = node;
        })?;
        // SAFETY: a node query fills `NodeInformation`.
        let info = unsafe { stats.QueryResult.NodeInformation };
        Ok((
            from_100ns(info.GlobalInformation.RunningTime),
            info.NodePerfData.Frequency,
            info.NodePerfData.MaxFrequency,
        ))
    }

    fn description(adapter: &IDXCoreAdapter) -> Option<String> {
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

    fn describe(adapter: &IDXCoreAdapter) -> anyhow::Result<NpuInfo> {
        let id = adapter_id(adapter).context("adapter without a LUID")?;
        let (engines, _) = adapter_counts(id)?;
        let max_frequency = (0..engines)
            .filter_map(|n| node(id, n).ok())
            .map(|(_, _, max)| max)
            .max()
            .filter(|&hz| hz > 0);
        let driver_version = property::<u64>(adapter, DriverVersion)
            .filter(|&v| v != 0)
            .map(|v| {
                format!(
                    "{}.{}.{}.{}",
                    v >> 48,
                    (v >> 32) & 0xffff,
                    (v >> 16) & 0xffff,
                    v & 0xffff
                )
            });
        Ok(NpuInfo {
            id,
            name: description(adapter).unwrap_or_else(|| "NPU".into()),
            engines: engines.max(1),
            dedicated_memory: property(adapter, DedicatedAdapterMemory).unwrap_or(0),
            shared_memory: property(adapter, SharedSystemMemory).unwrap_or(0),
            max_frequency,
            driver_version,
        })
    }

    fn list() -> anyhow::Result<Vec<NpuInfo>> {
        let factory = factory()?;
        let mut adapters = adapters_with(&factory, NPU_ATTRIBUTE, |_| true);
        if adapters.is_empty() {
            // Before Windows 11 24H2: machine-learning hardware without graphics.
            adapters = adapters_with(&factory, GENERIC_ML_ATTRIBUTE, |a| {
                // SAFETY: the attribute pointer is valid for the call.
                let graphics =
                    unsafe { a.IsAttributeSupported(&DXCORE_ADAPTER_ATTRIBUTE_D3D12_GRAPHICS) };
                !graphics && is_hardware(a)
            });
        }
        Ok(adapters
            .iter()
            .filter_map(|a| {
                describe(a)
                    .inspect_err(|e| warn!("cannot describe an NPU: {e:#}"))
                    .ok()
            })
            .collect())
    }

    /// The NPUs of this machine (most have none or one); empty when they cannot
    /// be listed. A one-off query (~3 ms, loading DXCore the first time).
    pub fn adapters() -> Vec<NpuInfo> {
        list()
            .inspect_err(|e| debug!("cannot list NPUs: {e:#}"))
            .unwrap_or_default()
    }

    /// One NPU at one moment.
    struct Reading {
        /// Running time of all its engines, a running total.
        busy: Duration,
        frequency: Option<u64>,
        dedicated: u64,
        shared: u64,
    }

    /// Running time of all of `npu`'s engines, a running total.
    #[cfg(test)]
    pub(crate) fn running_total(npu: &NpuInfo) -> anyhow::Result<Duration> {
        Ok(read(npu)?.busy)
    }

    fn read(npu: &NpuInfo) -> anyhow::Result<Reading> {
        let (engines, _) = adapter_counts(npu.id)?;
        let mut busy = Duration::ZERO;
        let mut frequency = 0;
        for n in 0..engines {
            let (time, hz, _) = node(npu.id, n)?;
            busy += time;
            frequency = frequency.max(hz);
        }
        let (dedicated, shared) = resident(npu.id)?;
        Ok(Reading {
            busy,
            frequency: (frequency > 0).then_some(frequency),
            dedicated,
            shared,
        })
    }

    pub struct NpuCollector {
        npus: Vec<NpuInfo>,
        /// The previous reading of each NPU's running time, and when.
        previous: Option<(Instant, Vec<Duration>)>,
        /// The NPUs were listed again since [`take_relisted`](Self::take_relisted).
        relisted: bool,
    }

    impl NpuCollector {
        /// Samples `npus`, from [`adapters`].
        pub fn new(npus: Vec<NpuInfo>) -> Self {
            Self {
                npus,
                previous: None,
                relisted: false,
            }
        }

        /// The NPUs as listed again after one went away (its driver restarted,
        /// which gives it a new LUID), once.
        pub fn take_relisted(&mut self) -> Option<Vec<NpuInfo>> {
            std::mem::take(&mut self.relisted).then(|| self.npus.clone())
        }

        /// Use since the previous reading (over a fresh 200 ms span the first
        /// time, or after a pause). An NPU that cannot be read has the NPUs listed
        /// again.
        pub fn usage(&mut self) -> anyhow::Result<NpuUsage> {
            match self.try_usage() {
                Ok(usage) => Ok(usage),
                Err(e) => {
                    debug!("NPU statistics unavailable, listing NPUs again: {e:#}");
                    self.npus = adapters();
                    self.previous = None;
                    self.relisted = true;
                    self.try_usage()
                }
            }
        }

        fn read_all(&self) -> anyhow::Result<Vec<Reading>> {
            self.npus.iter().map(read).collect()
        }

        fn try_usage(&mut self) -> anyhow::Result<NpuUsage> {
            let (start, before) =
                match self.previous.take().filter(|(at, busy)| {
                    at.elapsed() <= MAX_RATE_SPAN && busy.len() == self.npus.len()
                }) {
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
            let span = now - start;
            let npus = self
                .npus
                .iter()
                .zip(&readings)
                .zip(&before)
                .map(|((info, r), before)| NpuUse {
                    id: info.id,
                    utilization: utilization(r.busy.saturating_sub(*before), span, info.engines),
                    frequency: r.frequency,
                    dedicated: r.dedicated,
                    shared: r.shared,
                })
                .collect();
            self.previous = Some((now, readings.iter().map(|r| r.busy).collect()));
            Ok(NpuUsage { npus })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Live: every NPU listed can be sampled, with sensible figures.
        #[test]
        fn samples_every_npu_listed() {
            let npus = adapters();
            for npu in &npus {
                assert!(npu.engines >= 1, "{npu:?}");
                assert!(!npu.name.is_empty());
            }
            let mut collector = NpuCollector::new(npus.clone());
            let usage = collector.usage().expect("NPU usage");
            assert_eq!(usage.npus.len(), npus.len());
            for u in &usage.npus {
                assert!((0. ..=100.).contains(&u.utilization), "{u:?}");
            }
            let again = collector.usage().expect("second reading");
            assert_eq!(again.npus.len(), npus.len());
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use rwpi_core::npu::{NpuInfo, NpuUsage};

    pub fn adapters() -> Vec<NpuInfo> {
        Vec::new()
    }

    pub struct NpuCollector;

    impl NpuCollector {
        pub fn new(_npus: Vec<NpuInfo>) -> Self {
            Self
        }

        pub fn take_relisted(&mut self) -> Option<Vec<NpuInfo>> {
            None
        }

        pub fn usage(&mut self) -> anyhow::Result<NpuUsage> {
            anyhow::bail!("the NPU collector is only available on Windows")
        }
    }
}
