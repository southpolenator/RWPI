//! Chart history kept by the RWPI service: the readings every chart is drawn
//! from (CPU loads, RAM usage, network, disk, GPU, NPU, Bluetooth and power),
//! for the last hour, so a UI that starts shows the time before it. Sampled at
//! the background speed the user picks (Settings › Service), one for mains
//! power and one for battery (by default every 5 s and every 15 s), or not at
//! all.
//!
//! The UI still samples its charts itself (a reading costs less than a
//! transfer); it takes the service's readings once, when it starts, for the
//! time before its own ([`History::merge_older`](crate::model::history::History::merge_older)).
//! Readings travel with their age: instants do not cross processes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::collectors::power::{PowerSource, PowerSourceWatch};
use crate::collectors::privileged::{Privileged, Trace};
use crate::model::bluetooth::BluetoothUsage;
use crate::model::cpu::CpuUsage;
use crate::model::disk::DiskUsage;
use crate::model::gpu::GpuUsage;
use crate::model::memory::MemoryUsage;
use crate::model::network::NetworkUsage;
use crate::model::npu::NpuUsage;
use crate::model::power::PowerUsage;
use crate::provider::channel;
use crate::provider::worker::{self, Demand, Pass, Schedule, Worker};

/// How much history it keeps: as much as the UI's charts keep.
pub const KEEP: Duration = Duration::from_secs(60 * 60);

/// How often the service samples the charts in the background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum BackgroundSpeed {
    /// Every second, as the UI's charts.
    High,
    /// Every 5 s.
    Normal,
    /// Every 15 s.
    Low,
    /// Not at all: no history.
    Off,
}

impl BackgroundSpeed {
    pub const ALL: [BackgroundSpeed; 4] = [Self::High, Self::Normal, Self::Low, Self::Off];

    pub fn interval(self) -> Option<Duration> {
        match self {
            Self::High => Some(Duration::from_secs(1)),
            Self::Normal => Some(Duration::from_secs(5)),
            Self::Low => Some(Duration::from_secs(15)),
            Self::Off => None,
        }
    }

    /// As recorded in the registry: the interval in seconds, 0 for off.
    fn seconds(self) -> u32 {
        self.interval().map_or(0, |i| i.as_secs() as u32)
    }

    fn from_seconds(seconds: u32) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.seconds() == seconds)
    }
}

/// The background speeds on mains power and on battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Background {
    pub plugged: BackgroundSpeed,
    pub battery: BackgroundSpeed,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            plugged: BackgroundSpeed::Normal,
            battery: BackgroundSpeed::Low,
        }
    }
}

/// Registry values (under the service's key) the speeds are kept in.
const PLUGGED_VALUE: &str = "BackgroundSeconds";
const BATTERY_VALUE: &str = "BackgroundSecondsOnBattery";

impl Background {
    /// Sampling at neither speed.
    pub const OFF: Background = Background {
        plugged: BackgroundSpeed::Off,
        battery: BackgroundSpeed::Off,
    };

    /// The speeds the user set, kept across restarts of the service; the
    /// defaults where never set.
    pub fn recorded() -> Self {
        use crate::collectors::service_control::setting;
        let default = Self::default();
        let speed = |name, default| {
            setting(name)
                .and_then(BackgroundSpeed::from_seconds)
                .unwrap_or(default)
        };
        Self {
            plugged: speed(PLUGGED_VALUE, default.plugged),
            battery: speed(BATTERY_VALUE, default.battery),
        }
    }

    /// Records the speeds; needs administrator rights (the service has them).
    pub fn record(self) -> anyhow::Result<()> {
        use crate::collectors::service_control::set_setting;
        set_setting(PLUGGED_VALUE, self.plugged.seconds())?;
        set_setting(BATTERY_VALUE, self.battery.seconds())
    }

    pub fn on(self, source: PowerSource) -> BackgroundSpeed {
        match source {
            PowerSource::Plugged => self.plugged,
            PowerSource::Battery => self.battery,
        }
    }
}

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
    pub power: Vec<Recorded<PowerUsage>>,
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
    power: Option<PowerUsage>,
}

/// When a reading was taken, and the sampling interval then.
type Stamp = (Instant, Duration);

