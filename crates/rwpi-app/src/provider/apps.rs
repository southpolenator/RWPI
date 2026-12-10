//! Per-application data: CPU use since the previous sample, CPU use over a period
//! (since the app started or the user cleared), the memory scan with "freed if
//! closed", sockets and traffic per process, physical disk I/O per process and
//! NPU use per process. One worker takes them all, the CPU sample first (cheap;
//! it ends the interval, and the network, disk and NPU samples are grouped by
//! it), then those and the scan, so parts taken in one pass describe the same
//! moment.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use gpui::{Context, Task};
use rwpi_collectors::app_cpu::AppCpuCollector;
use rwpi_collectors::app_disk::AppDiskCollector;
use rwpi_collectors::app_gpu::AppGpuCollector;
use rwpi_collectors::app_network::AppNetworkCollector;
use rwpi_collectors::app_npu::AppNpuCollector;
use rwpi_collectors::graphics::DeviceMemory;
use rwpi_collectors::npu;
use rwpi_collectors::working_set::{ScanDetail, WorkingSetCollector};
use rwpi_core::app_cpu::AppsCpu;
use rwpi_core::attribution::{attribute, Attribution};
use rwpi_core::disk::{AppsDisk, DiskPeriod};
use rwpi_core::gpu::{split, AppsGpu, GpuAllocation, GpuPeriod};
use rwpi_core::network::{AppsNetwork, NetworkPeriod};
use rwpi_core::npu::{AppsNpu, NpuPeriod};
use rwpi_core::process_map::ProcessMap;

use super::channel;
use super::worker::{self, Demand, Pass, Schedule, Worker};
use crate::settings::{Settings, Traces};

/// A part of the per-application data, sampled on its own schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppPart {
    /// CPU use since the previous CPU sample.
    Cpu = 0,
    /// CPU use, NPU use and (elevated) traffic and disk I/O since the period
    /// started; every such sample is a CPU sample too.
    Period = 1,
    /// The working-set scan.
    Memory = 2,
    /// Sockets and (elevated) traffic per process; every such sample is a CPU
    /// sample too, whose process list it is grouped by.
    Network = 3,
    /// Physical disk I/O per process (elevated); every such sample is a CPU sample
    /// too, whose processes it is resolved by.
    Disk = 4,
    /// NPU use per process; every such sample is a CPU sample too, whose
    /// processes it is resolved by.
    Npu = 5,
    /// GPU use per process; every such sample is a CPU sample too, whose
    /// processes it is resolved by.
    Gpu = 6,
    /// Every GPU and NPU allocation with its users (elevated): a short event
    /// trace, taken with the memory scan when both are due.
    GpuMemory = 7,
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

/// Use over the period, and its start (FILETIME units).
pub struct PeriodData {
    pub cpu: AppsCpu,
    pub since: u64,
    /// Traffic per process instance; `None` where it is not counted (not
    /// elevated).
    pub network: Option<NetworkPeriod>,
    /// Physical disk I/O per process instance; `None` where it is not counted.
    pub disk: Option<DiskPeriod>,
    /// NPU running time per process instance; `None` without an NPU.
    pub npu: Option<NpuPeriod>,
    /// GPU running time per process instance and engine; `None` without a GPU.
    pub gpu: Option<GpuPeriod>,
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
    /// Count network traffic and disk I/O as long as the app runs, not only while
    /// shown.
    traces_always: bool,
}

