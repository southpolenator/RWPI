//! The kernel's memory (RAM › Pools and Drivers, and the exact figures in the
//! System view's Shared & other), from a worker of its own
//! (`rwpi_data::provider::kernel`), so the page database (elevated, ~1.2 s a
//! reading) never holds up the Applications refreshes. This entity caches the
//! latest reading.

use std::sync::Arc;

use gpui::{Context, Task};
use rwpi_data::collectors::power::{self, ClockTime};
use rwpi_data::provider::kernel::{self, Reading, KERNEL};
use rwpi_data::service::source::SourceHandle;

use super::channel;
use super::worker::{Demand, Schedule, Worker};

/// A reading and its number: a consumer takes it when the number is newer
/// than the one it has.
pub struct KernelReading {
    pub value: Arc<Reading>,
    pub seq: u64,
    /// When it arrived.
    pub read_at: ClockTime,
}

pub struct KernelData {
    worker: Worker,
    /// Where the worker's privileged calls run; its own, not the
    /// Applications worker's.
    source: SourceHandle,
    latest: Option<KernelReading>,
    /// A reading was [`request`](Self::request)ed and has not arrived yet.
    requested: bool,
    _receive: Task<()>,
}

impl KernelData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (tx, rx) = channel::channel();
        let source = SourceHandle::new();
        let worker = kernel::spawn(source.clone(), tx);
        let receive = cx.spawn(async move |this, cx| {
            while let Some(readings) = rx.recv().await {
                let updated = this.update(cx, |this, cx| {
                    for reading in readings {
                        let seq = this.latest.as_ref().map_or(0, |l| l.seq) + 1;
                        this.latest = Some(KernelReading {
                            value: Arc::new(reading),
                            seq,
                            read_at: power::local_time(),
                        });
                    }
                    this.requested = false;
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        Self {
            worker,
            source,
            latest: None,
            requested: false,
            _receive: receive,
        }
    }

    /// Asks for readings on `schedule` while the demand is held.
    pub fn demand(&self, schedule: Schedule) -> Demand {
        self.worker.demand(KERNEL, schedule)
    }

    /// Takes one reading as soon as possible, without a demand.
    pub fn request(&mut self, cx: &mut Context<Self>) {
        self.worker.request(KERNEL);
        self.requested = true;
        cx.notify();
    }

    /// A requested reading has not arrived yet.
    pub fn requested(&self) -> bool {
        self.requested
    }

    /// The latest reading.
    pub fn latest(&self) -> Option<&KernelReading> {
        self.latest.as_ref()
    }

    /// Has the next reading try the service again (it was just installed,
    /// started or stopped); a stopped service is not started.
    pub fn reconnect_service(&self) {
        self.source.reconnect();
    }
}
