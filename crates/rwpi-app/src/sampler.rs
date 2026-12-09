//! Background sampling of collectors.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui::{Context, Task};

/// How often the UI checks for new samples; short so updates appear promptly.
const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// When a sampler samples while it is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// Every so often, measured from the start of the previous sample.
    Every(Duration),
    /// Only when asked ([`SamplerControl::refresh`]), and once when first active.
    Manual,
}

/// Controls a sampler thread: pause and resume, schedule, refresh on demand. The
/// thread ends when its control is dropped.
pub struct SamplerControl {
    shared: Arc<Shared>,
}

struct Shared {
    state: Mutex<State>,
    /// Signalled on every change of `state`; the thread sleeps on it otherwise.
    changed: Condvar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    active: bool,
    schedule: Schedule,
    /// A sample was asked for and has not started yet.
    requested: bool,
    stop: bool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        // The state is plain data, valid even if a holder panicked.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn change(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.lock());
        self.changed.notify_all();
    }
}

impl SamplerControl {
    /// A paused sampler does not sample, not even when asked to; a request waits
    /// until it is resumed.
    pub fn set_active(&self, active: bool) {
        self.shared.change(|s| s.active = active);
    }

    pub fn set_schedule(&self, schedule: Schedule) {
        self.shared.change(|s| s.schedule = schedule);
    }

    /// Samples as soon as possible (once active), whatever the schedule.
    pub fn refresh(&self) {
        self.shared.change(|s| s.requested = true);
    }
}

impl Drop for SamplerControl {
    fn drop(&mut self) {
        self.shared.change(|s| s.stop = true);
    }
}

/// What a sampler thread does next.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Sample,
    /// Sleep until the state changes, or at most this long.
    Wait(Option<Duration>),
}

/// The scheduling rule. `last` is when the previous sample started. The first
/// sample is taken as soon as the sampler is active, even on a manual schedule,
/// so a view never stays empty.
fn next(state: &State, last: Option<Instant>, now: Instant) -> Next {
    if !state.active {
        return Next::Wait(None);
    }
    let Some(last) = last.filter(|_| !state.requested) else {
        return Next::Sample;
    };
    match state.schedule {
        Schedule::Manual => Next::Wait(None),
        Schedule::Every(interval) => match (last + interval).checked_duration_since(now) {
            Some(left) if !left.is_zero() => Next::Wait(Some(left)),
            _ => Next::Sample,
        },
    }
}

/// Starts a thread that creates a collector with `init` and calls `sample` on
/// `schedule` while active.
///
/// The collector is created on the sampler thread, so it need not be `Send` (OS
/// handles usually are not). The thread sleeps until a sample is due or the
/// control changes, and exits when the control or the receiver is dropped. Errors
/// are logged once per failure streak so a persistent error does not flood the log.
pub fn spawn<C, T>(
    name: &'static str,
    schedule: Schedule,
    active: bool,
    init: impl FnOnce() -> anyhow::Result<C> + Send + 'static,
    sample: impl FnMut(&mut C) -> anyhow::Result<T> + Send + 'static,
) -> (Receiver<T>, SamplerControl)
where
    T: Send + 'static,
{
    spawn_pausable(name, schedule, active, init, sample, |_| {})
}

/// [`spawn`], calling `pause` once whenever the sampler is paused after
/// sampling, so the collector can release what it holds between samples (handles,
/// trace sessions) while its view is hidden.
pub fn spawn_pausable<C, T>(
    name: &'static str,
    schedule: Schedule,
    active: bool,
    init: impl FnOnce() -> anyhow::Result<C> + Send + 'static,
    mut sample: impl FnMut(&mut C) -> anyhow::Result<T> + Send + 'static,
    mut pause: impl FnMut(&mut C) + Send + 'static,
) -> (Receiver<T>, SamplerControl)
where
    T: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            active,
            schedule,
            requested: false,
            stop: false,
        }),
        changed: Condvar::new(),
    });
    let thread_shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let shared = thread_shared;
            let mut collector = match init() {
                Ok(c) => c,
                Err(e) => {
                    tracing::error!("{name}: collector unavailable: {e:#}");
                    return;
                }
            };
            let mut failing = false;
            let mut last = None;
            // Nothing to release before the first sample.
            let mut released = true;
            loop {
                {
                    let mut state = shared.lock();
                    loop {
                        if state.stop {
                            return;
                        }
                        if !state.active && !released {
                            // Not under the lock: releasing may take a while.
                            drop(state);
                            pause(&mut collector);
                            released = true;
                            state = shared.lock();
                            continue;
                        }
                        match next(&state, last, Instant::now()) {
                            Next::Sample => break,
                            Next::Wait(None) => {
                                state = shared
                                    .changed
                                    .wait(state)
                                    .unwrap_or_else(PoisonError::into_inner);
                            }
                            Next::Wait(Some(timeout)) => {
                                state = shared
                                    .changed
                                    .wait_timeout(state, timeout)
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .0;
                            }
                        }
                    }
                    state.requested = false;
                }
                released = false;
                last = Some(Instant::now());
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
            }
        });
    if let Err(e) = spawned {
        tracing::error!("failed to start {name} thread: {e}");
    }
    (rx, SamplerControl { shared })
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
    forward(cx, rx, move |view, mut values: Vec<T>| {
        if let Some(value) = values.pop() {
            apply(view, value);
        }
    })
}

