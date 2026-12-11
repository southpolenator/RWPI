//! Processor use: the loads and speeds (cheap, kept as a history for the charts)
//! and full samples (per-processor speeds, process counts).

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_data::collectors::cpu::CpuCollector;
use rwpi_data::model::cpu::{CpuHistory, CpuSample, CpuUsage, CpuUsePoint, Load};

use rwpi_data::service::history::Recorded;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// Per-processor loads and speeds; every full sample gives them too.
const LOADS: usize = 0;
/// Process counts and up time besides the loads and speeds.
const SAMPLE: usize = 1;

/// One pass: the loads always, the full sample when it was asked for. Timed
/// where it is taken.
struct Reading {
    taken: Instant,
    usage: CpuUsage,
    sample: Option<CpuSample>,
}

pub struct CpuData {
    worker: Worker,
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<CpuHistory>,
    sample: Option<Arc<CpuSample>>,
    /// The highest speed any logical processor ran at since the app started.
    fastest_mhz: Option<f64>,
    /// The charts' loads are sampled as long as the app runs, so they have its
    /// whole history.
    charts: Demand,
    _receive: Task<()>,
}

impl CpuData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().cpu_update.interval();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("cpu", 2, CpuCollector::new, collect, |_| {}, tx);
        let charts = worker.demand(LOADS, Schedule::Every(interval));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().cpu_update.interval();
            if interval != this.interval {
                this.interval = interval;
                this.charts.set_schedule(Schedule::Every(interval));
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
            history: Rc::new(CpuHistory::new(HISTORY_KEEP)),
            sample: None,
            fastest_mhz: None,
            charts,
            _receive: receive,
        }
    }

    /// Puts the RWPI service's history (taken before this process sampled) in
    /// front of the chart's own points; `now` is when it arrived. The highest
    /// speed seen covers it too.
    pub fn merge_service_history(&mut self, records: Vec<Recorded<CpuUsage>>, now: Instant) {
        self.fastest_mhz = records
            .iter()
            .filter_map(|r| r.usage.fastest_mhz)
            .chain(self.fastest_mhz)
            .reduce(f64::max);
        let points = records.into_iter().filter_map(|r| {
            Some(CpuUsePoint::new(
                r.usage,
                now.checked_sub(r.age)?,
                r.interval,
            ))
        });
        Rc::make_mut(&mut self.history).merge_older(points);
    }

    fn receive(&mut self, reading: Reading) {
        self.fastest_mhz = [self.fastest_mhz, reading.usage.fastest_mhz]
            .into_iter()
            .flatten()
            .reduce(f64::max);
        Rc::make_mut(&mut self.history).push(CpuUsePoint::new(
            reading.usage,
            reading.taken,
            self.interval,
        ));
        if let Some(sample) = reading.sample {
            self.sample = Some(Arc::new(sample));
        }
    }

    /// Asks for full samples on `schedule` while the demand is held.
    pub fn demand_samples(&self, schedule: Schedule) -> Demand {
        self.worker.demand(SAMPLE, schedule)
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn history(&self) -> Rc<CpuHistory> {
        self.history.clone()
    }

    /// The latest full sample, however old.
    pub fn sample(&self) -> Option<Arc<CpuSample>> {
        self.sample.clone()
    }

    /// The highest speed any logical processor ran at since the app started.
    pub fn fastest_mhz(&self) -> Option<f64> {
        self.fastest_mhz
    }

    /// The latest total load, no older than the charts' interval.
    pub fn total(&self) -> Option<Load> {
        self.history.points().last().map(|p| p.total)
    }
}

fn collect(collector: &mut CpuCollector, pass: &mut Pass) -> anyhow::Result<Reading> {
    let (usage, sample) = if pass.due.contains(SAMPLE) {
        let sample = collector.sample()?;
        pass.also.insert(LOADS);
        (CpuUsage::from(&sample), Some(sample))
    } else {
        (collector.usage()?, None)
    };
    Ok(Reading {
        taken: Instant::now(),
        usage,
        sample,
    })
}
