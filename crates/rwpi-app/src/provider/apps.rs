//! Per-application data: CPU use since the previous sample, CPU use over a period
//! (since the app started or the user cleared), and the memory scan with "freed if
//! closed". One worker takes them all, the CPU sample first (cheap; it ends the
//! interval) and then the scan, so parts taken in one pass describe the same moment.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_collectors::app_cpu::AppCpuCollector;
use rwpi_collectors::working_set::{ScanDetail, WorkingSetCollector};
use rwpi_core::app_cpu::AppsCpu;
use rwpi_core::attribution::{attribute, Attribution};
use rwpi_core::process_map::ProcessMap;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::Settings;

/// A part of the per-application data, sampled on its own schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPart {
    /// CPU use since the previous CPU sample.
    Cpu = 0,
    /// CPU use since the period started; every such sample is a CPU sample too.
    Period = 1,
    /// The working-set scan.
    Memory = 2,
}

/// Data of one part, from pass `seq`.
pub struct Part<T> {
    pub value: Arc<T>,
    pub taken: Instant,
    pub seq: u64,
}

impl<T> Part<T> {
    fn new(value: T, taken: Instant, seq: u64) -> Self {
        Self {
            value: Arc::new(value),
            taken,
            seq,
        }
    }
}

impl<T> Clone for Part<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            taken: self.taken,
            seq: self.seq,
        }
    }
}

/// CPU use over the period, and its start (FILETIME units).
pub struct PeriodCpu {
    pub cpu: AppsCpu,
    pub since: u64,
}

/// Set by the UI, read by the worker before each pass.
#[derive(Debug, Clone, Default)]
struct Options {
    /// Start the period afresh at the next CPU sample.
    reset_period: bool,
    /// The application whose threads CPU samples describe.
    inspect: Option<String>,
    recheck: Option<Duration>,
    detail: ScanDetail,
}

impl Options {
    fn scan_settings(&mut self, settings: &Settings) {
        self.recheck = settings.recheck.every();
        self.detail = settings.scan_detail();
    }
}

/// The collectors, on the worker thread, and the one map of processes to
/// applications that every per-application result is grouped by: each collector
/// updates it from the process list it reads before grouping by it, so a result
/// never has a process the map does not know, and every page agrees on which
/// application a process belongs to. The memory collector is made when first
/// needed: making it enables a privilege and prepares a scan.
struct Collectors {
    map: ProcessMap,
    cpu: AppCpuCollector,
    memory: Option<WorkingSetCollector>,
}

/// One pass: what was asked for at the time.
struct Reading {
    taken: Instant,
    cpu: Option<AppsCpu>,
    /// `None` when not asked for or the period has a single reading yet.
    period: Option<PeriodCpu>,
    memory: Option<Attribution>,
    /// The period was started afresh.
    reset: bool,
}

pub struct AppsData {
    worker: Worker,
    options: Arc<Mutex<Options>>,
    cpu: Option<Part<AppsCpu>>,
    period: Option<Part<PeriodCpu>>,
    memory: Option<Part<Attribution>>,
    /// Pass of the latest period reset; the period data before it is gone.
    period_reset: u64,
    /// The latest pass.
    seq: u64,
    _receive: Task<()>,
}

impl AppsData {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut options = Options::default();
        options.scan_settings(cx.global::<Settings>());
        let options = Arc::new(Mutex::new(options));
        let shared = options.clone();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn(
            "applications",
            3,
            || {
                Ok(Collectors {
                    cpu: AppCpuCollector::new()?,
                    map: ProcessMap::new(),
                    memory: None,
                })
            },
            move |collectors, pass| collect(collectors, pass, &shared),
            |collectors| collectors.cpu.pause(),
            tx,
        );
        // The period starts with the app: its first reading is taken now, whatever
        // is shown.
        worker.request(AppPart::Cpu as usize);
        cx.observe_global::<Settings>(|this, cx| {
            this.options().scan_settings(cx.global::<Settings>());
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
            options,
            cpu: None,
            period: None,
            memory: None,
            period_reset: 0,
            seq: 0,
            _receive: receive,
        }
    }

