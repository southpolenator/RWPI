//! Chart history kept by the RWPI service: the readings every chart is drawn
//! from (CPU loads, RAM usage, network, disk, GPU, NPU, Bluetooth and power),
//! for the last hour, so a UI that starts shows the time before it. Sampled at
//! the background speed the user picks (Settings › Refresh), one for mains
//! power and one for battery (by default every 5 s and every 15 s), or not at
//! all. Optional process counters have their own retention window. A client
//! requests only the aggregate for the instances in a visible detail panel.
//!
//! The UI still samples its charts itself (a reading costs less than a
//! transfer); it takes the service's readings once, when it starts, for the
//! time before its own ([`History::merge_older`](crate::model::history::History::merge_older)).
//! Readings travel with their age: instants do not cross processes.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use crate::collectors::power::{PowerSource, PowerSourceWatch};
use crate::collectors::privileged::{Host, Privileged, Trace};
use crate::collectors::process_history::{processors, ProcessHistoryCollector};
use crate::model::bluetooth::BluetoothUsage;
use crate::model::cpu::CpuUsage;
use crate::model::disk::DiskUsage;
use crate::model::gpu::GpuUsage;
use crate::model::memory::MemoryUsage;
use crate::model::network::NetworkUsage;
use crate::model::npu::NpuUsage;
use crate::model::power::PowerUsage;
use crate::model::process_history::{Frame, Point, Runs, Usage, Window};
use crate::model::process_map::ProcessId;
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
    pub processes: bool,
    pub process_window: Window,
    pub process_plugged: BackgroundSpeed,
    pub process_battery: BackgroundSpeed,
    pub plugged: BackgroundSpeed,
    pub battery: BackgroundSpeed,
}

impl Default for Background {
    fn default() -> Self {
        Self {
            plugged: BackgroundSpeed::Normal,
            battery: BackgroundSpeed::Low,
            ..Self::OFF
        }
    }
}

/// Registry values (under the service's key) the speeds are kept in.
const PLUGGED_VALUE: &str = "BackgroundSeconds";
const BATTERY_VALUE: &str = "BackgroundSecondsOnBattery";
const PROCESS_PLUGGED: &str = "ProcessIntervalSeconds";
const PROCESS_BATTERY: &str = "ProcessIntervalSecondsOnBattery";
const PROCESS_WINDOW: &str = "ProcessHistoryWindow";
const PROCESSES_VALUE: &str = "ProcessHistorySeconds";

impl Background {
    /// Sampling at neither speed.
    pub const OFF: Background = Background {
        processes: false,
        process_window: Window::Fifteen,
        process_plugged: BackgroundSpeed::High,
        process_battery: BackgroundSpeed::Normal,
        plugged: BackgroundSpeed::Off,
        battery: BackgroundSpeed::Off,
    };

    fn window(seconds: u32) -> Option<Window> {
        [Window::Five, Window::Fifteen, Window::Thirty, Window::Hour]
            .into_iter()
            .find(|w| w.span().as_secs() == u64::from(seconds))
    }

    /// Fixed arguments for the elevated service helper. All durations are seconds.
    pub fn command_args(self) -> [String; 6] {
        [
            self.plugged.seconds().to_string(),
            self.battery.seconds().to_string(),
            u8::from(self.processes).to_string(),
            self.process_window.span().as_secs().to_string(),
            self.process_plugged.seconds().to_string(),
            self.process_battery.seconds().to_string(),
        ]
    }

    pub fn from_command_args(args: &[String]) -> anyhow::Result<Self> {
        let [plugged, battery, processes, window, process_plugged, process_battery] = args else {
            anyhow::bail!("background requires six arguments");
        };
        let speed = |s: &str| {
            BackgroundSpeed::from_seconds(s.parse()?)
                .ok_or_else(|| anyhow::anyhow!("invalid recording interval"))
        };
        let process_plugged = speed(process_plugged)?;
        anyhow::ensure!(
            process_plugged != BackgroundSpeed::Off,
            "invalid plugged-in history interval"
        );
        Ok(Self {
            plugged: speed(plugged)?,
            battery: speed(battery)?,
            processes: match processes.as_str() {
                "0" => false,
                "1" => true,
                _ => anyhow::bail!("invalid process history switch"),
            },
            process_window: Self::window(window.parse()?)
                .ok_or_else(|| anyhow::anyhow!("invalid process history window"))?,
            process_plugged,
            process_battery: speed(process_battery)?,
        })
    }

    fn process_interval(self, source: PowerSource) -> Option<Duration> {
        if !self.processes {
            return None;
        }
        match source {
            PowerSource::Plugged => self.process_plugged,
            PowerSource::Battery => self.process_battery,
        }
        .interval()
    }

