//! Per-application data: CPU use since the previous sample, CPU use over a period
//! (since the collection started or the user cleared), the memory scan with
//! "freed if closed", sockets and traffic per process, physical disk I/O per
//! process, GPU and NPU use per process, and Windows' energy estimates. One
//! worker takes them all, the CPU sample first (cheap; it ends the interval, and
//! the network, disk, GPU and NPU samples are grouped by it), then those and the
//! scan, so parts taken in one pass describe the same moment.
//!
//! The worker runs in the UI's process; what needs administrator rights goes
//! through its [`Privileged`](crate::collectors::privileged::Privileged), the RWPI
//! service when it is installed.

mod memory;
pub use memory::{MemoryPeaks, MemoryPeriod};

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::collectors::app_cpu::AppCpuCollector;
use crate::collectors::app_disk::AppDiskCollector;
use crate::collectors::app_gpu::AppGpuCollector;
use crate::collectors::app_network::AppNetworkCollector;
use crate::collectors::app_npu::AppNpuCollector;
use crate::collectors::energy::EnergyEstimator;
use crate::collectors::graphics::DeviceMemory;
use crate::collectors::icon::{process_icons, ProcessIcons};
use crate::collectors::npu;
use crate::collectors::privileged::{Privileged, ScanRequest, Trace, TraceUse};
use crate::collectors::process_control::{AccountCache, Accounts};
use crate::collectors::working_set::ScanDetail;
use crate::model::app_cpu::AppsCpu;
use crate::model::app_energy::{split_energy, AppsEnergy, EnergyPeriod, EnergyProcess};
use crate::model::attribution::Attribution;
use crate::model::disk::{AppsDisk, DiskPeriod, FileIo};
use crate::model::gpu::{AppsGpu, GpuAllocation, GpuPeriod};
use crate::model::network::{AppsNetwork, NetworkPeriod};
use crate::model::npu::{AppsNpu, NpuPeriod};
use crate::model::power::EnergyEstimate;
use crate::model::process_map::{Ancestry, ProcessId, ProcessMap};
use serde::{Deserialize, Serialize};

use crate::provider::channel::Sender;
use crate::provider::worker::{self, Pass, Worker};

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
    /// Windows' energy estimate per application and component (elevated, or
    /// through the service): a trace session that runs while demanded; E3
    /// estimates about once a minute.
    Energy = 8,
    /// Subscription only. The memory scan takes the counts on its own schedule.
    Cache = 9,
    /// Energy and period process list without requesting other I/O traces.
    PowerPeriod = 10,
    /// Local sockets and their owners, without requesting a traffic trace.
    Ports = 11,
    /// File requests per PID and path, independent of the physical disk trace.
    Files = 12,
}

/// Number of [`AppPart`]s: the worker's sources.
pub const PARTS: usize = 13;

/// File requests in one refresh interval, or why they could not be counted.
pub enum FileActivity {
    NeedsAdmin,
    Unavailable,
    Sample(Box<FileIo>, Duration),
}

/// The period's process identities (including exits) and observed Wh.
pub struct PowerPeriod {
    pub cpu: AppsCpu,
    pub since: u64,
    pub wh: Arc<AppsEnergy>,
}

/// Use over the period, and its start (FILETIME units).
#[derive(Serialize, Deserialize, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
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

/// How the parts are taken; set by the UI from its settings and selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Options {
    /// The application whose threads CPU samples describe.
    pub inspect: Option<String>,
    /// Classify every process afresh this often (`WorkingSetCollector`).
    pub recheck: Option<Duration>,
    /// See `ScanDetail::match_contents`.
    pub match_contents: bool,
    /// See `ScanDetail::classify_private`.
    pub classify_private: bool,
    /// Count network traffic and disk I/O as long as the collection runs, not
    /// only while shown.
    pub traces_always: bool,
}

impl Default for Options {
    fn default() -> Self {
        let detail = ScanDetail::default();
        Self {
            inspect: None,
            recheck: None,
            match_contents: detail.match_contents,
            classify_private: detail.classify_private,
            traces_always: true,
        }
    }
}

/// What the worker reads before each pass.
#[derive(Debug, Default)]
pub struct Control {
    pub options: Options,
    /// Start the period afresh at the next CPU sample.
    pub reset_period: bool,
    /// Independent of Applications. Old file samples may still be in flight at Clear.
    pub file_generation: u64,
}