/// Readings over the last [`KEEP`].
#[derive(Default)]
struct Kept {
    cpu: VecDeque<(Stamp, CpuUsage)>,
    memory: VecDeque<(Stamp, MemoryUsage)>,
    network: VecDeque<(Stamp, NetworkUsage)>,
    disk: VecDeque<(Stamp, DiskUsage)>,
    gpu: VecDeque<(Stamp, GpuUsage)>,
    npu: VecDeque<(Stamp, NpuUsage)>,
    bluetooth: VecDeque<(Stamp, BluetoothUsage)>,
    power: VecDeque<(Stamp, PowerUsage)>,
}

/// Adds `usage`, if any, and drops what is older than [`KEEP`] at `now`.
fn keep<T>(queue: &mut VecDeque<(Stamp, T)>, now: Instant, usage: Option<(Stamp, T)>) {
    queue.extend(usage);
    while queue
        .front()
        .is_some_and(|((taken, _), _)| now.saturating_duration_since(*taken) > KEEP)
    {
        queue.pop_front();
    }
}

/// What is kept, without readings older than [`KEEP`] at `now` (sampling
/// stopped a while ago, so none were dropped since).
fn recorded<T: Clone>(queue: &VecDeque<(Stamp, T)>, now: Instant) -> Vec<Recorded<T>> {
    queue
        .iter()
        .filter(|((at, _), _)| now.saturating_duration_since(*at) <= KEEP)
        .map(|((at, interval), usage)| Recorded {
            age: now.saturating_duration_since(*at),
            interval: *interval,
            usage: usage.clone(),
        })
        .collect()
}

impl Kept {
    fn add(&mut self, reading: Reading, interval: Duration) {
        let Some(at) = reading.taken else { return };
        let stamp = (at, interval);
        keep(&mut self.cpu, at, reading.cpu.map(|u| (stamp, u)));
        keep(&mut self.memory, at, reading.memory.map(|u| (stamp, u)));
        keep(&mut self.network, at, reading.network.map(|u| (stamp, u)));
        keep(&mut self.disk, at, reading.disk.map(|u| (stamp, u)));
        keep(&mut self.gpu, at, reading.gpu.map(|u| (stamp, u)));
        keep(&mut self.npu, at, reading.npu.map(|u| (stamp, u)));
        keep(
            &mut self.bluetooth,
            at,
            reading.bluetooth.map(|u| (stamp, u)),
        );
        keep(&mut self.power, at, reading.power.map(|u| (stamp, u)));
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
            power: recorded(&self.power, now),
        }
    }
}

/// The sampling worker and the demand that keeps it sampling.
struct Sampling {
    /// Ends the worker thread when dropped.
    _worker: Worker,
    demand: Demand,
}

struct State {
    background: Background,
    source: PowerSource,
    /// How often it samples now; `None`: not at all.
    interval: Option<Duration>,
    sampling: Option<Sampling>,
    /// The service's own subscription to Windows' energy estimates, kept
    /// while sampling, so a UI gets the latest estimate when it starts
    /// instead of waiting up to a minute for the next (the trace costs
    /// ~0.1 ms of CPU per second).
    energy: Option<Box<dyn Privileged + Send>>,
}

struct Inner {
    kept: Mutex<Kept>,
    state: Mutex<State>,
}

