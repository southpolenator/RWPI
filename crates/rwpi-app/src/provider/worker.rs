//! A worker thread that produces several sources from one collector, each on the
//! schedule its consumers ask for.
//!
//! Consumers register a [`Demand`] per source. A source's schedule is the most
//! frequent of its demands; a source nobody demands is not sampled, and a worker
//! with no demand at all sleeps (after letting its collector release what it holds).
//! A source with no data yet, or older than its schedule allows, is sampled at once,
//! so asking for data is enough to get it ("lazy"). Sources due at about the same
//! time are taken in one pass, so their data describes the same moment.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::channel::Sender;

/// How often a consumer wants a source refreshed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schedule {
    /// Every so often, measured from the start of the previous sample.
    Every(Duration),
    /// Only when asked ([`Demand::refresh`]), and once when there is no data.
    Manual,
}

impl Schedule {
    /// The more frequent of two schedules.
    fn or(self, other: Schedule) -> Schedule {
        match (self, other) {
            (Schedule::Every(a), Schedule::Every(b)) => Schedule::Every(a.min(b)),
            (Schedule::Every(a), Schedule::Manual) | (Schedule::Manual, Schedule::Every(a)) => {
                Schedule::Every(a)
            }
            (Schedule::Manual, Schedule::Manual) => Schedule::Manual,
        }
    }
}

/// A set of a worker's sources, by index (at most 32 per worker).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Sources(u32);

impl Sources {
    pub const NONE: Sources = Sources(0);

    #[cfg(test)]
    pub fn of(index: usize) -> Sources {
        Sources(1 << index)
    }

    pub fn contains(self, index: usize) -> bool {
        self.0 & (1 << index) != 0
    }

    pub fn insert(&mut self, index: usize) {
        self.0 |= 1 << index;
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    fn union(self, other: Sources) -> Sources {
        Sources(self.0 | other.0)
    }

    fn iter(self) -> impl Iterator<Item = usize> {
        (0..32).filter(move |&i| self.contains(i))
    }
}

/// What the collector is asked for in one pass, and what it reports back.
pub struct Pass {
    /// The sources to produce.
    pub due: Sources,
    /// Sources produced besides `due` (a full sample also gives the cheap one),
    /// counted as fresh.
    pub also: Sources,
    /// Sources someone demands, due or not: a collector keeps what they need
    /// between samples (e.g. the previous reading rates are measured from).
    pub demanded: Sources,
    /// Sources whose data is gone (a reset): sampled at once if demanded.
    pub invalidated: Sources,
}

/// Registered demand of one consumer for one source. Dropping it withdraws it.
pub struct Demand {
    shared: Arc<Shared>,
    source: usize,
    id: u64,
}

impl Demand {
    pub fn set_schedule(&self, schedule: Schedule) {
        let (source, id) = (self.source, self.id);
        self.shared.change(|s| {
            if let Some(d) = s.sources[source].demands.iter_mut().find(|d| d.0 == id) {
                d.1 = schedule;
            }
        });
    }

    /// Samples the source as soon as possible, whatever the schedule.
    pub fn refresh(&self) {
        let source = self.source;
        self.shared.change(|s| s.sources[source].requested = true);
    }
}

impl Drop for Demand {
    fn drop(&mut self) {
        let (source, id) = (self.source, self.id);
        self.shared
            .change(|s| s.sources[source].demands.retain(|d| d.0 != id));
    }
}

/// Controls a worker thread; the thread ends when this is dropped.
pub struct Worker {
    shared: Arc<Shared>,
}

impl Worker {
    pub fn demand(&self, source: usize, schedule: Schedule) -> Demand {
        let mut id = 0;
        self.shared.change(|s| {
            s.next_id += 1;
            id = s.next_id;
            s.sources[source].demands.push((id, schedule));
        });
        Demand {
            shared: self.shared.clone(),
            source,
            id,
        }
    }

