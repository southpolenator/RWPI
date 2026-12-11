//! Power use: the energy meters' rails, batteries, power meters and thermal
//! zones (cheap, kept as a history for the charts and the toolbar's tab), and
//! the batteries' descriptions.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_data::collectors::energy::{self, PowerCollector};
use rwpi_data::model::power::{
    fill_splits, split_battery_draw, BatteryInfo, PowerHistory, PowerUsage, PowerUsePoint,
};
use rwpi_data::service::history::Recorded;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// Everything the Power view shows.
const USAGE: usize = 0;

/// One pass, timed where it is taken.
struct Reading {
    taken: Instant,
    usage: PowerUsage,
}

pub struct PowerData {
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    batteries: Arc<Vec<BatteryInfo>>,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<PowerHistory>,
    /// The highest total seen since the app started: the tab meter's full scale.
    highest_total: f64,
    /// Sampled as long as the app runs, so the charts have its whole history;
    /// nothing is sampled without energy meters or a battery.
    charts: Option<Demand>,
    _worker: Worker,
    _receive: Task<()>,
}

impl PowerData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().power_update.interval();
        // Static, and needed at once: whether the Power tab is shown.
        let batteries = energy::batteries();
        let present = energy::meters_present() || !batteries.is_empty();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("power", 1, PowerCollector::new, collect, |_| {}, tx);
        let charts = present.then(|| worker.demand(USAGE, Schedule::Every(interval)));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().power_update.interval();
            if interval != this.interval {
                this.interval = interval;
                if let Some(charts) = &this.charts {
                    charts.set_schedule(Schedule::Every(interval));
                }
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
            interval,
            batteries: Arc::new(batteries),
            history: Rc::new(PowerHistory::new(HISTORY_KEEP)),
            highest_total: 0.,
            charts,
            _worker: worker,
            _receive: receive,
        }
    }

    /// Puts the RWPI service's history (taken before this process sampled) in
    /// front of the chart's own points; `now` is when it arrived. The battery
    /// split is made again over the whole history, so it starts with the
    /// service's points, not 2 min 40 s after this process did.
    pub fn merge_service_history(&mut self, records: Vec<Recorded<PowerUsage>>, now: Instant) {
        let points: Vec<PowerUsePoint> = records
            .into_iter()
            .filter_map(|r| {
                Some(PowerUsePoint {
                    at: now.checked_sub(r.age)?,
                    interval: r.interval,
                    usage: r.usage,
                    split: None,
                })
            })
            .collect();
        for point in &points {
            if let Some(total) = point.usage.total() {
                self.highest_total = self.highest_total.max(total);
            }
        }
        let history = Rc::make_mut(&mut self.history);
        history.merge_older(points);
        fill_splits(history);
    }

    fn receive(&mut self, reading: Reading) {
        if let Some(total) = reading.usage.total() {
            self.highest_total = self.highest_total.max(total);
        }
        let history = Rc::make_mut(&mut self.history);
        history.push(PowerUsePoint {
            at: reading.taken,
            interval: self.interval,
            usage: reading.usage,
            split: None,
        });
        let split = history.runs().last().and_then(split_battery_draw);
        if let Some(newest) = history.points_mut().last_mut() {
            newest.split = split;
        }
    }

    /// The machine has energy meters or a battery (as listed at startup).
    pub fn present(&self) -> bool {
        self.charts.is_some()
    }

    pub fn batteries(&self) -> Arc<Vec<BatteryInfo>> {
        self.batteries.clone()
    }

    pub fn history(&self) -> Rc<PowerHistory> {
        self.history.clone()
    }

    /// The latest reading (the charts' newest point).
    pub fn usage(&self) -> Option<&PowerUsage> {
        self.history.points().last().map(|p| &p.usage)
    }

    /// The highest total seen since the app started (watts).
    pub fn highest_total(&self) -> f64 {
        self.highest_total
    }
}

fn collect(collector: &mut PowerCollector, _pass: &mut Pass) -> anyhow::Result<Reading> {
    let usage = collector.usage()?;
    Ok(Reading {
        taken: Instant::now(),
        usage,
    })
}
