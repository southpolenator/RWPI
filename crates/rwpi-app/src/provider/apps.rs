//! Per-application data (see `rwpi_data::provider::apps`), collected by a
//! worker in this process; what needs administrator rights is done by the RWPI
//! service when it is installed (`rwpi_data::service::source`), else here. This
//! entity caches the latest of each part.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use gpui::{Context, Task};
use rwpi_data::collectors::privileged::Host;
use rwpi_data::model::app_cpu::AppsCpu;
use rwpi_data::model::app_energy::AppsEnergy;
use rwpi_data::model::attribution::Attribution;
use rwpi_data::model::disk::AppsDisk;
use rwpi_data::model::gpu::{AppsGpu, GpuAllocation};
use rwpi_data::model::network::{AppsNetwork, OwnedSocket};
use rwpi_data::model::npu::AppsNpu;
use rwpi_data::model::power::EnergyEstimate;
use rwpi_data::provider::apps::{self, Control, MemoryPeriod, Options, PowerPeriod, Reading};
pub use rwpi_data::provider::apps::{AppPart, FileActivity, PeriodData};
use rwpi_data::provider::worker::Worker;
use rwpi_data::service::source::{Origin, Source, SourceHandle};

use super::channel;
use super::worker::{Demand, Schedule};
use crate::settings::{Settings, Traces};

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

/// The settings' part of the options.
fn apply_settings(options: &mut Options, settings: &Settings) {
    let detail = settings.scan_detail();
    options.recheck = settings.recheck.every();
    options.match_contents = detail.match_contents;
    options.classify_private = detail.classify_private;
    options.traces_always = settings.traces == Traces::Always;
}

/// Keep the process identities from the same pass, even if a newer CPU
/// reading arrives before the view sees the sockets.
pub struct Ports {
    pub sockets: Vec<OwnedSocket>,
    pub cpu: Arc<AppsCpu>,
}

/// Deliver every file interval, even when several readings share a UI notification.
pub struct FileSample {
    pub activity: FileActivity,
    pub cpu: Arc<AppsCpu>,
    pub generation: u64,
}

impl gpui::EventEmitter<FileSample> for AppsData {}

pub struct AppsData {
    pub ancestry: Arc<rwpi_data::model::process_map::Ancestry>,
    pub process_icons: Arc<rwpi_data::collectors::icon::ProcessIcons>,
    pub accounts: Arc<rwpi_data::collectors::process_control::Accounts>,
    worker: Worker,
    control: Arc<Mutex<Control>>,
    /// Where the privileged calls run.
    source: SourceHandle,
    cpu: Option<Part<AppsCpu>>,
    period: Option<Part<PeriodData>>,
    memory: Option<Part<Attribution>>,
    pub memory_period: Option<Arc<MemoryPeriod>>,
    network: Option<Part<AppsNetwork>>,
    pub ports: Option<Part<Result<Ports, String>>>,
    disk: Option<Part<AppsDisk>>,
    npu: Option<Part<AppsNpu>>,
    gpu: Option<Part<AppsGpu>>,
    gpu_memory: Option<Part<Vec<GpuAllocation>>>,
    energy: Option<Part<EnergyEstimate>>,
    apps_energy: Option<Part<AppsEnergy>>,
    pub power_period: Option<Part<PowerPeriod>>,
    /// Pass of the latest period reset; the period data before it is gone.
    period_reset: u64,
    /// The latest pass.
    seq: u64,
    _receive: Task<()>,
}