/// One pass: what was asked for at the time.
#[derive(Serialize, Deserialize)]
pub struct Reading {
    /// Retained parent links from the local worker, never sent to the service.
    #[serde(skip)]
    pub ancestry: Arc<Ancestry>,
    /// File identities already known locally, including period exits.
    #[serde(skip)]
    pub process_icons: Arc<ProcessIcons>,
    /// Local to the UI process, relative to the interactive user's token.
    #[serde(skip)]
    pub accounts: Arc<Accounts>,
    /// When the pass ended; sent as an age (instants do not cross processes).
    #[serde(skip, default = "Instant::now")]
    pub taken: Instant,
    pub cpu: Option<AppsCpu>,
    /// `None` when not asked for or the period has a single reading yet.
    pub period: Option<PeriodData>,
    pub memory: Option<Attribution>,
    /// Accumulated locally from the same scans in either period mode.
    #[serde(skip)]
    pub memory_period: Option<Arc<MemoryPeriod>>,
    pub network: Option<AppsNetwork>,
    /// Keep sockets without a running owner, too. Local to the UI.
    #[serde(skip)]
    pub ports: Option<Result<Vec<crate::model::network::OwnedSocket>, String>>,
    #[serde(skip)]
    pub files: Option<FileActivity>,
    #[serde(skip)]
    pub file_generation: u64,
    pub disk: Option<AppsDisk>,
    pub npu: Option<AppsNpu>,
    pub gpu: Option<AppsGpu>,
    pub gpu_memory: Option<Vec<GpuAllocation>>,
    /// A new energy estimate, when one arrived.
    pub energy: Option<EnergyEstimate>,
    /// The latest estimate shared out between processes, when a new estimate
    /// or CPU sample arrived while energy is demanded.
    pub apps_energy: Option<AppsEnergy>,
    #[serde(skip)]
    pub power_period: Option<PowerPeriod>,
    /// The period was started afresh.
    pub reset: bool,
}

/// The collectors, on the worker thread, with what needs administrator rights
/// (`privileged`: in this process or the RWPI service), and the one map of processes to
/// applications that every per-application result is grouped by: each collector
/// updates it from the process list it reads before grouping by it, so a result
/// never has a process the map does not know, and every page agrees on which
/// application a process belongs to. The memory collector is made when first
/// needed: making it enables a privilege and prepares a scan.
struct Collectors {
    accounts: AccountCache,
    map: ProcessMap,
    cpu: AppCpuCollector,
    network: AppNetworkCollector,
    disk: AppDiskCollector,
    files: TraceUse,
    file_generation: u64,
    npu: AppNpuCollector,
    gpu: AppGpuCollector,
    /// RAM each process holds for NPU work, read after each memory scan; `None`
    /// without an NPU.
    npu_memory: Option<DeviceMemory>,
    integrated_gpus: Vec<u64>,
    npu_ids: Vec<u64>,
    energy: EnergyEstimator,
    energy_period: EnergyPeriod,
    cache: TraceUse,
    memory_period: Arc<MemoryPeriod>,
    /// Each process's processor time in the latest CPU sample: how a record
    /// naming several processes is shared between them.
    cpu_weights: std::collections::HashMap<ProcessId, f64>,
    privileged: Box<dyn Privileged>,
}

/// Starts the worker; its readings go to `tx`, and it reads `control` before
/// each pass. Sources are [`AppPart`]s. What needs administrator rights goes
/// through the `Privileged` that `privileged` makes, on the worker thread
/// (connecting to the service may take a while).
pub fn spawn(
    control: Arc<Mutex<Control>>,
    tx: Sender<Reading>,
    privileged: impl FnOnce() -> Box<dyn Privileged> + Send + 'static,
) -> Worker {
    worker::spawn(
        "applications",
        PARTS,
        || {
            let npus = npu::adapters();
            let gpus = crate::collectors::gpu::adapters();
            let ids: Vec<u64> = npus.iter().map(|n| n.id).collect();
            let npu_memory = (!ids.is_empty())
                .then(|| DeviceMemory::new(&ids))
                .transpose()
                .inspect_err(|e| tracing::warn!("NPU memory per process unavailable: {e:#}"))
                .ok()
                .flatten();
            let integrated_gpus = gpus.iter().filter(|g| g.integrated).map(|g| g.id).collect();
            Ok(Collectors {
                accounts: AccountCache::default(),
                cpu: AppCpuCollector::new()?,
                map: ProcessMap::new(),
                network: AppNetworkCollector::new(),
                disk: AppDiskCollector::new(),
                files: TraceUse::new(Trace::Files),
                file_generation: 0,
                npu: AppNpuCollector::new(&npus),
                gpu: AppGpuCollector::new(&gpus),
                npu_memory,
                integrated_gpus,
                npu_ids: ids,
                energy: EnergyEstimator::new(),
                energy_period: EnergyPeriod::new(crate::collectors::power::filetime_now()),
                cache: TraceUse::new(Trace::Cache),
                memory_period: Arc::new(MemoryPeriod::new()),
                cpu_weights: Default::default(),
                privileged: privileged(),
            })
        },
        move |collectors, pass| collect(collectors, pass, &control),
        |collectors| {
            let privileged = collectors.privileged.as_mut();
            collectors.cpu.pause(privileged);
            collectors.network.pause(privileged);
            collectors.disk.pause(privileged);
            collectors.files.stop(privileged);
            collectors.npu.pause();
            collectors.gpu.pause();
            collectors.energy.pause(privileged);
            collectors.cache.stop(privileged);
        },
        tx,
    )
}

