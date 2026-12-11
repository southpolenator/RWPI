//! System memory: the usage counters (cheap, kept as a history for the RAM Usage
//! chart) and full snapshots (categories, processes).

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_data::collectors::memory::MemoryCollector;
use rwpi_data::model::memory::{MemoryHistory, MemorySnapshot, MemoryUsage, MemoryUsePoint};

use rwpi_data::service::history::Recorded;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the usage chart: at one pixel per half second, enough for a
/// chart 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// The usage chart's counters; every snapshot gives them too.
const USAGE: usize = 0;
/// Memory categories and the process list besides the usage.
const SNAPSHOT: usize = 1;

/// One pass: the usage always, the snapshot when it was asked for. Timed where it
/// is taken.
struct Reading {
    taken: Instant,
    usage: MemoryUsage,
    snapshot: Option<MemorySnapshot>,
}

pub struct MemoryData {
    worker: Worker,
    /// Sampling interval of the chart, from Settings.
    interval: Duration,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<MemoryHistory>,
    snapshot: Option<Arc<MemorySnapshot>>,
    /// The chart's counters are sampled as long as the app runs, so it has its
    /// whole history.
    chart: Demand,
    _receive: Task<()>,
}

impl MemoryData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().system_update.interval();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("memory", 2, MemoryCollector::new, collect, |_| {}, tx);
        let chart = worker.demand(USAGE, Schedule::Every(interval));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().system_update.interval();
            if interval != this.interval {
                this.interval = interval;
                this.chart.set_schedule(Schedule::Every(interval));
            }
        })
        .detach();
        let receive = cx.spawn(async move |this, cx| {
            while let Some(readings) = rx.recv().await {
                let updated = this.update(cx, |this, cx| {
                    for reading in readings {
                        this.receive(reading);
                    }
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        Self {
            worker,
            interval,
            history: Rc::new(MemoryHistory::new(HISTORY_KEEP)),
            snapshot: None,
            chart,
            _receive: receive,
        }
    }

    /// Puts the RWPI service's history (taken before this process sampled) in
    /// front of the chart's own points; `now` is when it arrived.
    pub fn merge_service_history(&mut self, records: Vec<Recorded<MemoryUsage>>, now: Instant) {
        let points = records.into_iter().filter_map(|r| {
            Some(MemoryUsePoint::new(
                &r.usage,
                now.checked_sub(r.age)?,
                r.interval,
            ))
        });
        Rc::make_mut(&mut self.history).merge_older(points);
    }

    fn receive(&mut self, reading: Reading) {
        Rc::make_mut(&mut self.history).push(MemoryUsePoint::new(
            &reading.usage,
            reading.taken,
            self.interval,
        ));
        if let Some(snapshot) = reading.snapshot {
            self.snapshot = Some(Arc::new(snapshot));
        }
    }

    /// Asks for snapshots on `schedule` while the demand is held.
    pub fn demand_snapshots(&self, schedule: Schedule) -> Demand {
        self.worker.demand(SNAPSHOT, schedule)
    }

    pub fn history(&self) -> Rc<MemoryHistory> {
        self.history.clone()
    }

    /// The latest usage reading (the chart's newest point).
    pub fn usage(&self) -> Option<MemoryUsePoint> {
        self.history.points().last().copied()
    }

    /// The latest snapshot, however old.
    pub fn snapshot(&self) -> Option<Arc<MemorySnapshot>> {
        self.snapshot.clone()
    }
}

fn collect(collector: &mut MemoryCollector, pass: &mut Pass) -> anyhow::Result<Reading> {
    let snapshot = if pass.due.contains(SNAPSHOT) {
        pass.also.insert(USAGE);
        Some(collector.snapshot()?)
    } else {
        None
    };
    let usage = match &snapshot {
        Some(snapshot) => MemoryUsage::from(&snapshot.counters),
        None => collector.usage()?,
    };
    Ok(Reading {
        taken: Instant::now(),
        usage,
        snapshot,
    })
}
