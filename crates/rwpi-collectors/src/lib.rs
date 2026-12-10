//! Windows data sources. Collectors are driven by the app's data provider and
//! return structured readings from `rwpi-core`.

pub mod app_cpu;
pub mod app_disk;
pub mod app_gpu;
pub mod app_network;
pub mod app_npu;
pub mod bluetooth;
pub mod cpu;
pub mod disk;
pub mod elevation;
pub mod etw;
mod exits;
pub mod gpu;
pub mod graphics;
mod identity;
pub mod memory;
pub mod network;
pub mod npu;
#[cfg(windows)]
mod pdh;
pub mod power;
pub mod process;
pub mod system;
pub mod working_set;
