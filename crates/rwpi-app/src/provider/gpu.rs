//! GPU use: every GPU engine's utilization, memory and sensors (cheap, kept as a
//! history for the charts and the toolbar's tab), and the GPUs' descriptions.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_data::collectors::gpu::{self, GpuCollector};
use rwpi_data::model::gpu::{GpuHistory, GpuInfo, GpuUsage, GpuUsePoint};

use rwpi_data::service::history::Recorded;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// The GPUs' use.
const USAGE: usize = 0;

/// One pass, timed where it is taken.
struct Reading {
    taken: Instant,
    usage: GpuUsage,
    /// The GPUs, when they were listed again.
    gpus: Option<Vec<GpuInfo>>,
}

pub struct GpuData {
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    gpus: Arc<Vec<GpuInfo>>,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<GpuHistory>,
    /// The charts' use is sampled as long as the app runs, so they have its whole
    /// history; nothing is sampled without a GPU.
    charts: Option<Demand>,
    _worker: Worker,
    _receive: Task<()>,
}

impl GpuData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().gpu_update.interval();
        // Static, and needed at once: whether the GPU tab is shown.
        let gpus = gpu::adapters();
        let (tx, rx) = channel::channel();
        let listed = gpus.clone();
        let worker = worker::spawn(
            "gpu",
            1,
            move || Ok(GpuCollector::new(listed)),
            collect,
            |_| {},
            tx,
        );
        let charts = (!gpus.is_empty()).then(|| worker.demand(USAGE, Schedule::Every(interval)));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().gpu_update.interval();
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
            gpus: Arc::new(gpus),
            history: Rc::new(GpuHistory::new(HISTORY_KEEP)),
            charts,
            _worker: worker,
            _receive: receive,
        }
    }

    /// Puts the RWPI service's history (taken before this process sampled) in
    /// front of the chart's own points; `now` is when it arrived.
    pub fn merge_service_history(&mut self, records: Vec<Recorded<GpuUsage>>, now: Instant) {
        let points = records.into_iter().filter_map(|r| {
            Some(GpuUsePoint {
                at: now.checked_sub(r.age)?,
                interval: r.interval,
                usage: r.usage,
            })
        });
        Rc::make_mut(&mut self.history).merge_older(points);
    }

    fn receive(&mut self, reading: Reading) {
        if let Some(gpus) = reading.gpus {
            self.gpus = Arc::new(gpus);
        }
        Rc::make_mut(&mut self.history).push(GpuUsePoint {
            at: reading.taken,
            interval: self.interval,
            usage: reading.usage,
        });
    }

    /// The machine has a GPU (as listed at startup).
    pub fn present(&self) -> bool {
        self.charts.is_some()
    }

    pub fn gpus(&self) -> Arc<Vec<GpuInfo>> {
        self.gpus.clone()
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn history(&self) -> Rc<GpuHistory> {
        self.history.clone()
    }

    /// The latest use (the charts' newest point).
    pub fn usage(&self) -> Option<&GpuUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

fn collect(collector: &mut GpuCollector, _pass: &mut Pass) -> anyhow::Result<Reading> {
    let usage = collector.usage()?;
    Ok(Reading {
        taken: Instant::now(),
        usage,
        gpus: collector.take_relisted(),
    })
}
