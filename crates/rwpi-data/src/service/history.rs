//! Chart history kept by the RWPI service, when the user switches it on
//! (Settings › Service): the readings every chart is drawn from (CPU loads,
//! RAM usage, network, disk, GPU, NPU and Bluetooth), sampled every second
//! for the last hour, so a UI that starts shows the time before it.
//!
//! The UI still samples its charts itself (a reading costs less than a
//! transfer); it takes the service's readings once, when it starts, for the
//! time before its own ([`History::merge_older`](crate::model::history::History::merge_older)).
//! Readings travel with their age: instants do not cross processes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::model::bluetooth::BluetoothUsage;
use crate::model::cpu::CpuUsage;
use crate::model::disk::DiskUsage;
use crate::model::gpu::GpuUsage;
use crate::model::memory::MemoryUsage;
use crate::model::network::NetworkUsage;
use crate::model::npu::NpuUsage;
use crate::provider::channel;
use crate::provider::worker::{self, Demand, Pass, Schedule, Worker};

/// How often the service samples the charts: the UI's normal speed.
pub const INTERVAL: Duration = Duration::from_secs(1);
/// How much history it keeps: as much as the UI's charts keep.
pub const KEEP: Duration = Duration::from_secs(60 * 60);

/// One reading: how long before it was sent it was taken, the sampling
/// interval then, and what the chart is drawn from.
#[derive(Debug, Clone, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Recorded<T> {
    pub age: Duration,
    pub interval: Duration,
    pub usage: T,
}

/// Every chart's readings, oldest first.
#[derive(Debug, Clone, Default, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct ChartHistory {
    pub cpu: Vec<Recorded<CpuUsage>>,
    pub memory: Vec<Recorded<MemoryUsage>>,
    pub network: Vec<Recorded<NetworkUsage>>,
    pub disk: Vec<Recorded<DiskUsage>>,
    pub gpu: Vec<Recorded<GpuUsage>>,
    pub npu: Vec<Recorded<NpuUsage>>,
    pub bluetooth: Vec<Recorded<BluetoothUsage>>,
}

/// One pass of the charts' collectors; a source that failed is missing.
#[derive(Default)]
struct Reading {
    taken: Option<Instant>,
    cpu: Option<CpuUsage>,
    memory: Option<MemoryUsage>,
    network: Option<NetworkUsage>,
    disk: Option<DiskUsage>,
    gpu: Option<GpuUsage>,
    npu: Option<NpuUsage>,
    bluetooth: Option<BluetoothUsage>,
}

/// Readings over the last [`KEEP`], with when they were taken.
#[derive(Default)]
struct Kept {
    cpu: VecDeque<(Instant, CpuUsage)>,
    memory: VecDeque<(Instant, MemoryUsage)>,
    network: VecDeque<(Instant, NetworkUsage)>,
    disk: VecDeque<(Instant, DiskUsage)>,
    gpu: VecDeque<(Instant, GpuUsage)>,
    npu: VecDeque<(Instant, NpuUsage)>,
    bluetooth: VecDeque<(Instant, BluetoothUsage)>,
}

fn keep<T>(queue: &mut VecDeque<(Instant, T)>, at: Instant, usage: Option<T>) {
    if let Some(usage) = usage {
        queue.push_back((at, usage));
    }
    while queue
        .front()
        .is_some_and(|(taken, _)| at.saturating_duration_since(*taken) > KEEP)
    {
        queue.pop_front();
    }
}

fn recorded<T: Clone>(queue: &VecDeque<(Instant, T)>, now: Instant) -> Vec<Recorded<T>> {
    queue
        .iter()
        .map(|(at, usage)| Recorded {
            age: now.saturating_duration_since(*at),
            interval: INTERVAL,
            usage: usage.clone(),
        })
        .collect()
}

impl Kept {
    fn add(&mut self, reading: Reading) {
        let Some(at) = reading.taken else { return };
        keep(&mut self.cpu, at, reading.cpu);
        keep(&mut self.memory, at, reading.memory);
        keep(&mut self.network, at, reading.network);
        keep(&mut self.disk, at, reading.disk);
        keep(&mut self.gpu, at, reading.gpu);
        keep(&mut self.npu, at, reading.npu);
        keep(&mut self.bluetooth, at, reading.bluetooth);
    }

    fn history(&self, now: Instant) -> ChartHistory {
        ChartHistory {
            cpu: recorded(&self.cpu, now),
            memory: recorded(&self.memory, now),
            network: recorded(&self.network, now),
            disk: recorded(&self.disk, now),
            gpu: recorded(&self.gpu, now),
            npu: recorded(&self.npu, now),
            bluetooth: recorded(&self.bluetooth, now),
        }
    }
}

/// Samples the charts while switched on and keeps their history.
#[derive(Default)]
pub struct HistoryKeeper {
    kept: Arc<Mutex<Kept>>,
    /// The worker and the demand that keeps it sampling, while on.
    running: Mutex<Option<(Worker, Demand)>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HistoryKeeper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn on(&self) -> bool {
        lock(&self.running).is_some()
    }

