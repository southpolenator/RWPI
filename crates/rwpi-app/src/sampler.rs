//! Background sampling of collectors.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::Duration;

use gpui::{Context, Task};

/// How often a paused sampler checks whether it was resumed.
const PAUSE_CHECK: Duration = Duration::from_millis(200);
/// How often the UI checks for new samples; short so updates appear promptly.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Pauses and resumes a sampler thread.
pub struct SamplerControl {
    active: Arc<AtomicBool>,
}

impl SamplerControl {
    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::Relaxed);
    }
}

/// Starts a thread that creates a collector with `init` and calls `sample` every
/// `interval` while active.
///
/// The collector is created on the sampler thread, so it need not be `Send` (OS
/// handles usually are not). The thread exits when the receiver is dropped.
/// Errors are logged once per failure streak so a persistent error does not flood
/// the log.
pub fn spawn<C, T>(
    name: &'static str,
    interval: Duration,
    active: bool,
    init: impl FnOnce() -> anyhow::Result<C> + Send + 'static,
    mut sample: impl FnMut(&mut C) -> anyhow::Result<T> + Send + 'static,
) -> (Receiver<T>, SamplerControl)
where
    T: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let active = Arc::new(AtomicBool::new(active));
    let thread_active = active.clone();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let mut collector = match init() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("{name}: collector unavailable: {e:#}");
                    return;
                }
            };
            let mut failing = false;
            loop {
                if !thread_active.load(Ordering::Relaxed) {
                    std::thread::sleep(PAUSE_CHECK);
                    continue;
                }
                match sample(&mut collector) {
                    Ok(value) => {
                        if failing {
                            tracing::info!("{name}: recovered");
                            failing = false;
                        }
                        if tx.send(value).is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        if !failing {
                            tracing::warn!("{name}: sampling failed: {e:#}");
                            failing = true;
                        }
                    }
                }
                std::thread::sleep(interval);
            }
        });
    if let Err(e) = spawned {
        tracing::error!("failed to start {name} thread: {e}");
    }
    (rx, SamplerControl { active })
}

/// Polls `rx` from the UI and passes the newest value to `apply`, then re-renders
/// the view. Ends when the sampler stops or the view is dropped.
pub fn forward_latest<V, T>(
    cx: &mut Context<V>,
    rx: Receiver<T>,
    apply: impl Fn(&mut V, T) + 'static,
) -> Task<()>
where
    V: 'static,
    T: 'static,
{
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(POLL_INTERVAL).await;
        let mut newest = None;
        loop {
            match rx.try_recv() {
                Ok(value) => newest = Some(value),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if let Some(value) = newest {
            let updated = this.update(cx, |view, cx| {
                apply(view, value);
                cx.notify();
            });
            if updated.is_err() {
                return;
            }
        }
    })
}