    fn options(&self) -> MutexGuard<'_, Options> {
        self.options.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receive(&mut self, reading: Reading) {
        self.seq += 1;
        let (seq, taken) = (self.seq, reading.taken);
        if reading.reset {
            self.period = None;
            self.period_reset = seq;
        }
        if let Some(cpu) = reading.cpu {
            self.cpu = Some(Part::new(cpu, taken, seq));
        }
        if let Some(period) = reading.period {
            self.period = Some(Part::new(period, taken, seq));
        }
        if let Some(memory) = reading.memory {
            self.memory = Some(Part::new(memory, taken, seq));
        }
    }

    /// Asks for `part` on `schedule` while the demand is held.
    pub fn demand(&self, part: AppPart, schedule: Schedule) -> Demand {
        self.worker.demand(part as usize, schedule)
    }

    /// Samples `part` once as soon as possible.
    pub fn request(&self, part: AppPart) {
        self.worker.request(part as usize);
    }

    /// Starts the period afresh: the next CPU sample, at once, is its first
    /// reading, and the one after it gives the first figures.
    pub fn clear_period(&mut self) {
        self.options().reset_period = true;
        self.period = None;
        self.request(AppPart::Cpu);
    }

    /// Has CPU samples describe the threads of `key`'s application from the next
    /// one on; returns whether that changed.
    pub fn inspect(&self, key: Option<&str>) -> bool {
        let mut options = self.options();
        let changed = options.inspect.as_deref() != key;
        if changed {
            options.inspect = key.map(str::to_string);
        }
        changed
    }

    pub fn cpu(&self) -> Option<&Part<AppsCpu>> {
        self.cpu.as_ref()
    }

    pub fn period(&self) -> Option<&Part<PeriodCpu>> {
        self.period.as_ref()
    }

    pub fn memory(&self) -> Option<&Part<Attribution>> {
        self.memory.as_ref()
    }

    /// The latest pass; parts from later passes than a consumer has seen are new.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn period_reset(&self) -> u64 {
        self.period_reset
    }
}

/// Collects what `pass` asks for: the CPU sample first, then the memory scan.
fn collect(
    collectors: &mut Collectors,
    pass: &mut Pass,
    options: &Mutex<Options>,
) -> anyhow::Result<Reading> {
    let (reset, options) = {
        let mut options = options.lock().unwrap_or_else(PoisonError::into_inner);
        let reset = std::mem::take(&mut options.reset_period);
        (reset, options.clone())
    };
    let wants_cpu = pass.due.contains(AppPart::Cpu as usize);
    let wants_period = pass.due.contains(AppPart::Period as usize);
    let cpu = if wants_cpu || wants_period || reset {
        pass.also.insert(AppPart::Cpu as usize);
        Some(
            collectors
                .cpu
                .sample(options.inspect.as_deref(), &mut collectors.map)?,
        )
    } else {
        let cpu_demanded = pass.demanded.contains(AppPart::Cpu as usize)
            || pass.demanded.contains(AppPart::Period as usize);
        if !cpu_demanded {
            // Not sampled for now: the next sample measures rates afresh.
            collectors.cpu.pause();
        }
        None
    };
    if reset {
        collectors.cpu.reset_period();
        // The period has one reading now; whoever shows it needs a second.
        pass.invalidated.insert(AppPart::Period as usize);
    }
    let period = if wants_period && !reset {
        collectors
            .cpu
            .period(&mut collectors.map)
            .map(|(cpu, since)| PeriodCpu { cpu, since })
    } else {
        None
    };
    let memory = if pass.due.contains(AppPart::Memory as usize) {
        let collector = match &mut collectors.memory {
            Some(collector) => collector,
            None => collectors.memory.insert(WorkingSetCollector::new()?),
        };
        collector.set_recheck_interval(options.recheck);
        collector.set_detail(options.detail);
        let scan = collector.scan(&mut collectors.map)?;
        Some(attribute(&scan, collectors.map.apps()))
    } else {
        None
    };
    Ok(Reading {
        taken: Instant::now(),
        cpu,
        period,
        memory,
        reset,
    })
}