    pub fn stopped(self) -> bool {
        self.charts_stopped() && !self.processes
    }

    pub fn charts_stopped(self) -> bool {
        self.plugged == BackgroundSpeed::Off && self.battery == BackgroundSpeed::Off
    }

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
        let enabled = setting(PROCESSES_VALUE).and_then(Self::window);
        Self {
            processes: enabled.is_some(),
            process_window: enabled
                .or_else(|| setting(PROCESS_WINDOW).and_then(Self::window))
                .unwrap_or(default.process_window),
            process_plugged: match speed(PROCESS_PLUGGED, default.process_plugged) {
                BackgroundSpeed::Off => default.process_plugged,
                speed => speed,
            },
            process_battery: speed(PROCESS_BATTERY, default.process_battery),
            plugged: speed(PLUGGED_VALUE, default.plugged),
            battery: speed(BATTERY_VALUE, default.battery),
        }
    }

    /// Records the speeds; needs administrator rights (the service has them).
    pub fn record(self) -> anyhow::Result<()> {
        use crate::collectors::service_control::set_setting;
        set_setting(PLUGGED_VALUE, self.plugged.seconds())?;
        set_setting(BATTERY_VALUE, self.battery.seconds())?;
        let seconds = self.process_window.span().as_secs() as u32;
        set_setting(PROCESS_PLUGGED, self.process_plugged.seconds())?;
        set_setting(PROCESS_BATTERY, self.process_battery.seconds())?;
        set_setting(PROCESS_WINDOW, seconds)?;
        set_setting(PROCESSES_VALUE, if self.processes { seconds } else { 0 })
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
    processes: ProcessHistory,
    cpu: VecDeque<(Stamp, CpuUsage)>,
    memory: VecDeque<(Stamp, MemoryUsage)>,
    network: VecDeque<(Stamp, NetworkUsage)>,
    disk: VecDeque<(Stamp, DiskUsage)>,
    gpu: VecDeque<(Stamp, GpuUsage)>,
    npu: VecDeque<(Stamp, NpuUsage)>,
    bluetooth: VecDeque<(Stamp, BluetoothUsage)>,
    power: VecDeque<(Stamp, PowerUsage)>,
}

/// Bound memory independently of the process count. On a busy machine
/// discard whole old readings, keeping every process aligned.
#[derive(Default)]
pub struct ProcessHistory {
    frames: VecDeque<Arc<Frame>>,
    active: Arc<Runs>,
    bytes: usize,
}

impl ProcessHistory {
    /// Returns the earliest point affected, including corrections to earlier
    /// intervals. Frames in a concurrent service response stay immutable.
    pub fn push(&mut self, mut frame: Frame, window: Window) -> Instant {
        let at = frame.at;
        if let Some(active) = frame.active.take() {
            self.active = active;
        }
        let exits = std::mem::take(&mut frame.exits);
        self.bytes += frame.bytes();
        self.frames.push_back(Arc::new(frame));
        let mut changed = at;
        let mut additions = std::collections::BTreeMap::<usize, Vec<_>>::new();
        for (end, row) in exits {
            let i = if end == 0 {
                self.frames.len() - 1
            } else {
                // Search from the newest end. Most exits arrive on time.
                self.frames
                    .iter()
                    .rposition(|f| f.stamp < end)
                    .map_or(0, |i| (i + 1).min(self.frames.len() - 1))
            };
            // A handle can give us the final counters before ETW delivers
            // both the start and stop. Never charge that lifetime twice.
            if self.frames[i]
                .rows
                .binary_search_by_key(&row.id(), |r| r.id())
                .is_ok()
            {
                continue;
            }
            let target = &self.frames[i];
            if target.elapsed.is_some() && (i != 0 || end == 0 || end >= target.stamp) {
                additions.entry(i).or_default().push(row);
            }
        }
        for (i, extra) in additions {
            let target = Arc::make_mut(&mut self.frames[i]);
            self.bytes -= target.bytes();
            let mut rows = std::mem::take(&mut target.rows).into_vec();
            rows.extend(extra);
            rows.sort_unstable_by_key(|r| r.id());
            target.rows = rows.into_boxed_slice();
            self.bytes += target.bytes();
            changed = changed.min(target.at);
        }
        self.trim(at, window);
        changed
    }