impl AppsData {
    pub fn new(host: Host, cx: &mut Context<Self>) -> Self {
        let mut options = Options::default();
        apply_settings(&mut options, cx.global::<Settings>());
        let (tx, rx) = channel::channel();
        let control = Arc::new(Mutex::new(Control {
            options,
            ..Default::default()
        }));
        let source = SourceHandle::new();
        let handle = source.clone();
        let worker = apps::spawn(control.clone(), tx, move || {
            Box::new(Source::start(host.client(), &handle))
        });
        // The period starts with the app: its first reading is taken now,
        // whatever is shown.
        worker.request(AppPart::Cpu as usize);
        cx.observe_global::<Settings>(|this, cx| {
            apply_settings(&mut this.control().options, cx.global::<Settings>());
        })
        .detach();
        let receive = cx.spawn(async move |this, cx| {
            while let Some(readings) = rx.recv().await {
                let updated = this.update(cx, |this, cx| {
                    for reading in readings {
                        this.receive(reading, cx);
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
            ancestry: Default::default(),
            process_icons: Default::default(),
            accounts: Default::default(),
            control,
            source,
            cpu: None,
            period: None,
            memory: None,
            memory_period: None,
            network: None,
            ports: None,
            disk: None,
            npu: None,
            gpu: None,
            gpu_memory: None,
            energy: None,
            apps_energy: None,
            power_period: None,
            period_reset: 0,
            seq: 0,
            _receive: receive,
        }
    }

    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn receive(&mut self, reading: Reading, cx: &mut Context<Self>) {
        self.ancestry = reading.ancestry;
        self.process_icons = reading.process_icons;
        self.accounts = reading.accounts;
        self.seq += 1;
        let (seq, taken) = (self.seq, reading.taken);
        if reading.reset {
            self.period = None;
            self.power_period = None;
            self.memory_period = None;
            self.period_reset = seq;
        }
        if let Some(cpu) = reading.cpu {
            self.cpu = Some(Part::new(cpu, taken, seq));
        }
        if let (Some(ports), Some(cpu)) = (reading.ports, &self.cpu) {
            let snapshot = ports.map(|sockets| Ports {
                sockets,
                cpu: cpu.value.clone(),
            });
            self.ports = Some(Part::new(snapshot, taken, seq));
        }
        if let (Some(files), Some(cpu)) = (reading.files, &self.cpu) {
            cx.emit(FileSample {
                activity: files,
                cpu: cpu.value.clone(),
                generation: reading.file_generation,
            });
        }
        if let Some(period) = reading.period {
            self.period = Some(Part::new(period, taken, seq));
        }
        if let Some(memory) = reading.memory {
            self.memory = Some(Part::new(memory, taken, seq));
            self.memory_period = reading.memory_period;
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
        if let Some(energy) = reading.energy {
            self.energy = Some(Part::new(energy, taken, seq));
        }
        if let Some(apps_energy) = reading.apps_energy {
            self.apps_energy = Some(Part::new(apps_energy, taken, seq));
        }
        if let Some(period) = reading.power_period {
            self.power_period = Some(Part::new(period, taken, seq));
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

    /// Where the privileged calls run: this process, or the RWPI service.
    pub fn origin(&self) -> Origin {
        self.source.origin()
    }

    /// The data is collected with administrator rights: by this process, or by
    /// the service.
    pub fn elevated(&self) -> bool {
        self.origin().elevated()
    }

    /// Has the next pass try the service again (it was just installed,
    /// started or stopped); a stopped service is not started.
    pub fn reconnect_service(&self) {
        self.source.reconnect();
        // A pass, soon, whatever is shown.
        self.worker.request(AppPart::Cpu as usize);
    }

    pub fn clear_files(&self) -> u64 {
        let mut control = self.control();
        control.file_generation += 1;
        control.file_generation
    }

    /// Starts the period afresh: the next CPU sample, at once, is its first
    /// reading, and the one after it gives the first figures.
    pub fn clear_period(&mut self) {
        self.control().reset_period = true;
        self.worker.request(AppPart::Cpu as usize);
        self.period = None;
        self.power_period = None;
        self.memory_period = None;
    }

    /// Has CPU samples describe the threads of `key`'s application from the next
    /// one on; returns whether that changed.
    pub fn inspect(&mut self, key: Option<&str>) -> bool {
        let mut control = self.control();
        let changed = control.options.inspect.as_deref() != key;
        if changed {
            control.options.inspect = key.map(str::to_string);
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

    /// Windows' latest energy estimate, from when it arrived.
    pub fn energy(&self) -> Option<&Part<EnergyEstimate>> {
        self.energy.as_ref()
    }

    /// Windows' latest energy estimate shared out between processes.
    pub fn apps_energy(&self) -> Option<&Part<AppsEnergy>> {
        self.apps_energy.as_ref()
    }

    /// The latest pass; parts from later passes than a consumer has seen are new.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn period_reset(&self) -> u64 {
        self.period_reset
    }
}
