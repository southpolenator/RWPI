//! Background sampling of collectors.

use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

use rwpi_collectors::memory::MemoryCollector;
use rwpi_core::memory::MemorySnapshot;

/// Starts a thread that takes a memory snapshot every `interval`.
///
/// The thread exits when the returned receiver is dropped. Collector errors are
/// logged once per failure streak, so a persistent error does not flood the log.
pub fn spawn_memory_sampler(interval: Duration) -> Receiver<MemorySnapshot> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("memory-sampler".into())
        .spawn(move || {
            // The collector owns PDH handles that are not `Send`, so it is created
            // on the thread that uses it.
            let mut collector = match MemoryCollector::new() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("memory collector unavailable: {e:#}");
                    return;
                }
            };
            let mut failing = false;
            loop {
                std::thread::sleep(interval);
                match collector.snapshot() {
                    Ok(snapshot) => {
                        if failing {
                            tracing::info!("memory snapshot recovered");
                            failing = false;
                        }
                        if tx.send(snapshot).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        if !failing {
                            tracing::warn!("memory snapshot failed: {e:#}");
                            failing = true;
                        }
                    }
                }
            }
        });
    if let Err(e) = spawned {
        tracing::error!("failed to start memory sampler thread: {e}");
    }
    rx
}