    pub fn trim(&mut self, now: Instant, window: Window) {
        while self.frames.front().is_some_and(|f| {
            self.bytes > 128 * 1024 * 1024 || now.saturating_duration_since(f.at) > window.span()
        }) {
            if let Some(frame) = self.frames.pop_front() {
                self.bytes -= frame.bytes();
            }
        }
    }

    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn snapshot(&self, now: Instant, window: Window) -> Vec<Arc<Frame>> {
        self.frames
            .iter()
            .filter(|f| now.saturating_duration_since(f.at) <= window.span())
            .cloned()
            .collect()
    }

    /// Refresh only the tail of an already open panel.
    pub fn points(
        &self,
        ids: &[ProcessId],
        application: bool,
        since: Option<Instant>,
    ) -> Vec<Point> {
        let target = self.frames.back().and_then(|f| f.target(ids, application));
        let start = since.map_or(0, |at| self.frames.partition_point(|f| f.at < at));
        let count = processors();
        self.frames
            .range(start..)
            .map(|f| f.point(target, count))
            .collect()
    }
}

fn series(
    frames: &[Arc<Frame>],
    ids: &[ProcessId],
    application: bool,
    now: Instant,
) -> Vec<Recorded<Usage>> {
    let count = processors();
    let target = frames.last().and_then(|f| f.target(ids, application));
    frames
        .iter()
        .filter_map(|f| {
            Some(Recorded {
                age: now.saturating_duration_since(f.at),
                interval: f.interval,
                usage: f.point(target, count).usage?,
            })
        })
        .collect()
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
    process_sampling: Option<(Arc<()>, Sampling)>,
    /// The service's own subscription to Windows' energy estimates, kept
    /// while sampling, so a UI gets the latest estimate when it starts
    /// instead of waiting up to a minute for the next (the trace costs
    /// ~0.1 ms of CPU per second).
    energy: Option<Box<dyn Privileged + Send>>,
}

