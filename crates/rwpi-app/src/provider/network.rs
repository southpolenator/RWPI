//! Network use: the adapters' throughput (cheap, kept as a history for the charts
//! and the toolbar's tab) and full samples (adapter details, IP configuration).

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_data::collectors::network::NetworkCollector;
use rwpi_data::model::network::{NetworkHistory, NetworkSample, NetworkUsage, NetworkUsePoint};

use rwpi_data::service::history::Recorded;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// The adapters' throughput; every full sample gives it too.
const USAGE: usize = 0;
/// Adapter details and IP configuration besides the throughput.
const SAMPLE: usize = 1;

/// One pass: the throughput always, the full sample when it was asked for. Timed
/// where it is taken.
struct Reading {
    taken: Instant,
    usage: NetworkUsage,
    sample: Option<NetworkSample>,
}

pub struct NetworkData {
    worker: Worker,
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<NetworkHistory>,
    sample: Option<Arc<NetworkSample>>,
    /// The charts' throughput is sampled as long as the app runs, so they have
    /// its whole history.
    charts: Demand,
    _receive: Task<()>,
}

impl NetworkData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().network_update.interval();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("network", 2, NetworkCollector::new, collect, |_| {}, tx);
        let charts = worker.demand(USAGE, Schedule::Every(interval));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().network_update.interval();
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
            history: Rc::new(NetworkHistory::new(HISTORY_KEEP)),
            sample: None,
            charts,
            _receive: receive,
        }
    }

    /// Puts the RWPI service's history (taken before this process sampled) in
    /// front of the chart's own points; `now` is when it arrived.
    pub fn merge_service_history(&mut self, records: Vec<Recorded<NetworkUsage>>, now: Instant) {
        let points = records.into_iter().filter_map(|r| {
            Some(NetworkUsePoint {
                at: now.checked_sub(r.age)?,
                interval: r.interval,
                usage: r.usage,
            })
        });
        Rc::make_mut(&mut self.history).merge_older(points);
    }

    fn receive(&mut self, reading: Reading) {
        Rc::make_mut(&mut self.history).push(NetworkUsePoint {
            at: reading.taken,
            interval: self.interval,
            usage: reading.usage,
        });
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

    pub fn history(&self) -> Rc<NetworkHistory> {
        self.history.clone()
    }

    /// The latest full sample, however old.
    pub fn sample(&self) -> Option<Arc<NetworkSample>> {
        self.sample.clone()
    }

    /// The latest throughput (the charts' newest point).
    pub fn usage(&self) -> Option<&NetworkUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

fn collect(collector: &mut NetworkCollector, pass: &mut Pass) -> anyhow::Result<Reading> {
    let (usage, sample) = if pass.due.contains(SAMPLE) {
        let sample = collector.sample()?;
        pass.also.insert(USAGE);
        (sample.usage.clone(), Some(sample))
    } else {
        (collector.usage()?, None)
    };
    Ok(Reading {
        taken: Instant::now(),
        usage,
        sample,
    })
}