/// Samples the charts at the background speed and keeps their history.
pub struct HistoryKeeper {
    inner: Arc<Inner>,
    /// Switches the speed when the power source changes, unless both speeds
    /// are off.
    watch: Mutex<Option<PowerSourceWatch>>,
    /// Whether the speeds set are recorded in the registry (the installed
    /// service), so they last across restarts.
    record: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Default for HistoryKeeper {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryKeeper {
    /// A keeper that does not sample until [`set`](Self::set).
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                kept: Mutex::default(),
                state: Mutex::new(State {
                    background: Background::OFF,
                    source: crate::collectors::power::power_source(),
                    interval: None,
                    sampling: None,
                    energy: None,
                }),
            }),
            watch: Mutex::new(None),
            record: false,
        }
    }

    /// The service's keeper: sampling at the speeds recorded in the registry
    /// (the defaults if never set), and recording those set later; with
    /// `energy`, it keeps Windows' energy estimates coming while sampling.
    pub fn recorded(energy: Box<dyn Privileged + Send>) -> Self {
        let keeper = Self {
            record: true,
            ..Self::new()
        };
        lock(&keeper.inner.state).energy = Some(energy);
        let background = Background::recorded();
        match keeper.apply(background) {
            Ok(()) => tracing::info!("chart history: background speeds {background:?}"),
            Err(e) => tracing::warn!("chart history: cannot start: {e:#}"),
        }
        keeper
    }

    pub fn background(&self) -> Background {
        lock(&self.inner.state).background
    }

    /// How often it samples now (`None`: not at all).
    pub fn interval(&self) -> Option<Duration> {
        lock(&self.inner.state).interval
    }

    /// Samples at `background`'s speed for the current power source from now
    /// on; off at both speeds forgets the history. The service records the
    /// speeds.
    pub fn set(&self, background: Background) -> anyhow::Result<()> {
        if self.record {
            if let Err(e) = background.record() {
                tracing::warn!("cannot record the background speeds: {e:#}");
            }
        }
        self.apply(background)
    }

    fn apply(&self, background: Background) -> anyhow::Result<()> {
        {
            let mut state = lock(&self.inner.state);
            state.background = background;
            self.inner.apply(&mut state)?;
        }
        let mut watch = lock(&self.watch);
        if background == Background::OFF {
            *watch = None;
            *lock(&self.inner.kept) = Kept::default();
        } else if watch.is_none() {
            let inner: Weak<Inner> = Arc::downgrade(&self.inner);
            *watch = Some(PowerSourceWatch::start(move |source| {
                if let Some(inner) = inner.upgrade() {
                    inner.power_source_is(source);
                }
            })?);
        }
        Ok(())
    }

    /// The history, each reading's age counted from now.
    pub fn history(&self) -> ChartHistory {
        lock(&self.inner.kept).history(Instant::now())
    }
}

impl Inner {
    fn power_source_is(self: &Arc<Self>, source: PowerSource) {
        let mut state = lock(&self.state);
        if state.source == source {
            return;
        }
        state.source = source;
        match self.apply(&mut state) {
            Ok(()) => tracing::info!(
                "chart history: on {source:?}, sampling every {:?}",
                state.interval
            ),
            Err(e) => tracing::warn!("chart history: cannot change speed: {e:#}"),
        }
    }

    /// Starts, stops or re-times sampling for the speed that applies now.
    /// Stopped, the history stays (its readings age out of it).
    fn apply(self: &Arc<Self>, state: &mut State) -> anyhow::Result<()> {
        let interval = state.background.on(state.source).interval();
        state.interval = interval;
        if let Some(energy) = &mut state.energy {
            if let Err(e) = energy.set_trace(Trace::Energy, interval.is_some()) {
                tracing::warn!("chart history: energy estimates: {e:#}");
            }
        }
        let Some(interval) = interval else {
            state.sampling = None;
            return Ok(());
        };
        if let Some(sampling) = &state.sampling {
            sampling.demand.set_schedule(Schedule::Every(interval));
            return Ok(());
        }
        let (tx, rx) = channel::channel();
        let worker = worker::spawn("chart-history", 1, collectors, collect, |_| {}, tx);
        let demand = worker.demand(0, Schedule::Every(interval));
        let inner = Arc::downgrade(self);
        // Ends when the worker does (it drops the sender).
        std::thread::Builder::new()
            .name("chart-history-keep".into())
            .spawn(move || {
                while let Some(readings) = rx.recv_blocking() {
                    let Some(inner) = inner.upgrade() else { return };
                    let interval = lock(&inner.state).interval.unwrap_or(interval);
                    let mut kept = lock(&inner.kept);
                    for reading in readings {
                        kept.add(reading, interval);
                    }
                }
            })?;
        state.sampling = Some(Sampling {
            _worker: worker,
            demand,
        });
        Ok(())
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
    use crate::collectors::energy::{self, PowerCollector};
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
        power: Option<PowerCollector>,
    }

