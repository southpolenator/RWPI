//! Windows data sources. Collectors are driven by the app's data provider and
//! return structured readings from `rwpi-core`.

pub mod app_cpu;
pub mod app_disk;
pub mod app_network;
pub mod cpu;
pub mod disk;
pub mod elevation;
pub mod etw;
mod exits;
pub mod gpu;
mod identity;
pub mod memory;
pub mod network;
#[cfg(windows)]
mod pdh;
pub mod power;
pub mod process;
pub mod system;
pub mod working_set;