    /// Samples `source` once as soon as possible, demanded or not.
    pub fn request(&self, source: usize) {
        self.shared.change(|s| s.sources[source].requested = true);
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.shared.change(|s| s.stop = true);
    }
}

struct Shared {
    state: Mutex<State>,
    /// Signalled on every change of `state`; the thread sleeps on it otherwise.
    changed: Condvar,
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

#[derive(Debug, Default)]
struct State {
    sources: Vec<SourceState>,
    next_id: u64,
    stop: bool,
}

#[derive(Debug, Clone, Default)]
struct SourceState {
    /// By demand ID.
    demands: Vec<(u64, Schedule)>,
    /// A sample was asked for and has not started yet.
    requested: bool,
    /// When the source was last sampled; `None`: no data.
    last: Option<Instant>,
}

impl SourceState {
    fn schedule(&self) -> Option<Schedule> {
        self.demands.iter().map(|d| d.1).reduce(Schedule::or)
    }
}

/// What the worker does next.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    due: Sources,
    /// Sleep until the state changes, or at most this long; only when nothing is due.
    wait: Option<Duration>,
    /// Some source is demanded or requested.
    active: bool,
}

/// The scheduling rule. A requested source is due; a demanded one when it has no
/// data or its interval has passed. When anything is due, demanded sources that
/// would be due within half their interval are taken along, so sources sampled
/// together stay together.
fn plan(sources: &[SourceState], now: Instant) -> Plan {
    let mut due = Sources::NONE;
    let mut wait: Option<Duration> = None;
    let mut soon = Sources::NONE;
    let mut active = false;
    for (i, s) in sources.iter().enumerate() {
        let schedule = s.schedule();
        active |= s.requested || schedule.is_some();
        if s.requested {
            due.insert(i);
            continue;
        }
        let (Some(schedule), Some(last)) = (schedule, s.last) else {
            if schedule.is_some() {
                due.insert(i);
            }
            continue;
        };
        let Schedule::Every(interval) = schedule else {
            continue;
        };
        match (last + interval).checked_duration_since(now) {
            Some(left) if !left.is_zero() => {
                if left <= interval / 2 {
                    soon.insert(i);
                }
                wait = Some(wait.map_or(left, |w| w.min(left)));
            }
            _ => due.insert(i),
        }
    }
    if due.is_empty() {
        Plan { due, wait, active }
    } else {
        Plan {
            due: due.union(soon),
            wait: None,
            active,
        }
    }
}

/// Starts a worker thread: `init` creates the collector on it (so the collector
/// need not be `Send`), `collect` produces what a pass asks for, and `pause` is
/// called once whenever nothing is demanded any more after sampling, so the
/// collector can release what it holds (handles, trace sessions).
///
/// Errors are logged once per failure streak. The thread ends when the worker or
/// the receiver is dropped.
pub fn spawn<C, T>(
    name: &'static str,
    sources: usize,
    init: impl FnOnce() -> anyhow::Result<C> + Send + 'static,
    mut collect: impl FnMut(&mut C, &mut Pass) -> anyhow::Result<T> + Send + 'static,
    mut pause: impl FnMut(&mut C) + Send + 'static,
    tx: Sender<T>,
) -> Worker
where
    T: Send + 'static,
{
    assert!(sources <= 32, "a worker has at most 32 sources");
    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            sources: vec![SourceState::default(); sources],
            ..State::default()
        }),
        changed: Condvar::new(),
    });
    let thread_shared = shared.clone();
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let shared = thread_shared;
            let mut collector = None;
            let mut init = Some(init);
            let mut failing = false;
            // Nothing to release before the first sample.
            let mut released = true;
            loop {
                let (due, demanded) = {
                    let mut state = shared.lock();
                    loop {
                        if state.stop {
                            return;
                        }
                        let plan = plan(&state.sources, Instant::now());
                        if !plan.due.is_empty() {
                            for i in plan.due.iter() {
                                state.sources[i].requested = false;
                            }
                            let demanded = state
                                .sources
                                .iter()
                                .enumerate()
                                .filter(|(_, s)| !s.demands.is_empty())
                                .fold(Sources::NONE, |mut set, (i, _)| {
                                    set.insert(i);
                                    set
                                });
                            break (plan.due, demanded);
                        }
                        if !plan.active && !released {
                            // Not under the lock: releasing may take a while.
                            drop(state);
                            if let Some(c) = collector.as_mut() {
                                pause(c);
                            }
                            released = true;
                            state = shared.lock();
                            continue;
                        }
                        state = match plan.wait {
                            None => shared
                                .changed
                                .wait(state)
                                .unwrap_or_else(PoisonError::into_inner),
                            Some(timeout) => {
                                shared
                                    .changed
                                    .wait_timeout(state, timeout)
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .0
                            }
                        };
                    }
                };
                // Created when first needed: making a collector can be expensive.
                if let Some(init) = init.take() {
                    match init() {
                        Ok(c) => collector = Some(c),
                        Err(e) => {
                            tracing::error!("{name}: collector unavailable: {e:#}");
                            return;
                        }
                    }
                }
                let Some(c) = collector.as_mut() else { return };
                released = false;
                let start = Instant::now();
                let mut pass = Pass {
                    due,
                    demanded,
                    also: Sources::NONE,
                    invalidated: Sources::NONE,
                };
                let result = collect(c, &mut pass);
                shared.change(|s| {
                    for i in pass.due.union(pass.also).iter() {
                        s.sources[i].last = Some(start);
                    }
                    for i in pass.invalidated.iter() {
                        s.sources[i].last = None;
                    }
                });
                match result {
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
    Worker { shared }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::channel;

    const SECOND: Duration = Duration::from_secs(1);

    fn source(demands: &[Schedule], requested: bool, last: Option<Instant>) -> SourceState {
        SourceState {
            demands: demands
                .iter()
                .enumerate()
                .map(|(i, &s)| (i as u64, s))
                .collect(),
            requested,
            last,
        }
    }

    #[test]
    fn undemanded_sources_are_not_sampled() {
        let now = Instant::now();
        let plan = plan(&[source(&[], false, Some(now - 60 * SECOND))], now);
        assert_eq!(
            plan,
            Plan {
                due: Sources::NONE,
                wait: None,
                active: false
            }
        );
    }

    #[test]
    fn missing_data_is_sampled_at_once_even_when_manual() {
        let now = Instant::now();
        for schedule in [Schedule::Manual, Schedule::Every(SECOND)] {
            assert_eq!(
                plan(&[source(&[schedule], false, None)], now).due,
                Sources::of(0)
            );
        }
    }

    #[test]
    fn the_most_frequent_demand_wins() {
        let start = Instant::now();
        let s = source(
            &[
                Schedule::Every(15 * SECOND),
                Schedule::Manual,
                Schedule::Every(SECOND),
            ],
            false,
            Some(start),
        );
        let plan = plan(std::slice::from_ref(&s), start + SECOND / 4);
        assert_eq!(plan.wait, Some(SECOND * 3 / 4));
        assert_eq!(
            super::plan(&[s], start + SECOND).due,
            Sources::of(0),
            "due after the shortest interval"
        );
    }

    #[test]
    fn data_older_than_the_interval_is_sampled_at_once_when_demanded_again() {
        let now = Instant::now();
        let every = Schedule::Every(15 * SECOND);
        let old = source(&[every], false, Some(now - 20 * SECOND));
        assert_eq!(plan(&[old], now).due, Sources::of(0));
        let recent = source(&[every], false, Some(now - 5 * SECOND));
        assert_eq!(plan(&[recent], now).wait, Some(10 * SECOND));
        // Manual: kept however old, until asked.
        let manual = source(&[Schedule::Manual], false, Some(now - 3600 * SECOND));
        assert!(plan(&[manual], now).due.is_empty());
    }

    #[test]
    fn manual_waits_for_a_request() {
        let start = Instant::now();
        let later = start + 3600 * SECOND;
        assert!(
            plan(&[source(&[Schedule::Manual], false, Some(start))], later)
                .due
                .is_empty()
        );
        assert_eq!(
            plan(&[source(&[Schedule::Manual], true, Some(start))], later).due,
            Sources::of(0)
        );
    }

    #[test]
    fn requests_are_served_without_demand() {
        let now = Instant::now();
        let plan = plan(&[source(&[], true, Some(now))], now);
        assert_eq!(plan.due, Sources::of(0));
        assert!(plan.active);
    }

    #[test]
    fn sources_due_soon_are_taken_along() {
        let start = Instant::now();
        let every = [Schedule::Every(10 * SECOND)];
        let sources = [
            source(&every, false, Some(start)),
            // Due in 3 s, within half its interval: taken along.
            source(&every, false, Some(start + 3 * SECOND)),
            // Due in 8 s: not yet.
            source(&every, false, Some(start + 8 * SECOND)),
        ];
        let plan = plan(&sources, start + 10 * SECOND);
        let mut expected = Sources::of(0);
        expected.insert(1);
        assert_eq!(plan.due, expected);
    }

    #[test]
    fn thread_samples_what_is_demanded_and_stops_with_its_worker() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let pauses = Arc::new(AtomicUsize::new(0));
        let counted = pauses.clone();
        let (tx, rx) = channel::channel();
        let worker = spawn(
            "test-worker",
            2,
            || Ok(0u32),
            |n, pass| {
                *n += 1;
                // Source 1 is part of every sample of source 0.
                if pass.due.contains(0) {
                    pass.also.insert(1);
                }
                Ok((*n, pass.due))
            },
            move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
            },
            tx,
        );
        let timeout = 5 * SECOND;
        let settle = || std::thread::sleep(Duration::from_millis(200));
        settle();
        assert!(rx.try_recv_all().is_empty(), "nothing demanded");

        let both = worker.demand(0, Schedule::Manual);
        assert_eq!(rx.recv_timeout(timeout), Some((1, Sources::of(0))));
        // Source 1 has data from that sample: demanding it samples nothing.
        let one = worker.demand(1, Schedule::Manual);
        settle();
        assert!(rx.try_recv_all().is_empty(), "already fresh");
        one.refresh();
        assert_eq!(rx.recv_timeout(timeout), Some((2, Sources::of(1))));

        drop(both);
        drop(one);
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 1, "released when undemanded");
        worker.request(1);
        assert_eq!(rx.recv_timeout(timeout), Some((3, Sources::of(1))));
        settle();
        assert_eq!(pauses.load(Ordering::SeqCst), 2);

        drop(worker);
        assert_eq!(
            rx.recv_timeout(timeout),
            None,
            "thread ends with its worker"
        );
    }
}
