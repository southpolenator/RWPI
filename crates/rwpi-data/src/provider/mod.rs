//! Data provider pieces without UI: worker threads that sample sources on the
//! schedule their consumers ask for, and the per-application collection.

pub mod apps;
pub mod channel;
pub mod worker;