struct Inner {
    host: Host,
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
        Self::with_host(Host::new())
    }

    fn with_host(host: Host) -> Self {
        Self {
            inner: Arc::new(Inner {
                host,
                kept: Mutex::default(),
                state: Mutex::new(State {
                    background: Background::OFF,
                    source: crate::collectors::power::power_source(),
                    interval: None,
                    sampling: None,
                    process_sampling: None,
                    energy: None,
                }),
            }),
            watch: Mutex::new(None),
            record: false,
        }
    }

    /// The service's keeper: sampling at the speeds recorded in the registry
    /// (the defaults if never set), and recording those set later; with
    /// the same host as other clients, it keeps Windows' energy estimates coming while sampling.
    pub fn recorded(host: &Host) -> Self {
        let keeper = Self {
            record: true,
            ..Self::with_host(host.clone())
        };
        lock(&keeper.inner.state).energy = Some(Box::new(host.client()));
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
        anyhow::ensure!(
            background.process_plugged != BackgroundSpeed::Off,
            "invalid plugged-in history interval"
        );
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
            let mut kept = lock(&self.inner.kept);
            if background.charts_stopped() {
                *kept = Kept {
                    processes: std::mem::take(&mut kept.processes),
                    ..Kept::default()
                };
            }
            if background.processes {
                kept.processes
                    .trim(Instant::now(), background.process_window);
            } else {
                kept.processes = ProcessHistory::default();
            }
        }
        let mut watch = lock(&self.watch);
        if background.stopped() {
            *watch = None;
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

    pub fn process_history(
        &self,
        ids: &[ProcessId],
        application: Option<&str>,
        window: Window,
    ) -> Vec<Recorded<Usage>> {
        let now = Instant::now();
        let frames = {
            let state = lock(&self.inner.state);
            let limit = state.background.process_window;
            if !state.background.processes {
                return Vec::new();
            };
            let span = if limit.span() < window.span() {
                limit
            } else {
                window
            };
            let kept = lock(&self.inner.kept);
            let history = &kept.processes;
            // Session 0 may group a desktop application differently. Require
            // both the desktop key and a surviving instance to match.
            if let Some(key) = application {
                let Some(run) = history.active.keys.get(key) else {
                    return Vec::new();
                };
                if !ids
                    .iter()
                    .any(|id| history.active.members.get(id) == Some(run))
                {
                    return Vec::new();
                }
            }
            history.snapshot(now, span)
        };
        series(&frames, ids, application.is_some(), now)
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

    fn apply_processes(self: &Arc<Self>, state: &mut State) -> anyhow::Result<()> {
        let Some(interval) = state.background.process_interval(state.source) else {
            state.process_sampling = None;
            return Ok(());
        };
        if let Some((_, sampling)) = &state.process_sampling {
            sampling.demand.set_schedule(Schedule::Every(interval));
            return Ok(());
        }
        // A worker finishing after disable/re-enable must not put old samples
        // back. Its client owns both the handles and the trace subscription.
        let session = Arc::new(());
        let active = Arc::downgrade(&session);
        let settings = Arc::downgrade(self);
        let host = self.host.clone();
        let active_runs = lock(&self.kept).processes.active.clone();
        let (tx, rx) = channel::channel();
        let worker = worker::spawn(
            "process-history",
            1,
            move || {
                let mut collector = ProcessHistoryCollector::new(Box::new(host.client()));
                collector.resume(active_runs);
                Ok(collector)
            },
            move |collector, _| {
                let speed = settings
                    .upgrade()
                    .and_then(|inner| {
                        let state = lock(&inner.state);
                        state.background.process_interval(state.source)
                    })
                    .unwrap_or(interval);
                collector.sample(speed)
            },
            |_| {},
            tx,
        );
        let demand = worker.demand(0, Schedule::Every(interval));
        let inner = Arc::downgrade(self);
        std::thread::Builder::new()
            .name("process-history-keep".into())
            .spawn(move || {
                while let Some(frames) = rx.recv_blocking() {
                    let Some(inner) = inner.upgrade() else { return };
                    let state = lock(&inner.state);
                    if active.upgrade().is_none() {
                        return;
                    }
                    let mut kept = lock(&inner.kept);
                    for frame in frames {
                        kept.processes.push(frame, state.background.process_window);
                    }
                }
            })?;
        state.process_sampling = Some((
            session,
            Sampling {
                _worker: worker,
                demand,
            },
        ));
        Ok(())
    }

    /// Starts, stops or re-times sampling for the speed that applies now.
    /// Stopped, the history stays (its readings age out of it).
    fn apply(self: &Arc<Self>, state: &mut State) -> anyhow::Result<()> {
        self.apply_processes(state)?;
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
                    let state = lock(&inner.state);
                    let Some(interval) = state.interval else {
                        continue;
                    };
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
    fn recording_helper_accepts_only_valid_settings() {
        let custom = Background {
            processes: true,
            process_window: Window::Thirty,
            process_plugged: BackgroundSpeed::Low,
            process_battery: BackgroundSpeed::Off,
            plugged: BackgroundSpeed::High,
            battery: BackgroundSpeed::Normal,
        };
        for settings in [Background::default(), Background::OFF, custom] {
            assert_eq!(
                Background::from_command_args(&settings.command_args()).unwrap(),
                settings
            );
        }
        assert!(Background::from_command_args(&[]).is_err());
        for (index, invalid) in ["2", "-1", "2", "60", "0", "30"].into_iter().enumerate() {
            let mut args = custom.command_args();
            args[index] = invalid.into();
            assert!(Background::from_command_args(&args).is_err());
        }
    }

    #[test]
    fn late_exits_correct_only_their_interval_and_leave_memory_sampled() {
        use crate::model::process_history::{Counters, ESTIMATED_EXIT};
        assert_eq!(size_of::<Counters>(), 48);
        let start = Instant::now();
        let parent = Counters {
            pid: 11,
            created: 1,
            run: 20,
            private: 200,
            cpu_ticks: 100_000,
            read: 4,
            write: 8,
        };
        let worker = Counters {
            pid: 12,
            created: 2,
            private: 400,
            ..parent
        };
        let mut kept = ProcessHistory::default();
        let frame = |s: u64, rows: Vec<Counters>| Frame {
            at: start + Duration::from_secs(s),
            active: None,
            stamp: s * 10,
            interval: Duration::from_secs(1),
            activity: Default::default(),
            disk_elapsed: (s != 0).then_some(Duration::from_secs(1)),
            elapsed: (s != 0).then_some(Duration::from_secs(1)),
            rows: rows.into_boxed_slice(),
            exits: vec![],
        };
        kept.push(frame(0, vec![parent, worker]), Window::Five);
        let mut traffic = frame(1, vec![parent]);
        traffic.activity.network_elapsed = Some(Duration::from_millis(500));
        traffic.activity.network = Box::new([(parent.pid, [50, 0]), (worker.pid, [100, 200])]);
        traffic.activity.gpu_memory = Some(Box::new([(worker.pid, [12, 24])]));
        kept.push(traffic, Window::Five);
        let before = kept.snapshot(frame(1, vec![]).at, Window::Five);
        let mut late = frame(
            2,
            vec![
                parent,
                Counters {
                    run: 25,
                    created: 16,
                    ..worker
                },
            ],
        );
        late.exits.push((
            7,
            Counters {
                private: ESTIMATED_EXIT,
                ..worker
            },
        ));
        assert_eq!(
            kept.push(late, Window::Five),
            start + Duration::from_secs(1)
        );
        let ids = [parent.id()];
        let points = kept.points(&ids, true, None);
        let first = points[0].usage.unwrap();
        assert_eq!(first.private, 600);
        assert!(first.rates.is_none());
        let second = points[1].usage.unwrap();
        assert_eq!(second.private, 200);
        let rates = second.rates.unwrap();
        assert!(rates.estimated);
        assert_eq!(rates.network, Some([300., 400.]));
        assert_eq!(second.gpu_memory, Some([0, 0]));
        assert_eq!(
            series(&before, &ids, true, start)[1]
                .usage
                .rates
                .unwrap()
                .network,
            Some([100., 0.])
        );
        assert_eq!(
            kept.points(&ids, false, None)[1]
                .usage
                .unwrap()
                .rates
                .unwrap()
                .network,
            Some([100., 0.])
        );
        assert_eq!(points[2].usage.unwrap().rates.unwrap().network, None);
        assert_eq!(rates.disk, Some([8., 16.]));
        assert_eq!(rates.cpu, Some(2. / f64::from(processors())));
        assert_eq!(points[2].usage.unwrap().rates.unwrap().disk, Some([4., 8.]));
        assert_eq!(
            kept.points(&ids, false, None)[1]
                .usage
                .unwrap()
                .rates
                .unwrap()
                .disk,
            Some([4., 8.])
        );
        assert_eq!(
            series(&before, &ids, true, start)[1]
                .usage
                .rates
                .unwrap()
                .disk,
            Some([4., 8.])
        );
        let mut missing = frame(3, vec![parent]);
        // Delayed duplicate of the earlier exit must not double the totals.
        missing.exits.push((
            7,
            Counters {
                private: ESTIMATED_EXIT,
                ..worker
            },
        ));
        missing.exits.push((
            29,
            Counters {
                private: ESTIMATED_EXIT,
                ..worker
            },
        ));
        missing.disk_elapsed = None;
        kept.push(missing, Window::Five);
        assert_eq!(
            kept.points(&ids, true, None)[1]
                .usage
                .unwrap()
                .rates
                .unwrap()
                .disk,
            Some([8., 16.])
        );
        let rates = kept.points(&ids, true, None)[3]
            .usage
            .unwrap()
            .rates
            .unwrap();
        assert!(rates.disk.is_none() && rates.cpu.is_some());
        let restart = Counters {
            run: 30,
            created: 39,
            ..parent
        };
        let mut next = frame(4, vec![restart]);
        next.disk_elapsed = Some(Duration::from_millis(500));
        kept.push(next, Window::Five);
        let points = kept.points(&[restart.id()], true, None);
        assert!(points[..4].iter().all(|p| p.usage.is_none()));
        assert_eq!(points[4].usage.unwrap().private, 200);
        assert_eq!(
            points[4].usage.unwrap().rates.unwrap().disk,
            Some([8., 16.])
        );
    }

    #[test]
    fn process_recording_has_independent_power_and_retention_settings() {
        let mut b = Background::OFF;
        assert_eq!(b.process_interval(PowerSource::Plugged), None);
        assert_eq!(b.process_window, Window::Fifteen);
        b.processes = true;
        assert!(!b.stopped() && b.charts_stopped());
        assert_eq!(
            b.process_interval(PowerSource::Plugged),
            Some(Duration::from_secs(1))
        );
        assert_eq!(
            b.process_interval(PowerSource::Battery),
            Some(Duration::from_secs(5))
        );
        b.process_battery = BackgroundSpeed::Off;
        assert_eq!(b.process_interval(PowerSource::Battery), None);
        assert_eq!(Window::Thirty.span().as_secs(), 1800);
    }

    #[test]
    fn process_retention_limits_storage_and_queries_independently() {
        let start = Instant::now();
        let mut kept = ProcessHistory::default();
        let frame = |s| Frame {
            at: start + Duration::from_secs(s),
            interval: Duration::from_secs(5),
            rows: Box::default(),
            active: None,
            stamp: s,
            activity: Default::default(),
            disk_elapsed: None,
            elapsed: None,
            exits: Vec::new(),
        };
        for s in [0, 600, 3600, 3605] {
            kept.push(frame(s), Window::Hour);
        }
        assert_eq!(kept.bytes(), 3 * frame(0).bytes());
        assert_eq!(kept.snapshot(frame(3605).at, Window::Five).len(), 2);
        kept.trim(frame(3605).at, Window::Fifteen);
        assert_eq!(kept.bytes(), 2 * frame(0).bytes());
        assert!(kept.snapshot(frame(7206).at, Window::Hour).is_empty());
    }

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
            ..Background::OFF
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
