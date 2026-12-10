//! The data provider: one place that samples, caches and hands out data, so views
//! and widgets that show the same data share one sample of it.
//!
//! Each kind of data lives in an entity ([`CpuData`], [`MemoryData`],
//! [`NetworkData`], [`DiskData`], [`NpuData`], [`AppsData`]) that owns a worker
//! thread and the latest values. Consumers hold a [`Demand`](worker::Demand) for
//! what they show, with the schedule they need; the worker samples a source as often as its most frequent demand asks, at once when
//! there is no data yet (lazily), and not at all when nobody demands it. Consumers
//! `observe` the entity and read the cached values when it changes, so data reaches
//! every consumer from one sample, without polling.

pub mod apps;
mod channel;
pub mod cpu;
pub mod disk;
pub mod memory;
pub mod network;
pub mod npu;
pub mod worker;

use gpui::{App, AppContext, Entity, Global};

pub use apps::AppsData;
pub use cpu::CpuData;
pub use disk::DiskData;
pub use memory::MemoryData;
pub use network::NetworkData;
pub use npu::NpuData;
pub use worker::Schedule;

pub struct DataProvider {
    pub cpu: Entity<CpuData>,
    pub memory: Entity<MemoryData>,
    pub network: Entity<NetworkData>,
    pub disk: Entity<DiskData>,
    pub npu: Entity<NpuData>,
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
            npu: cx.new(NpuData::new),
            apps: cx.new(AppsData::new),
        };
        cx.set_global(provider);
    }

    pub fn global(cx: &App) -> &Self {
        cx.global::<Self>()
    }
}
