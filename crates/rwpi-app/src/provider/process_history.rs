//! Shared session history. Only the visible detail panel builds a series.
use gpui::{AppContext, Context, Task};
use rwpi_data::collectors::privileged::Host;
use rwpi_data::collectors::process_history::ProcessHistoryCollector;
use rwpi_data::model::process_history::{Point, Window};
use rwpi_data::model::process_map::ProcessId;
use rwpi_data::service::history::ProcessHistory;
use rwpi_data::service::source::{with_running_service, Source, SourceHandle};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::{channel, worker, DataProvider, Schedule};
use crate::settings::{Settings, Traces};

const INTERVAL: Duration = Duration::from_secs(1);

struct TraceDemand {
    disk: AtomicBool,
    network: AtomicBool,
}

pub struct Recorder {
    history: ProcessHistory,
    changed: Option<Instant>,
    source: SourceHandle,
    traces: Arc<TraceDemand>,
    _worker: worker::Worker,
    _demand: worker::Demand,
    _receive: Task<()>,
}

impl Recorder {
    pub fn new(host: Host, cx: &mut Context<Self>) -> Self {
        let (tx, rx) = channel::channel();
        let source = SourceHandle::new();
        let handle = source.clone();
        let always = cx.global::<Settings>().traces == Traces::Always;
        let traces = Arc::new(TraceDemand {
            disk: AtomicBool::new(always),
            network: AtomicBool::new(always),
        });
        let demand = traces.clone();
        let worker = worker::spawn(
            "process-history",
            1,
            move || {
                Ok(ProcessHistoryCollector::new(Box::new(Source::start(
                    host.client(),
                    &handle,
                ))))
            },
            move |collector, _| {
                collector.set_disk_enabled(demand.disk.load(Ordering::Relaxed));
                collector.set_network_enabled(demand.network.load(Ordering::Relaxed));
                collector.sample(INTERVAL)
            },
            |_| {},
            tx,
        );
        let demand = worker.demand(0, Schedule::Every(INTERVAL));
        cx.observe_global::<Settings>(|this, cx| {
            this.history
                .trim(Instant::now(), cx.global::<Settings>().history_window);
        })
        .detach();
        let receive = cx.spawn(async move |this, cx| {
            while let Some(frames) = rx.recv().await {
                if this
                    .update(cx, |this, cx| {
                        let window = cx.global::<Settings>().history_window;
                        this.changed = frames
                            .into_iter()
                            .map(|f| this.history.push(f, window))
                            .min();
                        cx.notify();
                    })
                    .is_err()
                {
                    return;
                }
            }
        });
        Self {
            history: ProcessHistory::default(),
            changed: None,
            source,
            traces,
            _worker: worker,
            _demand: demand,
            _receive: receive,
        }
    }

    pub fn show_traces(&self, disk: bool, network: bool, cx: &gpui::App) {
        let always = cx.global::<Settings>().traces == Traces::Always;
        self.traces.disk.store(always || disk, Ordering::Relaxed);
        self.traces
            .network
            .store(always || network, Ordering::Relaxed);
    }

    pub fn elevated(&self) -> bool {
        self.source.origin().elevated()
    }

    pub fn reconnect_service(&self) {
        self.source.reconnect();
    }
}

pub struct ProcessData {
    ids: Vec<ProcessId>,
    application: Option<String>,
    pub points: VecDeque<Point>,
    pub window: Window,
    fetch: Task<()>,
}

impl ProcessData {
    pub fn new(
        ids: Vec<ProcessId>,
        application: Option<String>,
        window: Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let recorder = DataProvider::global(cx).processes.clone();
        let points = recorder
            .read(cx)
            .history
            .points(&ids, application.is_some(), None)
            .into_iter()
            .skip_while(|p| p.usage.is_none())
            .collect();
        cx.observe(&recorder, |this, recorder, cx| {
            let recorder = recorder.read(cx);
            let tail =
                recorder
                    .history
                    .points(&this.ids, this.application.is_some(), recorder.changed);
            if let Some(first) = tail.first() {
                while this.points.back().is_some_and(|p| p.at >= first.at) {
                    this.points.pop_back();
                }
            }
            this.points.extend(tail);
            this.trim();
            cx.notify();
        })
        .detach();
        Self {
            fetch: Self::fetch(ids.clone(), application.clone(), window, cx),
            ids,
            application,
            window,
            points,
        }
    }

    /// No surviving member means a fresh run, even for the same application key.
    pub fn follow(&mut self, ids: &[ProcessId], window: Window, cx: &mut Context<Self>) -> bool {
        if !self.ids.iter().any(|id| ids.binary_search(id).is_ok()) {
            return false;
        }
        if self.ids != ids {
            self.ids = ids.to_vec();
        }
        if self.window != window {
            if window.span() > self.window.span() {
                self.fetch = Self::fetch(ids.to_vec(), self.application.clone(), window, cx);
            }
            self.window = window;
            self.trim();
            cx.notify();
        }
        true
    }

    fn trim(&mut self) {
        let Some(latest) = self.points.back().map(|p| p.at) else {
            return;
        };
        while self
            .points
            .front()
            .is_some_and(|p| latest.saturating_duration_since(p.at) > self.window.span())
        {
            self.points.pop_front();
        }
    }

    fn fetch(
        ids: Vec<ProcessId>,
        application: Option<String>,
        window: Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    with_running_service(|s| {
                        s.process_history(&ids, application.as_deref(), window)
                    })
                })
                .await;
            let Ok(Some(records)) =
                result.inspect_err(|e| tracing::debug!("process history: {e:#}"))
            else {
                return;
            };
            let now = Instant::now();
            let _ = this.update(cx, |this, cx| {
                for record in records.into_iter().rev() {
                    let Some(at) = now.checked_sub(record.age) else {
                        continue;
                    };
                    if this.points.front().is_none_or(|p| at < p.at) {
                        this.points.push_front(Point {
                            at,
                            interval: record.interval,
                            usage: Some(record.usage),
                        });
                    }
                }
                this.trim();
                cx.notify();
            });
        })
    }
}
