//! Bluetooth use: the radios' and connected devices' traffic (cheap, kept as a
//! history for the charts and the toolbar's tab), the radios, and the Classic
//! devices the system knows.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_collectors::bluetooth::{self, BluetoothCollector};
use rwpi_core::bluetooth::{
    BluetoothHistory, BluetoothUsage, BluetoothUsePoint, ClassicDevice, RadioInfo,
};

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// History kept for the charts: at one pixel per half second, enough for a chart
/// 7200 pixels wide.
const HISTORY_KEEP: Duration = Duration::from_secs(60 * 60);

/// The radios' and devices' traffic.
const USAGE: usize = 0;

/// One pass, timed where it is taken.
struct Reading {
    taken: Instant,
    usage: BluetoothUsage,
    /// The Classic devices, when they were listed again.
    classic: Option<Vec<ClassicDevice>>,
}

pub struct BluetoothData {
    /// Sampling interval of the charts, from Settings.
    interval: Duration,
    radios: Arc<Vec<RadioInfo>>,
    classic: Arc<Vec<ClassicDevice>>,
    /// Shared with renders, which take it for a frame; pushing then copies it.
    history: Rc<BluetoothHistory>,
    /// The charts' traffic is sampled as long as the app runs, so they have its
    /// whole history; nothing is sampled without a radio.
    charts: Option<Demand>,
    _worker: Worker,
    _receive: Task<()>,
}

impl BluetoothData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let interval = cx.global::<Settings>().bluetooth_update.interval();
        // Static (~0.4 ms), and needed at once: whether the Bluetooth tab is shown.
        let radios = bluetooth::radios();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("bluetooth", 1, BluetoothCollector::new, collect, |_| {}, tx);
        let charts = (!radios.is_empty()).then(|| worker.demand(USAGE, Schedule::Every(interval)));
        cx.observe_global::<Settings>(|this, cx| {
            let interval = cx.global::<Settings>().bluetooth_update.interval();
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
            radios: Arc::new(radios),
            classic: Arc::default(),
            history: Rc::new(BluetoothHistory::new(HISTORY_KEEP)),
            charts,
            _worker: worker,
            _receive: receive,
        }
    }

    fn receive(&mut self, reading: Reading) {
        if let Some(classic) = reading.classic {
            self.classic = Arc::new(classic);
        }
        Rc::make_mut(&mut self.history).push(BluetoothUsePoint {
            at: reading.taken,
            interval: self.interval,
            usage: reading.usage,
        });
    }

    /// The machine has a Bluetooth radio (as listed at startup).
    pub fn present(&self) -> bool {
        self.charts.is_some()
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    pub fn radios(&self) -> Arc<Vec<RadioInfo>> {
        self.radios.clone()
    }

    /// The Classic devices the system knows, as last listed.
    pub fn classic(&self) -> Arc<Vec<ClassicDevice>> {
        self.classic.clone()
    }

    pub fn history(&self) -> Rc<BluetoothHistory> {
        self.history.clone()
    }

    /// The latest use (the charts' newest point).
    pub fn usage(&self) -> Option<&BluetoothUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

fn collect(collector: &mut BluetoothCollector, _pass: &mut Pass) -> anyhow::Result<Reading> {
    let usage = collector.usage()?;
    Ok(Reading {
        taken: Instant::now(),
        usage,
        classic: collector.take_relisted(),
    })
}
