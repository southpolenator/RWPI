//! The data provider: one place that samples, caches and hands out data, so views
//! and widgets that show the same data share one sample of it.
//!
//! Each kind of data lives in an entity ([`CpuData`], [`MemoryData`],
//! [`NetworkData`], [`DiskData`], [`GpuData`], [`NpuData`], [`BluetoothData`], [`PowerData`],
//! [`AppsData`]) that owns a worker thread and the latest values. Consumers hold a
//! [`Demand`](worker::Demand) for what they show, with the schedule they need; the
//! worker samples a source as often as its most frequent demand asks, at once when
//! there is no data yet (lazily), and not at all when nobody demands it. Consumers
//! `observe` the entity and read the cached values when it changes, so data reaches
//! every consumer from one sample, without polling.

pub mod apps;
pub mod bluetooth;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod npu;
pub mod power;

use rwpi_data::provider::channel;
pub use rwpi_data::provider::worker;

use std::time::Instant;

use gpui::{App, AppContext, Entity, Global};
use rwpi_data::service::client::OtherVersion;
use rwpi_data::service::source::installed_chart_history;

pub use apps::AppsData;
pub use bluetooth::BluetoothData;
pub use cpu::CpuData;
pub use disk::DiskData;
pub use gpu::GpuData;
pub use memory::MemoryData;
pub use network::NetworkData;
pub use npu::NpuData;
pub use power::PowerData;
pub use worker::Schedule;

pub struct DataProvider {
    pub cpu: Entity<CpuData>,
    pub memory: Entity<MemoryData>,
    pub network: Entity<NetworkData>,
    pub disk: Entity<DiskData>,
    pub gpu: Entity<GpuData>,
    pub npu: Entity<NpuData>,
    pub bluetooth: Entity<BluetoothData>,
    pub power: Entity<PowerData>,
    pub apps: Entity<AppsData>,
    /// What connecting at startup found out about the installed RWPI service.
    pub service: Entity<ServiceCheck>,
}

/// What connecting at startup found out about the installed RWPI service.
#[derive(Default)]
pub struct ServiceCheck {
    /// The service is another build of RWPI, which this one cannot use.
    pub other_version: Option<OtherVersion>,
}

impl Global for DataProvider {}

impl DataProvider {
    /// Starts the provider; needs the [`Settings`](crate::settings::Settings) global.
    pub fn init(cx: &mut App) {
        let provider = DataProvider {
            cpu: cx.new(CpuData::new),
            memory: cx.new(MemoryData::new),
            network: cx.new(NetworkData::new),
            disk: cx.new(DiskData::new),
            gpu: cx.new(GpuData::new),
            npu: cx.new(NpuData::new),
            bluetooth: cx.new(BluetoothData::new),
            power: cx.new(PowerData::new),
            apps: cx.new(AppsData::new),
            service: cx.new(|_| ServiceCheck::default()),
        };
        let charts = (
            provider.cpu.clone(),
            provider.memory.clone(),
            provider.network.clone(),
            provider.disk.clone(),
            provider.gpu.clone(),
            provider.npu.clone(),
            provider.bluetooth.clone(),
            provider.power.clone(),
        );
        let service = provider.service.clone();
        cx.set_global(provider);
        // The RWPI service's chart history, if it keeps one, for the time before
        // this process started; fetched once, off the UI thread. Connecting also
        // tells whether the service is another build (`ServiceCheck`).
        cx.spawn(async move |cx| {
            let fetched = cx
                .background_spawn(async { installed_chart_history() })
                .await;
            let history = match fetched {
                Ok(Some(history)) => history,
                Ok(None) => return,
                Err(e) => {
                    if let Some(&other) = e.downcast_ref::<OtherVersion>() {
                        tracing::info!("the installed RWPI service is another build: {other}");
                        cx.update(|cx| {
                            service.update(cx, |check, cx| {
                                check.other_version = Some(other);
                                cx.notify();
                            })
                        });
                    } else {
                        tracing::warn!("cannot fetch the service's chart history: {e:#}");
                    }
                    return;
                }
            };
            let now = Instant::now();
            tracing::info!(
                "chart history from the RWPI service: {} s",
                history.cpu.first().map_or(0, |r| r.age.as_secs())
            );
            let (cpu, memory, network, disk, gpu, npu, bluetooth, power) = charts;
            cx.update(|cx| {
                cpu.update(cx, |d, cx| {
                    d.merge_service_history(history.cpu, now);
                    cx.notify();
                });
                memory.update(cx, |d, cx| {
                    d.merge_service_history(history.memory, now);
                    cx.notify();
                });
                network.update(cx, |d, cx| {
                    d.merge_service_history(history.network, now);
                    cx.notify();
                });
                disk.update(cx, |d, cx| {
                    d.merge_service_history(history.disk, now);
                    cx.notify();
                });
                gpu.update(cx, |d, cx| {
                    d.merge_service_history(history.gpu, now);
                    cx.notify();
                });
                npu.update(cx, |d, cx| {
                    d.merge_service_history(history.npu, now);
                    cx.notify();
                });
                bluetooth.update(cx, |d, cx| {
                    d.merge_service_history(history.bluetooth, now);
                    cx.notify();
                });
                power.update(cx, |d, cx| {
                    d.merge_service_history(history.power, now);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}

/// Optional hardware this machine has, as listed at startup: its tabs, pages and
/// columns are shown only where it exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Present {
    pub gpu: bool,
    pub npu: bool,
    pub bluetooth: bool,
    /// Energy meters or a battery.
    pub power: bool,
}

impl Present {
    pub fn of(cx: &App) -> Self {
        let provider = DataProvider::global(cx);
        Self {
            gpu: provider.gpu.read(cx).present(),
            npu: provider.npu.read(cx).present(),
            bluetooth: provider.bluetooth.read(cx).present(),
            power: provider.power.read(cx).present(),
        }
    }
}
