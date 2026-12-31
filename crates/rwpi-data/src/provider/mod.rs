//! Data provider pieces without UI: worker threads that sample sources on the
//! schedule their consumers ask for, the per-application collection and the
//! kernel's memory.

pub mod apps;
pub mod channel;
pub mod inspection;
pub mod kernel;
pub mod open_files;
pub mod worker;