    fn started<T>(name: &str, made: anyhow::Result<T>) -> Option<T> {
        made.inspect_err(|e| tracing::warn!("chart history: no {name}: {e:#}"))
            .ok()
    }

    pub(super) fn collectors() -> anyhow::Result<Collectors> {
        let gpus = crate::collectors::gpu::adapters();
        let npus = crate::collectors::npu::adapters();
        let radios = !crate::collectors::bluetooth::radios().is_empty();
        let power = energy::meters_present() || !energy::batteries().is_empty();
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
            power: power
                .then(|| started("power", PowerCollector::new()))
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
            // Allocation traces exceed the idle CPU budget. Only the UI
            // requests them, separately from these regular GPU counters.
            gpu: read("GPU", c.gpu.as_mut().map(GpuCollector::usage)),
            npu: read("NPU", c.npu.as_mut().map(NpuCollector::usage)),
            bluetooth: read(
                "Bluetooth",
                c.bluetooth.as_mut().map(BluetoothCollector::usage),
            ),
            power: read("power", c.power.as_mut().map(PowerCollector::usage)),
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
        for (s, interval) in [(0, 1), (10, 5), (KEEP.as_secs() + 5, 15)] {
            let reading = Reading {
                taken: Some(at(s)),
                cpu: Some(CpuUsage::default()),
                ..Reading::default()
            };
            kept.add(reading, Duration::from_secs(interval));
        }
        // 0 is more than an hour before the newest; 10 is not.
        let history = kept.history(at(KEEP.as_secs() + 6));
        let ages: Vec<u64> = history.cpu.iter().map(|r| r.age.as_secs()).collect();
        assert_eq!(ages, [KEEP.as_secs() - 4, 1]);
        let intervals: Vec<u64> = history.cpu.iter().map(|r| r.interval.as_secs()).collect();
        assert_eq!(intervals, [5, 15], "each with the interval it was taken at");
        assert!(history.memory.is_empty(), "no RAM readings were taken");
        // Sampling stopped: what grew older than the span is not sent.
        let later = kept.history(at(2 * KEEP.as_secs() + 6));
        assert!(later.cpu.is_empty());
    }

    #[test]
    fn speeds_survive_the_registry_encoding() {
        for speed in BackgroundSpeed::ALL {
            assert_eq!(BackgroundSpeed::from_seconds(speed.seconds()), Some(speed));
        }
        assert_eq!(BackgroundSpeed::from_seconds(7), None);
        let background = Background::default();
        assert_eq!(background.on(PowerSource::Plugged), BackgroundSpeed::Normal);
        assert_eq!(background.on(PowerSource::Battery), BackgroundSpeed::Low);
    }

    #[cfg(windows)]
    #[test]
    fn samples_at_the_speed_for_the_power_source_and_forgets_when_off() {
        let keeper = HistoryKeeper::new();
        let high = Background {
            plugged: BackgroundSpeed::High,
            battery: BackgroundSpeed::High,
        };
        keeper.set(high).expect("on");
        assert_eq!(keeper.interval(), Some(Duration::from_secs(1)));
        let deadline = Instant::now() + Duration::from_secs(10);
        while keeper.history().cpu.len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
        let history = keeper.history();
        assert!(history.cpu.len() >= 2, "sampled every second");
        assert!(!history.memory.is_empty() && !history.network.is_empty());

        // Off for the current source only: sampling stops, the history stays.
        let source = crate::collectors::power::power_source();
        let off_now = match source {
            PowerSource::Plugged => Background {
                plugged: BackgroundSpeed::Off,
                ..high
            },
            PowerSource::Battery => Background {
                battery: BackgroundSpeed::Off,
                ..high
            },
        };
        keeper.set(off_now).expect("off for this source");
        assert_eq!(keeper.interval(), None);
        // A pass under way when it stopped may still arrive.
        std::thread::sleep(Duration::from_millis(500));
        let kept = keeper.history().cpu.len();
        std::thread::sleep(Duration::from_millis(2500));
        assert_eq!(keeper.history().cpu.len(), kept, "not sampling");

        keeper.set(Background::OFF).expect("off");
        assert!(keeper.history().cpu.is_empty(), "forgotten");
    }
}