impl Options {
    fn scan_settings(&mut self, settings: &Settings) {
        self.recheck = settings.recheck.every();
        self.detail = settings.scan_detail();
        self.traces_always = settings.traces == Traces::Always;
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
    network: AppNetworkCollector,
    disk: AppDiskCollector,
    npu: AppNpuCollector,
    gpu: AppGpuCollector,
    /// RAM each process holds for NPU work, read after each memory scan; `None`
    /// without an NPU.
    npu_memory: Option<DeviceMemory>,
    /// Adapters whose memory is RAM (integrated GPUs, NPUs): their allocations
    /// count in what the memory scan cannot see.
    ram_adapters: Vec<u64>,
    /// The allocation trace needs administrator rights.
    elevated: bool,
}

/// One pass: what was asked for at the time.
struct Reading {
    taken: Instant,
    cpu: Option<AppsCpu>,
    /// `None` when not asked for or the period has a single reading yet.
    period: Option<PeriodData>,
    memory: Option<Attribution>,
    network: Option<AppsNetwork>,
    disk: Option<AppsDisk>,
    npu: Option<AppsNpu>,
    gpu: Option<AppsGpu>,
    gpu_memory: Option<Vec<GpuAllocation>>,
    /// The period was started afresh.
    reset: bool,
}

pub struct AppsData {
    worker: Worker,
    options: Arc<Mutex<Options>>,
    cpu: Option<Part<AppsCpu>>,
    period: Option<Part<PeriodData>>,
    memory: Option<Part<Attribution>>,
    network: Option<Part<AppsNetwork>>,
    disk: Option<Part<AppsDisk>>,
    npu: Option<Part<AppsNpu>>,
    gpu: Option<Part<AppsGpu>>,
    gpu_memory: Option<Part<Vec<GpuAllocation>>>,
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
            8,
            || {
                let npus = npu::adapters();
                let gpus = rwpi_collectors::gpu::adapters();
                let ids: Vec<u64> = npus.iter().map(|n| n.id).collect();
                let npu_memory = (!ids.is_empty())
                    .then(|| DeviceMemory::new(&ids))
                    .transpose()
                    .inspect_err(|e| tracing::warn!("NPU memory per process unavailable: {e:#}"))
                    .ok()
                    .flatten();
                let ram_adapters = gpus
                    .iter()
                    .filter(|g| g.integrated)
                    .map(|g| g.id)
                    .chain(ids.iter().copied())
                    .collect();
                Ok(Collectors {
                    cpu: AppCpuCollector::new()?,
                    map: ProcessMap::new(),
                    memory: None,
                    network: AppNetworkCollector::new(),
                    disk: AppDiskCollector::new(),
                    npu: AppNpuCollector::new(&npus),
                    gpu: AppGpuCollector::new(&gpus),
                    npu_memory,
                    ram_adapters,
                    elevated: rwpi_collectors::elevation::is_elevated(),
                })
            },
            move |collectors, pass| collect(collectors, pass, &shared),
            |collectors| {
                collectors.cpu.pause();
                collectors.network.pause();
                collectors.disk.pause();
                collectors.npu.pause();
                collectors.gpu.pause();
            },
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
            network: None,
            disk: None,
            npu: None,
            gpu: None,
            gpu_memory: None,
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
        if let Some(network) = reading.network {
            self.network = Some(Part::new(network, taken, seq));
        }
        if let Some(disk) = reading.disk {
            self.disk = Some(Part::new(disk, taken, seq));
        }
        if let Some(allocations) = reading.gpu_memory {
            self.gpu_memory = Some(Part::new(allocations, taken, seq));
        }
        if let Some(gpu) = reading.gpu {
            self.gpu = Some(Part::new(gpu, taken, seq));
        }
        if let Some(npu) = reading.npu {
            self.npu = Some(Part::new(npu, taken, seq));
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

    pub fn period(&self) -> Option<&Part<PeriodData>> {
        self.period.as_ref()
    }

    pub fn disk(&self) -> Option<&Part<AppsDisk>> {
        self.disk.as_ref()
    }

    /// GPU and NPU allocations with their users, from the latest trace.
    pub fn gpu_memory(&self) -> Option<&Part<Vec<GpuAllocation>>> {
        self.gpu_memory.as_ref()
    }

    pub fn gpu(&self) -> Option<&Part<AppsGpu>> {
        self.gpu.as_ref()
    }

    pub fn npu(&self) -> Option<&Part<AppsNpu>> {
        self.npu.as_ref()
    }

    pub fn network(&self) -> Option<&Part<AppsNetwork>> {
        self.network.as_ref()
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
    let wants_network = pass.due.contains(AppPart::Network as usize);
    let wants_disk = pass.due.contains(AppPart::Disk as usize);
    let wants_npu = pass.due.contains(AppPart::Npu as usize);
    let wants_gpu = pass.due.contains(AppPart::Gpu as usize);
    let period_demanded = pass.demanded.contains(AppPart::Period as usize);
    collectors.network.set_always(options.traces_always);
    collectors.disk.set_always(options.traces_always);
    // Counted from here on, so the counts cover the CPU sample's moment; paused
    // (unless they count always) while nothing shows them.
    if wants_network || wants_period {
        collectors.network.prepare();
    } else if !pass.demanded.contains(AppPart::Network as usize) && !period_demanded {
        collectors.network.pause();
    }
    if wants_disk || wants_period {
        collectors.disk.prepare();
    } else if !pass.demanded.contains(AppPart::Disk as usize) && !period_demanded {
        collectors.disk.pause();
    }
    // A fresh span starts here when sampling was paused; the running totals need
    // nothing in between, so there is nothing to stop.
    if wants_gpu {
        collectors.gpu.prepare();
    } else if !pass.demanded.contains(AppPart::Gpu as usize) {
        collectors.gpu.pause();
    }
    if wants_npu {
        collectors.npu.prepare();
    } else if !pass.demanded.contains(AppPart::Npu as usize) {
        collectors.npu.pause();
    }
    let cpu = if wants_cpu
        || wants_period
        || wants_network
        || wants_disk
        || wants_gpu
        || wants_npu
        || reset
    {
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
        collectors.network.reset_period();
        collectors.disk.reset_period();
        if let Some(cpu) = &cpu {
            collectors.npu.reset_period(cpu);
            collectors.gpu.reset_period(cpu);
        }
        // The period has one reading now; whoever shows it needs a second.
        pass.invalidated.insert(AppPart::Period as usize);
    }
    // Grouped by the CPU sample just taken: the same processes, the same moment.
    let network = match (&cpu, wants_network) {
        (Some(cpu), true) => Some(collectors.network.sample(cpu)?),
        _ => None,
    };
    // Resolved by the processes of that CPU sample.
    let disk = match (&cpu, wants_disk) {
        (Some(cpu), true) => collectors.disk.sample(cpu),
        _ => None,
    };
    let gpu = match (&cpu, wants_gpu) {
        (Some(cpu), true) => collectors.gpu.sample(cpu),
        _ => None,
    };
    let npu = match (&cpu, wants_npu) {
        (Some(cpu), true) => collectors.npu.sample(cpu),
        _ => None,
    };
    let period = if wants_period && !reset {
        let cpu_period = collectors.cpu.period(&mut collectors.map);
        cpu_period.map(|(cpu, since)| PeriodData {
            // Resolved by the period's processes, which include those that
            // exited during it.
            network: collectors.network.period(&cpu),
            disk: collectors.disk.period(&cpu),
            npu: collectors.npu.period(&cpu),
            gpu: collectors.gpu.period(&cpu),
            cpu,
            since,
        })
    } else {
        None
    };
    // One allocation trace serves GPU memory per application and the device
    // memory the memory scan cannot see.
    let wants_scan = pass.due.contains(AppPart::Memory as usize);
    let gpu_memory = if collectors.elevated
        && (pass.due.contains(AppPart::GpuMemory as usize)
            || (wants_scan && !collectors.ram_adapters.is_empty()))
    {
        match rwpi_collectors::graphics::allocations() {
            Ok(allocations) => {
                pass.also.insert(AppPart::GpuMemory as usize);
                Some(allocations)
            }
            Err(e) => {
                tracing::debug!("GPU allocations: {e:#}");
                None
            }
        }
    } else {
        None
    };
    let memory = if wants_scan {
        let collector = match &mut collectors.memory {
            Some(collector) => collector,
            None => collectors.memory.insert(WorkingSetCollector::new()?),
        };
        collector.set_recheck_interval(options.recheck);
        collector.set_detail(options.detail);
        let scan = collector.scan(&mut collectors.map)?;
        let mut attribution = attribute(&scan, collectors.map.apps());
        // Device memory the scan cannot see: held for the GPU or NPU, in no working
        // set. Exact per process from the allocation trace (elevated), else the
        // NPUs' counters.
        if let Some(allocations) = &gpu_memory {
            let ram = &collectors.ram_adapters;
            let by_pid = split(allocations, |a| a.resident && ram.contains(&a.adapter))
                .into_iter()
                .map(|(pid, share)| (pid, share.fair))
                .collect();
            attribution.add_device_memory(&by_pid);
        } else if let Some(npu_memory) = &collectors.npu_memory {
            match npu_memory.by_pid() {
                Ok(by_pid) => attribution.add_device_memory(&by_pid),
                Err(e) => tracing::debug!("NPU memory per process: {e:#}"),
            }
        }
        Some(attribution)
    } else {
        None
    };
    Ok(Reading {
        taken: Instant::now(),
        cpu,
        period,
        memory,
        network,
        disk,
        npu,
        gpu,
        gpu_memory,
        reset,
    })
}
