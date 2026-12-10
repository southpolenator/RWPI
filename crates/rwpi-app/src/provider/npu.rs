//! NPU use: every NPU's utilization, clock and memory (cheap, kept as a history
//! for the charts and the toolbar's tab), and the NPUs' descriptions.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_collectors::npu::{self, NpuCollector};
use rwpi_core::npu::{NpuHistory, NpuInfo, NpuUsage, NpuUsePoint};

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// The NPUs' use.
const USAGE: usize = 0;

/// One pass, timed where it is taken.
struct Reading {
    taken: Instant,
    usage: NpuUsage,
    /// The NPUs, when they were listed again.
    npus: Option<Vec<NpuInfo>>,
}

pub struct NpuData {
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    npus: Arc<Vec<NpuInfo>>,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<NpuHistory>,
    /// The charts' use is sampled as long as the app runs, so they have its whole
    /// history; nothing is sampled without an NPU.
    charts: Option<Demand>,
    _worker: Worker,
    _receive: Task<()>,
}

impl NpuData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().npu_update.interval();
        // Static, and needed at once: whether the NPU tab is shown.
        let npus = npu::adapters();
        let (tx, rx) = channel::channel();
        let listed = npus.clone();
        let worker = worker::spawn(
            "npu",
            1,
            move || Ok(NpuCollector::new(listed)),
            collect,
            |_| {},
            tx,
        );
        let charts = (!npus.is_empty()).then(|| worker.demand(USAGE, Schedule::Every(interval)));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().npu_update.interval();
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
            npus: Arc::new(npus),
            history: Rc::new(NpuHistory::new(HISTORY_KEEP)),
            charts,
            _worker: worker,
            _receive: receive,
        }
    }

    fn receive(&mut self, reading: Reading) {
        if let Some(npus) = reading.npus {
            self.npus = Arc::new(npus);
        }
        Rc::make_mut(&mut self.history).push(NpuUsePoint {
            at: reading.taken,
            interval: self.interval,
            usage: reading.usage,
        });
    }

    /// The machine has an NPU (as listed at startup).
    pub fn present(&self) -> bool {
        self.charts.is_some()
    }

    pub fn npus(&self) -> Arc<Vec<NpuInfo>> {
        self.npus.clone()
    }

    pub fn history(&self) -> Rc<NpuHistory> {
        self.history.clone()
    }

    /// The latest use (the charts' newest point).
    pub fn usage(&self) -> Option<&NpuUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

fn collect(collector: &mut NpuCollector, _pass: &mut Pass) -> anyhow::Result<Reading> {
    let usage = collector.usage()?;
    Ok(Reading {
        taken: Instant::now(),
        usage,
        npus: collector.take_relisted(),
    })
}