    /// Starts or stops sampling; stopping forgets the history.
    pub fn set(&self, on: bool) -> anyhow::Result<()> {
        let mut running = lock(&self.running);
        if on == running.is_some() {
            return Ok(());
        }
        if !on {
            *running = None;
            *lock(&self.kept) = Kept::default();
            return Ok(());
        }
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("chart-history", 1, collectors, collect, |_| {}, tx);
        let demand = worker.demand(0, Schedule::Every(INTERVAL));
        let kept = self.kept.clone();
        // Ends when the worker does (it drops the sender).
        std::thread::Builder::new()
            .name("chart-history-keep".into())
            .spawn(move || {
                while let Some(readings) = rx.recv_blocking() {
                    let mut kept = lock(&kept);
                    for reading in readings {
                        kept.add(reading);
                    }
                }
            })?;
        *running = Some((worker, demand));
        Ok(())
    }

    /// The history, each reading's age counted from now.
    pub fn history(&self) -> ChartHistory {
        lock(&self.kept).history(Instant::now())
    }
}

#[cfg(windows)]
use self::imp::{collect, collectors};

#[cfg(windows)]
mod imp {
    use std::time::Instant;

    use super::{Pass, Reading};
    use crate::collectors::bluetooth::BluetoothCollector;
    use crate::collectors::cpu::CpuCollector;
    use crate::collectors::disk::DiskCollector;
    use crate::collectors::gpu::GpuCollector;
    use crate::collectors::memory::MemoryCollector;
    use crate::collectors::network::NetworkCollector;
    use crate::collectors::npu::NpuCollector;

    /// The charts' collectors; optional hardware only where the machine has it,
    /// and a collector that cannot start is left out.
    pub(super) struct Collectors {
        cpu: Option<CpuCollector>,
        memory: Option<MemoryCollector>,
        network: Option<NetworkCollector>,
        disk: Option<DiskCollector>,
        gpu: Option<GpuCollector>,
        npu: Option<NpuCollector>,
        bluetooth: Option<BluetoothCollector>,
    }

    fn started<T>(name: &str, made: anyhow::Result<T>) -> Option<T> {
        made.inspect_err(|e| tracing::warn!("chart history: no {name}: {e:#}"))
            .ok()
    }

    pub(super) fn collectors() -> anyhow::Result<Collectors> {
        let gpus = crate::collectors::gpu::adapters();
        let npus = crate::collectors::npu::adapters();
        let radios = !crate::collectors::bluetooth::radios().is_empty();
        Ok(Collectors {
            cpu: started("CPU", CpuCollector::new()),
            memory: started("RAM", MemoryCollector::new()),
            network: started("network", NetworkCollector::new()),
            disk: started("disk", DiskCollector::new()),
            gpu: (!gpus.is_empty()).then(|| GpuCollector::new(gpus)),
            npu: (!npus.is_empty()).then(|| NpuCollector::new(npus)),
            bluetooth: radios
                .then(|| started("Bluetooth", BluetoothCollector::new()))
                .flatten(),
        })
    }

    fn read<T>(name: &str, reading: Option<anyhow::Result<T>>) -> Option<T> {
        reading?
            .inspect_err(|e| tracing::debug!("chart history: {name}: {e:#}"))
            .ok()
    }

    pub(super) fn collect(c: &mut Collectors, _pass: &mut Pass) -> anyhow::Result<Reading> {
        Ok(Reading {
            cpu: read("CPU", c.cpu.as_mut().map(CpuCollector::usage)),
            memory: read("RAM", c.memory.as_mut().map(MemoryCollector::usage)),
            network: read("network", c.network.as_mut().map(NetworkCollector::usage)),
            disk: read("disk", c.disk.as_mut().map(DiskCollector::usage)),
            gpu: read("GPU", c.gpu.as_mut().map(GpuCollector::usage)),
            npu: read("NPU", c.npu.as_mut().map(NpuCollector::usage)),
            bluetooth: read(
                "Bluetooth",
                c.bluetooth.as_mut().map(BluetoothCollector::usage),
            ),
            taken: Some(Instant::now()),
        })
    }
}

#[cfg(not(windows))]
fn collectors() -> anyhow::Result<()> {
    anyhow::bail!("not supported on this platform")
}

#[cfg(not(windows))]
fn collect(_c: &mut (), _pass: &mut Pass) -> anyhow::Result<Reading> {
    Ok(Reading::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_older_than_the_span_are_dropped_and_sent_with_their_age() {
        let start = Instant::now();
        let mut kept = Kept::default();
        let at = |s: u64| start + Duration::from_secs(s);
        for s in [0, 10, KEEP.as_secs() + 5] {
            kept.add(Reading {
                taken: Some(at(s)),
                cpu: Some(CpuUsage::default()),
                ..Reading::default()
            });
        }
        // 0 is more than an hour before the newest; 10 is not.
        let history = kept.history(at(KEEP.as_secs() + 6));
        let ages: Vec<u64> = history.cpu.iter().map(|r| r.age.as_secs()).collect();
        assert_eq!(ages, [KEEP.as_secs() - 4, 1]);
        assert!(history.memory.is_empty(), "no RAM readings were taken");
    }

    #[cfg(windows)]
    #[test]
    fn samples_while_on_and_forgets_when_off() {
        let keeper = HistoryKeeper::new();
        keeper.set(true).expect("on");
        let deadline = Instant::now() + Duration::from_secs(10);
        while keeper.history().cpu.len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
        let history = keeper.history();
        assert!(history.cpu.len() >= 2, "sampled every second");
        assert!(!history.memory.is_empty() && !history.network.is_empty());
        keeper.set(false).expect("off");
        assert!(!keeper.on());
        assert!(keeper.history().cpu.is_empty(), "forgotten");
    }
}
