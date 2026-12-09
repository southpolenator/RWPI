//! Windows data sources. Each collector produces `Sample`s on demand.

pub mod app_cpu;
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

use rwpi_core::sample::Sample;

pub trait Collector: Send {
    fn name(&self) -> &'static str;
    fn collect(&mut self, out: &mut Vec<Sample>) -> anyhow::Result<()>;
}