/// Collects what `pass` asks for: the CPU sample first, then the memory scan.
fn collect(
    collectors: &mut Collectors,
    pass: &mut Pass,
    control: &Mutex<Control>,
) -> anyhow::Result<Reading> {
    let (reset, options, file_generation) = {
        let mut control = control.lock().unwrap_or_else(PoisonError::into_inner);
        let reset = std::mem::take(&mut control.reset_period);
        (reset, control.options.clone(), control.file_generation)
    };
    let wants_cpu = pass.due.contains(AppPart::Cpu as usize);
    let wants_period = pass.due.contains(AppPart::Period as usize);
    let wants_power_period = pass.due.contains(AppPart::PowerPeriod as usize);
    let power_demanded = pass.demanded.contains(AppPart::PowerPeriod as usize);
    let wants_network = pass.due.contains(AppPart::Network as usize);
    let wants_ports = pass.due.contains(AppPart::Ports as usize);
    let wants_files = pass.due.contains(AppPart::Files as usize);
    let wants_disk = pass.due.contains(AppPart::Disk as usize);
    let wants_npu = pass.due.contains(AppPart::Npu as usize);
    let wants_gpu = pass.due.contains(AppPart::Gpu as usize);
    let period_demanded = pass.demanded.contains(AppPart::Period as usize);
    let privileged = collectors.privileged.as_mut();
    privileged.settle();
    if wants_files {
        if collectors.file_generation != file_generation {
            // Rejoin at a fresh trace boundary. No other client's totals change.
            collectors.files.stop(privileged);
            collectors.file_generation = file_generation;
        }
        collectors.files.start(privileged);
    } else if !pass.demanded.contains(AppPart::Files as usize) {
        collectors.files.stop(privileged);
    }
    let cache = pass.demanded.contains(AppPart::Cache as usize);
    let wants_scan = pass.due.contains(AppPart::Memory as usize)
        || (cache && pass.due.contains(AppPart::Cache as usize))
        || (reset && pass.demanded.contains(AppPart::Memory as usize));
    if cache && wants_scan && !reset {
        collectors.cache.start(privileged);
    } else if !cache {
        collectors.cache.stop(privileged);
    }
    collectors
        .network
        .set_always(options.traces_always, privileged);
    collectors
        .disk
        .set_always(options.traces_always, privileged);
    // Counted from here on, so the counts cover the CPU sample's moment; paused
    // (unless they count always) while nothing shows them.
    if wants_network || wants_period {
        collectors.network.prepare(privileged);
    } else if !pass.demanded.contains(AppPart::Network as usize) && !period_demanded {
        collectors.network.pause(privileged);
    }
    if wants_disk || wants_period {
        collectors.disk.prepare(privileged);
    } else if !pass.demanded.contains(AppPart::Disk as usize) && !period_demanded {
        collectors.disk.pause(privileged);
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
        || wants_power_period
        || wants_network
        || wants_ports
        || wants_files
        || wants_disk
        || wants_gpu
        || wants_npu
        || reset
    {
        pass.also.insert(AppPart::Cpu as usize);
        Some(
            collectors
                .cpu
                .sample(options.inspect.as_deref(), &mut collectors.map, privileged)?,
        )
    } else {
        let cpu_demanded = power_demanded
            || pass.demanded.contains(AppPart::Cpu as usize)
            || pass.demanded.contains(AppPart::Period as usize);
        if !cpu_demanded {
            // Not sampled for now: the next sample measures rates afresh.
            collectors.cpu.pause(privileged);
        }
        None
    };
    if reset {
        collectors.cpu.reset_period();
        collectors.energy_period = EnergyPeriod::new(crate::collectors::power::filetime_now());
        pass.invalidated.insert(AppPart::PowerPeriod as usize);
        collectors.memory_period = Arc::new(MemoryPeriod::new());
        if cache {
            // Rejoin at a timestamp boundary without releasing the recorder.
            collectors.cache = TraceUse::new(Trace::Cache);
            collectors.cache.start(privileged);
        }
        if !wants_scan {
            pass.invalidated.insert(AppPart::Memory as usize);
        }
        collectors.network.reset_period(privileged);
        collectors.disk.reset_period(privileged);
        if let Some(cpu) = &cpu {
            collectors.npu.reset_period(cpu);
            collectors.gpu.reset_period(cpu);
        }
        // The period has one reading now; whoever shows it needs a second.
        pass.invalidated.insert(AppPart::Period as usize);
    }
    // Grouped by the CPU sample just taken: the same processes, the same moment.
    let (network, ports) = match &cpu {
        Some(cpu) if wants_ports || wants_network => match crate::collectors::network::sockets() {
            Ok(sockets) => {
                let network = wants_network.then(|| {
                    collectors
                        .network
                        .sample_with_sockets(cpu, privileged, &sockets)
                });
                (network, Some(Ok(sockets)))
            }
            Err(error) if wants_ports => (None, Some(Err(format!("{error:#}")))),
            Err(error) => return Err(error),
        },
        _ => (None, None),
    };
    let files = wants_files.then(|| {
        if !privileged.elevated() {
            return FileActivity::NeedsAdmin;
        }
        let trace = &mut collectors.files;
        // Give the first buffer time to fill before calculating rates.
        if trace.counting() {
            let wait = Duration::from_millis(200).saturating_sub(trace.since().elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        let Some((io, span)) = trace.take(privileged, |p| p.file_io()) else {
            trace.stop(privileged);
            return FileActivity::Unavailable;
        };
        #[cfg(windows)]
        let io = {
            // Resolve drive letters in the interactive session, off the UI thread.
            let to_dos = crate::collectors::identity::nt_to_dos_paths();
            let mut resolved = FileIo::default();
            resolved.truncated = io.truncated;
            resolved.interrupted = io.interrupted;
            resolved.disk_unavailable = io.disk_unavailable;
            resolved.lost_events = io.lost_events;
            resolved.lost_buffers = io.lost_buffers;
            let mut originals = std::collections::HashMap::new();
            let mut convert = |path: &str| {
                if let Some(dos) = to_dos(path) {
                    originals.insert(dos.clone(), path.to_owned());
                    dos
                } else {
                    path.to_owned()
                }
            };
            for (pid, path, stats) in io.named() {
                resolved.record(pid, &convert(path), stats);
            }
            for (id, path) in io.resolved {
                resolved.resolved.insert(id, convert(&path));
            }
            for ((pid, id, _), stats) in io.pending {
                if let Some(path) = resolved.resolved.get(&id).cloned() {
                    resolved.record(pid, &path, stats);
                } else {
                    resolved.defer(pid, id, stats);
                }
            }
            resolved.originals = originals;
            resolved
        };
        FileActivity::Sample(Box::new(io), span)
    });
    // Resolved by the processes of that CPU sample.
    let disk = match (&cpu, wants_disk) {
        (Some(cpu), true) => collectors.disk.sample(cpu, privileged),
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
            network: collectors.network.period(&cpu, privileged),
            disk: collectors.disk.period(&cpu, privileged),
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
    let gpu_memory = if privileged.elevated()
        && (pass.due.contains(AppPart::GpuMemory as usize)
            || (wants_scan
                && (!collectors.integrated_gpus.is_empty() || !collectors.npu_ids.is_empty())))
    {
        match privileged.gpu_allocations() {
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
        pass.also.insert(AppPart::Memory as usize);
        // Avoid dividing the first partial buffer by a few microseconds.
        let misses = if cache
            && !reset
            && collectors.cache.since().elapsed() >= Duration::from_millis(200)
        {
            collectors.cache.take(privileged, |p| p.cache_misses())
        } else {
            None
        };
        // Grouped as the other parts are: by the map, brought up to date with
        // the process list unless the CPU sample of this pass just did.
        if cpu.is_none() {
            collectors.cpu.update_map(&mut collectors.map, privileged)?;
        }
        let mut attribution = privileged.scan(&ScanRequest {
            processes: collectors.map.known(),
            recheck: options.recheck,
            match_contents: options.match_contents,
            classify_private: options.classify_private,
        })?;
        // Estimate overlap with working sets using allocation users when
        // elevated. Only the NPU counters are additive without the trace.
        if let Some(allocations) = &gpu_memory {
            attribution.add_device_allocations(
                allocations,
                &collectors.integrated_gpus,
                &collectors.npu_ids,
            );
        } else if let Some(npu_memory) = &collectors.npu_memory {
            match npu_memory.by_pid() {
                Ok(by_pid) => attribution.add_device_memory(&by_pid),
                Err(e) => tracing::debug!("NPU memory per process: {e:#}"),
            }
        }
        if cache {
            attribution.cache_issue = collectors.cache.cache_issue().cloned();
        }
        Arc::make_mut(&mut collectors.memory_period).record(&mut attribution, misses);
        Some(attribution)
    } else {
        None
    };
    if let Some(cpu) = &cpu {
        collectors.cpu_weights = cpu
            .processes
            .iter()
            .map(|p| {
                let id = ProcessId {
                    pid: p.pid,
                    create_time: p.create_time,
                };
                (id, p.usage.total())
            })
            .collect();
    }
    let energy_demanded = pass.demanded.contains(AppPart::Energy as usize) || power_demanded;
    let mut apps_energy = None;
    let energy = if pass.due.contains(AppPart::Energy as usize) || wants_power_period {
        pass.also.insert(AppPart::Energy as usize);
        collectors.energy.sample_cycles(privileged, |cycle| {
            let watts = apps_energy_for(cycle, &collectors.map, &collectors.cpu_weights);
            collectors.energy_period.record(cycle.ended_at, &watts);
            apps_energy = Some(watts);
        })
    } else {
        if !energy_demanded {
            collectors.energy.pause(privileged);
        }
        None
    };
    // New CPU weights can change the latest split, never an earlier cycle's Wh.
    if apps_energy.is_none() && energy_demanded && cpu.is_some() {
        apps_energy = collectors
            .energy
            .latest()
            .map(|latest| apps_energy_for(&latest.cycle, &collectors.map, &collectors.cpu_weights));
    }
    let power_period = if wants_power_period && !reset {
        collectors
            .cpu
            .period(&mut collectors.map)
            .map(|(cpu, since)| PowerPeriod {
                cpu,
                since,
                wh: collectors.energy_period.wh.clone(),
            })
    } else {
        if energy.is_some() && !power_demanded {
            pass.invalidated.insert(AppPart::PowerPeriod as usize);
        }
        None
    };
    Ok(Reading {
        ancestry: Arc::new(collectors.map.ancestry()),
        process_icons: Arc::new(process_icons(&collectors.map)),
        accounts: collectors.accounts.sample(&collectors.map, privileged),
        taken: Instant::now(),
        cpu,
        period,
        memory_period: memory.as_ref().map(|_| collectors.memory_period.clone()),
        memory,
        network,
        ports,
        files,
        file_generation,
        disk,
        npu,
        gpu,
        gpu_memory,
        energy,
        apps_energy,
        power_period,
        reset,
    })
}

/// `cycle` shared out between the processes `map` knows, by `weights`.
fn apps_energy_for(
    cycle: &crate::model::power::EnergyCycle,
    map: &ProcessMap,
    weights: &std::collections::HashMap<ProcessId, f64>,
) -> AppsEnergy {
    let known = map.known();
    let processes: Vec<EnergyProcess> = known
        .iter()
        .map(|info| EnergyProcess {
            info,
            weight: weights.get(&ProcessId::of(info)).copied().unwrap_or(0.),
        })
        .collect();
    #[cfg(windows)]
    let to_dos = crate::collectors::identity::nt_to_dos_paths();
    #[cfg(not(windows))]
    let to_dos = |_: &str| None;
    split_energy(cycle, &processes, to_dos)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::provider::{channel, worker::Schedule};
    use crate::service::source::privileged_for_tests;

    #[test]
    fn files_follow_demand_and_report_access_or_the_test_file() {
        let (tx, rx) = channel::channel();
        let client = privileged_for_tests().unwrap();
        let elevated = client.elevated();
        let control = Arc::new(Mutex::new(Control::default()));
        let worker = spawn(control.clone(), tx, move || client);
        let demand = worker.demand(AppPart::Files as usize, Schedule::Manual);
        let read = || {
            rx.recv_timeout(Duration::from_secs(15))
                .expect("file activity")
        };
        let first = read();
        assert!(first.cpu.is_some() && first.disk.is_none());
        assert_eq!(first.file_generation, 0);
        match first.files.unwrap() {
            FileActivity::NeedsAdmin => assert!(!elevated),
            FileActivity::Unavailable => panic!("file trace failed"),
            FileActivity::Sample(..) => {
                let pid = std::process::id();
                let name = format!("rwpi-file-activity-{pid}.tmp");
                let path = std::env::temp_dir().join(&name);
                use std::io::Write;
                let mut file = std::fs::File::create_new(&path).unwrap();
                file.write_all(&[42; 4096]).unwrap();
                file.sync_all().unwrap();
                drop(file);
                std::fs::remove_file(&path).unwrap();
                let mut observed = crate::model::disk::FileStats::default();
                for _ in 0..10 {
                    std::thread::sleep(Duration::from_millis(200));
                    demand.refresh();
                    if let Some(FileActivity::Sample(io, _)) = read().files {
                        if let Some(files) = io.processes.get(&pid) {
                            for (path, stats) in files {
                                if path.ends_with(&name) {
                                    observed.add(*stats);
                                }
                            }
                            if observed.bytes.written >= 4096 && observed.flushes != 0 {
                                break;
                            }
                        }
                    }
                }
                assert!(observed.bytes.written >= 4096, "missing write to {name}");
                assert!(observed.flushes > 0, "missing flush of {name}");
            }
        }
        control.lock().unwrap().file_generation += 1;
        demand.refresh();
        let after_clear = read();
        assert_eq!(after_clear.file_generation, 1);
        assert!(!after_clear.reset);
        drop(demand);
        worker.request(AppPart::Cpu as usize);
        assert!(read().files.is_none());
    }

    #[test]
    fn ports_keep_listeners_connections_and_udp_without_a_traffic_sample() {
        use crate::model::network::{Socket, TcpState};
        use std::net::{TcpListener, TcpStream, UdpSocket};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        let (_server, peer) = listener.accept().unwrap();
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let udp_address = udp.local_addr().unwrap();
        let (tx, rx) = channel::channel();
        let control = Arc::new(Mutex::new(Control::default()));
        let worker = spawn(control, tx, || privileged_for_tests().unwrap());
        let demand = worker.demand(AppPart::Ports as usize, Schedule::Manual);
        let read = || {
            let reading = rx
                .recv_timeout(Duration::from_secs(15))
                .expect("ports reading");
            assert!(reading.network.is_none());
            let pid = std::process::id();
            assert!(reading
                .cpu
                .unwrap()
                .processes
                .iter()
                .any(|p| p.pid == pid && p.exit.is_none()));
            reading
                .ports
                .unwrap()
                .unwrap()
                .into_iter()
                .filter(|s| s.pid == pid)
                .map(|s| s.socket)
                .collect::<Vec<_>>()
        };
        let sockets = read();
        let listening = |s: &Socket| matches!(s, Socket::Tcp { local, state: TcpState::Listen, .. } if *local == address);
        assert!(sockets.iter().any(listening));
        assert!(sockets.contains(&Socket::Tcp {
            local: address,
            remote: peer,
            state: TcpState::Established
        }));
        assert!(sockets.contains(&Socket::Udp { local: udp_address }));
        drop(listener);
        drop(client);
        demand.refresh();
        let sockets = read();
        assert!(!sockets.iter().any(listening));
        assert!(sockets.contains(&Socket::Udp { local: udp_address }));
    }

    #[test]
    #[ignore = "requires administrator rights and a Windows energy estimate"]
    fn power_period_counts_windows_energy_and_clears() {
        let client = privileged_for_tests().expect("privileged client");
        assert!(client.elevated());
        let (tx, rx) = channel::channel();
        let control = Arc::new(Mutex::new(Control::default()));
        let worker = spawn(control.clone(), tx, move || client);
        let demand = worker.demand(
            AppPart::PowerPeriod as usize,
            Schedule::Every(Duration::from_secs(2)),
        );
        let wait = |matches: fn(&Reading) -> bool, seconds| {
            let deadline = Instant::now() + Duration::from_secs(seconds);
            while Instant::now() < deadline {
                if let Some(reading) = rx.try_recv_all().into_iter().find(matches) {
                    return Some(reading);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            None
        };
        let measured = wait(
            |r| {
                r.power_period
                    .as_ref()
                    .is_some_and(|p| p.wh.duration_ms > 0)
            },
            120,
        );
        control.lock().unwrap().reset_period = true;
        worker.request(AppPart::Cpu as usize);
        let cleared = wait(
            |r| {
                r.power_period
                    .as_ref()
                    .is_some_and(|p| p.wh.duration_ms == 0)
            },
            15,
        );
        drop(demand);
        worker.request(AppPart::Cpu as usize);
        wait(|r| r.cpu.is_some() && r.power_period.is_none(), 15).expect("energy released");
        let period = measured.expect("Windows estimate").power_period.unwrap();
        println!(
            "{} Wh over {} ms, {} processes",
            period.wh.total,
            period.wh.duration_ms,
            period.wh.processes.len()
        );
        assert!(period.wh.total > 0.);
        assert!(!period.wh.processes.is_empty());
        let sum = period.wh.of(period.wh.processes.keys().copied()).unwrap();
        assert!((sum + period.wh.unmatched - period.wh.total).abs() < 1e-9);
        let fresh = cleared.expect("new baseline").power_period.unwrap();
        assert!(fresh.since > period.since);
        assert_eq!(fresh.wh.total, 0.);
    }

    #[test]
    #[ignore = "needs administrator rights and a free LLCMisses counter"]
    fn memory_records_cache_misses_only_while_requested() {
        let client = privileged_for_tests().expect("privileged client");
        assert!(client.elevated());
        let (tx, rx) = channel::channel();
        let control = Arc::new(Mutex::new(Control::default()));
        let worker = spawn(control.clone(), tx, move || client);
        let cache = worker.demand(AppPart::Cache as usize, Schedule::Manual);
        let _memory = worker.demand(AppPart::Memory as usize, Schedule::Manual);
        let scan = || {
            let start = Instant::now();
            loop {
                if let Some(r) = rx.try_recv_all().into_iter().find(|r| r.memory.is_some()) {
                    return (r.memory.unwrap(), r.memory_period.unwrap());
                }
                assert!(
                    start.elapsed() < Duration::from_secs(30),
                    "memory scan timed out"
                );
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        scan();
        let data = vec![1u64; 8 * 1024 * 1024];
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            std::hint::black_box(std::hint::black_box(&data).iter().sum::<u64>());
            std::thread::sleep(Duration::from_millis(10));
        }
        worker.request(AppPart::Memory as usize);
        let (measured, period) = scan();
        control.lock().unwrap().reset_period = true;
        worker.request(AppPart::Cpu as usize);
        let (baseline, cleared) = scan();
        std::thread::sleep(Duration::from_millis(1500));
        worker.request(AppPart::Memory as usize);
        let (_, resumed) = scan();
        // Wait for the worker to release its session before any assertion
        // can unwind the test and exit the process.
        drop(cache);
        worker.request(AppPart::Memory as usize);
        let (off, _) = scan();
        let own = measured
            .processes
            .iter()
            .find(|p| p.pid == std::process::id())
            .expect("own process");
        let id = ProcessId {
            pid: own.pid,
            create_time: own.create_time,
        };
        println!(
            "own LLC misses/s: {:?}, total: {:?}",
            own.cache_misses_per_sec, period.processes[&id].misses
        );
        assert!(own.cache_misses_per_sec.is_some_and(|n| n > 0));
        assert!(period.processes[&id].misses.is_some_and(|n| n > 0));
        assert!(cleared.since > period.since);
        assert_eq!(cleared.covered, Duration::ZERO);
        assert!(cleared.processes.values().all(|p| p.misses.is_none()));
        assert_eq!(
            cleared.flat.private,
            baseline
                .processes
                .iter()
                .map(|p| p.usage.private_total())
                .sum::<u64>()
        );
        assert!(resumed.covered > Duration::ZERO);
        assert!(resumed.processes.values().any(|p| p.misses.is_some()));
        assert!(off
            .processes
            .iter()
            .all(|p| p.cache_misses_per_sec.is_none()));
    }
}