/// [`forward_latest`] passing every value, oldest first, for views that add
/// samples up.
pub fn forward_all<V, T>(
    cx: &mut Context<V>,
    rx: Receiver<T>,
    apply: impl Fn(&mut V, T) + 'static,
) -> Task<()>
where
    V: 'static,
    T: 'static,
{
    forward(cx, rx, move |view, values: Vec<T>| {
        for value in values {
            apply(view, value);
        }
    })
}

/// Polls `rx` and passes what arrived since the last poll to `apply`, then
/// re-renders the view once.
fn forward<V, T>(
    cx: &mut Context<V>,
    rx: Receiver<T>,
    apply: impl Fn(&mut V, Vec<T>) + 'static,
) -> Task<()>
where
    V: 'static,
    T: 'static,
{
    cx.spawn(async move |this, cx| loop {
        cx.background_executor().timer(POLL_INTERVAL).await;
        let mut arrived = Vec::new();
        loop {
            match rx.try_recv() {
                Ok(value) => arrived.push(value),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }
        if !arrived.is_empty() {
            let updated = this.update(cx, |view, cx| {
                apply(view, arrived);
                cx.notify();
            });
            if updated.is_err() {
                return;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: Duration = Duration::from_secs(1);

    fn state(active: bool, schedule: Schedule, requested: bool) -> State {
        State {
            active,
            schedule,
            requested,
            stop: false,
        }
    }

    #[test]
    fn first_sample_as_soon_as_active_even_when_manual() {
        let now = Instant::now();
        for schedule in [Schedule::Manual, Schedule::Every(SECOND)] {
            assert_eq!(next(&state(true, schedule, false), None, now), Next::Sample);
            assert_eq!(
                next(&state(false, schedule, false), None, now),
                Next::Wait(None)
            );
        }
    }

    #[test]
    fn every_waits_for_the_rest_of_the_interval() {
        let start = Instant::now();
        let every = state(true, Schedule::Every(5 * SECOND), false);
        assert_eq!(
            next(&every, Some(start), start + 2 * SECOND),
            Next::Wait(Some(3 * SECOND))
        );
        assert_eq!(next(&every, Some(start), start + 5 * SECOND), Next::Sample);
        assert_eq!(next(&every, Some(start), start + 9 * SECOND), Next::Sample);
    }

    #[test]
    fn manual_waits_for_a_request() {
        let start = Instant::now();
        let later = start + 3600 * SECOND;
        assert_eq!(
            next(&state(true, Schedule::Manual, false), Some(start), later),
            Next::Wait(None)
        );
        assert_eq!(
            next(&state(true, Schedule::Manual, true), Some(start), later),
            Next::Sample
        );
    }

    #[test]
    fn requests_wait_while_paused_and_preempt_the_interval() {
        let start = Instant::now();
        assert_eq!(
            next(&state(false, Schedule::Manual, true), Some(start), start),
            Next::Wait(None)
        );
        assert_eq!(
            next(
                &state(true, Schedule::Every(60 * SECOND), true),
                Some(start),
                start
            ),
            Next::Sample
        );
    }

    #[test]
    fn thread_samples_on_request_and_stops_with_its_control() {
        let (rx, control) = spawn(
            "test-sampler",
            Schedule::Manual,
            true,
            || Ok(0u32),
            |n| {
                *n += 1;
                Ok(*n)
            },
        );
        let timeout = 5 * SECOND;
        assert_eq!(rx.recv_timeout(timeout), Ok(1), "first sample when active");
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "manual: no more"
        );
        control.refresh();
        assert_eq!(rx.recv_timeout(timeout), Ok(2));
        control.set_active(false);
        control.refresh();
        assert!(
            rx.recv_timeout(Duration::from_millis(300)).is_err(),
            "paused"
        );
        control.set_active(true);
        assert_eq!(
            rx.recv_timeout(timeout),
            Ok(3),
            "pending request after resume"
        );
        drop(control);
        assert_eq!(
            rx.recv_timeout(timeout),
            Err(mpsc::RecvTimeoutError::Disconnected),
            "thread ends with its control"
        );
    }

    #[test]
    fn pause_releases_once_after_each_active_stretch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pauses = Arc::new(AtomicUsize::new(0));
        let counted = pauses.clone();
        let (rx, control) = spawn_pausable(
            "test-pausable",
            Schedule::Manual,
            false,
            || Ok(()),
            |_| Ok(()),
            move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
            },
        );
        let timeout = 5 * SECOND;
        let settle = || std::thread::sleep(Duration::from_millis(200));
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 0, "nothing sampled yet");
        control.set_active(true);
        assert!(rx.recv_timeout(timeout).is_ok());
        control.set_active(false);
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 1);
        control.set_active(false);
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 1, "already released");
        control.set_active(true);
        control.refresh();
        assert!(rx.recv_timeout(timeout).is_ok());
        control.set_active(false);
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 2);
    }
}
