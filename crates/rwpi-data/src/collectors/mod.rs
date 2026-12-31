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
pub mod drivers;
pub mod elevation;
pub mod energy;
pub mod etw;
mod exits;
pub mod gpu;
pub mod graphics;
#[cfg(all(test, windows))]
mod history_cost;
pub mod icon;
pub(crate) mod identity;
pub mod kernel;
pub mod language;
pub mod launch;
pub mod memory;
pub mod network;
pub mod npu;
pub(crate) mod open_files;
#[cfg(windows)]
mod pdh;
pub mod pipe;
pub mod power;
pub mod privileged;
pub mod process;
pub mod process_control;
pub mod process_history;
pub mod service_control;
pub mod shm;
pub mod system;
pub mod task_manager;
#[cfg(windows)]
mod token;
pub mod updates;
pub mod window;
pub mod working_set;
