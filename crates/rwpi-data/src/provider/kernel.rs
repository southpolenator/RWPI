//! The kernel's memory (RAM › Pools and Drivers) on a worker of its own: the
//! reading takes ~35 ms, but elevated the physical page database adds ~1.2 s
//! every time, which on the Applications worker held up its refreshes.
//!
//! It needs [`Privileged`](crate::collectors::privileged::Privileged) too, so
//! it has its own [`Source`]: a second connection to the RWPI service, made
//! while the reading is demanded (a page shows it) and closed when it no
//! longer is. The service serves each connection on a thread of its own, so
//! the reading runs beside the Applications worker's calls there as well.

use crate::collectors::privileged::{Host, Privileged};
use crate::model::kernel::KernelMemory;
use crate::provider::channel::Sender;
use crate::provider::worker::{self, Worker};
use crate::service::source::{Source, SourceHandle};

/// The worker's one source.
pub const KERNEL: usize = 0;

/// A reading, or why it could not be made.
pub type Reading = Result<KernelMemory, String>;

struct Collector {
    /// Kept while the worker runs: in this process, it keeps what was read
    /// from driver files between readings.
    host: Host,
    handle: SourceHandle,
    /// Connected while the reading is demanded.
    source: Option<Source>,
}

/// Starts the worker; its readings go to `tx`. `handle` is its own (it does
/// not show where the Applications worker's calls run): ask it to reconnect
/// whenever the service is installed, started or stopped.
pub fn spawn(handle: SourceHandle, tx: Sender<Reading>) -> Worker {
    worker::spawn(
        "kernel memory",
        1,
        move || {
            Ok(Collector {
                host: Host::new(),
                handle,
                source: None,
            })
        },
        |collector, _pass| {
            let Collector {
                host,
                handle,
                source,
            } = collector;
            // Never starts a stopped service: the Applications worker started
            // it, if it may be.
            let source = source.get_or_insert_with(|| Source::join(host.client(), handle));
            Ok(source.kernel_memory().map_err(|e| format!("{e:#}")))
        },
        |collector| collector.source = None,
        tx,
    )
}
