//! The data provider: one place that samples, caches and hands out data, so views
//! and widgets that show the same data share one sample of it.
//!
//! Each kind of data lives in an entity ([`CpuData`], [`MemoryData`],
//! [`NetworkData`], [`DiskData`], [`GpuData`], [`NpuData`], [`BluetoothData`],
//! [`AppsData`]) that owns a worker thread and the latest values. Consumers hold a
//! [`Demand`](worker::Demand) for what they show, with the schedule they need; the
//! worker samples a source as often as its most frequent demand asks, at once when
//! there is no data yet (lazily), and not at all when nobody demands it. Consumers
//! `observe` the entity and read the cached values when it changes, so data reaches
//! every consumer from one sample, without polling.

pub mod apps;
pub mod bluetooth;
mod channel;
pub mod cpu;
pub mod disk;
pub mod gpu;
pub mod memory;
pub mod network;
pub mod npu;
pub mod worker;

use gpui::{App, AppContext, Entity, Global};

pub use apps::AppsData;
pub use bluetooth::BluetoothData;
pub use cpu::CpuData;
pub use disk::DiskData;
pub use gpu::GpuData;
pub use memory::MemoryData;
pub use network::NetworkData;
pub use npu::NpuData;
pub use worker::Schedule;

pub struct DataProvider {
    pub cpu: Entity<CpuData>,
    pub memory: Entity<MemoryData>,
    pub network: Entity<NetworkData>,
    pub disk: Entity<DiskData>,
    pub gpu: Entity<GpuData>,
    pub npu: Entity<NpuData>,
    pub bluetooth: Entity<BluetoothData>,
    pub apps: Entity<AppsData>,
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
            apps: cx.new(AppsData::new),
        };
        cx.set_global(provider);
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
}

impl Present {
    pub fn of(cx: &App) -> Self {
        let provider = DataProvider::global(cx);
        Self {
            gpu: provider.gpu.read(cx).present(),
            npu: provider.npu.read(cx).present(),
            bluetooth: provider.bluetooth.read(cx).present(),
        }
    }
}
