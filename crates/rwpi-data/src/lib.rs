//! RWPI's data library, shared by the UI (`rwpi-app`) and the service
//! (`rwpi-service`).
//!
//! - [`model`]: data types and the computations on them (grouping into
//!   applications, attribution, rates, histories). No Windows calls, so it is
//!   tested on any platform.
//! - [`collectors`]: Windows data sources, returning `model` types.
//! - [`provider`]: worker threads that sample sources on the schedule their
//!   consumers ask for.
//! - [`service`]: the RWPI service, which makes the calls that need
//!   administrator rights for UIs that run without them.

pub mod collectors;
pub mod model;
pub mod provider;
pub mod service;
