//! Interval deltas and point-in-time private commit, grouped as observed.
use super::process_map::ProcessId;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub enum Window {
    Five,
    Fifteen,
    Thirty,
    Hour,
}

impl Window {
    pub fn span(self) -> Duration {
        Duration::from_secs(match self {
            Self::Five => 300,
            Self::Fifteen => 900,
            Self::Thirty => 1800,
            Self::Hour => 3600,
        })
    }
}

// Keep the two u32 fields adjacent. A nested ProcessId would waste four bytes
// of alignment per process. Final counters contribute no memory to a sample.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Counters {
    pub created: u64,
    pub pid: u32,
    pub run: u32,
    pub private: u64,
    pub cpu_ticks: u64,
    pub read: u64,
    pub write: u64,
}

pub(crate) const UNKNOWN: u64 = u64::MAX;
pub(crate) const EXITED: u64 = u64::MAX;
pub(crate) const ESTIMATED_EXIT: u64 = u64::MAX - 1;

impl Counters {
    pub fn id(&self) -> ProcessId {
        ProcessId {
            pid: self.pid,
            create_time: self.created,
        }
    }

    fn live(&self) -> bool {
        self.private < ESTIMATED_EXIT
    }
}

/// The current application identities. Only the newest frame needs these.
#[derive(Default)]
pub(crate) struct Runs {
    pub keys: HashMap<String, u32>,
    pub members: HashMap<ProcessId, u32>,
}

type BytePairs = Box<[(u32, [u64; 2])]>;

/// Sparse additions to the 48-byte rows. PIDs are resolved within this
/// frame, including corrections inserted after a late stop event.
#[derive(Clone, Default)]
pub(crate) struct Activity {
    pub network_elapsed: Option<Duration>,
    pub network: BytePairs,
    pub gpu_elapsed: Option<Duration>,
    /// PID, engine index across all adapters, and time on that engine.
    pub gpu: Box<[(u32, usize, Duration)]>,
    /// Dedicated and shared bytes. None indicates a missing reading.
    pub gpu_memory: Option<BytePairs>,
    pub npu_elapsed: Option<Duration>,
    pub npu_engines: u32,
    pub npu: Box<[(u32, Duration)]>,
}

impl Activity {
    pub(crate) fn record_network(
        &mut self,
        span: Duration,
        traffic: HashMap<u32, super::network::Traffic>,
    ) {
        self.network_elapsed = Some(span);
        self.network = traffic
            .into_iter()
            .filter(|(_, t)| t.external_bytes() != 0)
            .map(|(pid, t)| (pid, [t.external_received(), t.external_sent()]))
            .collect();
    }

    fn bytes(&self) -> usize {
        size_of_val(&*self.network)
            + size_of_val(&*self.gpu)
            + self.gpu_memory.as_deref().map_or(0, size_of_val)
            + size_of_val(&*self.npu)
    }
}

fn sum_pairs(entries: &[(u32, [u64; 2])], include: impl Fn(u32) -> bool) -> [u64; 2] {
    let mut total = [0u64; 2];
    for &(pid, bytes) in entries {
        if include(pid) {
            for i in 0..2 {
                total[i] = total[i].saturating_add(bytes[i]);
            }
        }
    }
    total
}

#[derive(Clone)]
pub struct Frame {
    pub at: Instant,
    pub interval: Duration,
    pub(crate) active: Option<Arc<Runs>>,
    pub(crate) stamp: u64,
    pub(crate) elapsed: Option<Duration>,
    pub(crate) activity: Activity,
    pub(crate) disk_elapsed: Option<Duration>,
    pub(crate) rows: Box<[Counters]>,
    /// Drained on insertion. Exit events can arrive a reading late.
    pub(crate) exits: Vec<(u64, Counters)>,
}

#[derive(Clone, Copy, Debug, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Rates {
    /// Percent of the machine's total processor time.
    pub cpu: Option<f64>,
    /// Physical bytes read and written per second. None without a trace interval.
    pub disk: Option<[f64; 2]>,
    /// Non-loopback bytes received and sent per second.
    pub network: Option<[f64; 2]>,
    /// Busiest engine and average engine utilization respectively, in percent.
    pub gpu: Option<f64>,
    pub npu: Option<f64>,
    pub estimated: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Usage {
    pub private: u64,
    /// Windows process counters, including overlapping allocations.
    pub gpu_memory: Option<[u64; 2]>,
    /// None on first observation or after a gap.
    pub rates: Option<Rates>,
}

#[derive(Clone, Copy, Debug)]
pub struct Point {
    pub at: Instant,
    pub interval: Duration,
    pub usage: Option<Usage>,
}

pub fn consecutive(elapsed: Duration, before: Duration, current: Duration) -> bool {
    !elapsed.is_zero() && elapsed <= before.max(current) * 3 / 2
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Target {
    Process(ProcessId),
    Application(u32),
}

impl Frame {
    pub fn instances(&self) -> impl Iterator<Item = ProcessId> + '_ {
        self.rows.iter().filter(|r| r.live()).map(Counters::id)
    }

    pub fn bytes(&self) -> usize {
        size_of::<Self>() + size_of_val(&*self.rows) + self.activity.bytes()
    }

    fn get(&self, id: ProcessId) -> Option<&Counters> {
        let i = self.rows.binary_search_by_key(&id, Counters::id).ok()?;
        Some(&self.rows[i])
    }

    /// Resolve from actual instances. Service and desktop have separate run
    /// numbers. Never select an older run merely because its image matches.
    pub(crate) fn target(&self, ids: &[ProcessId], application: bool) -> Option<Target> {
        if !application {
            return Some(Target::Process(*ids.first()?));
        }
        let mut runs = ids
            .iter()
            .filter_map(|&id| self.get(id))
            .filter(|r| r.live())
            .map(|r| r.run);
        let run = runs.next()?;
        // Conflicting assignments are ambiguous, for example across desktops.
        runs.all(|other| other == run)
            .then_some(Target::Application(run))
    }

    pub(crate) fn point(&self, target: Option<Target>, processors: u32) -> Point {
        let usage = match target {
            Some(t @ Target::Process(id)) => self.sum(t, self.get(id).into_iter(), processors),
            Some(t @ Target::Application(run)) => {
                self.sum(t, self.rows.iter().filter(|r| r.run == run), processors)
            }
            None => None,
        };
        Point {
            at: self.at,
            interval: self.interval,
            usage,
        }
    }

    fn sum<'a>(
        &self,
        target: Target,
        rows: impl Iterator<Item = &'a Counters>,
        processors: u32,
    ) -> Option<Usage> {
        let mut private = None;
        let (mut ticks, mut read, mut write) = (0u64, 0u64, 0u64);
        let mut estimated = false;
        for row in rows {
            if row.live() {
                *private.get_or_insert(0u64) += row.private;
            }
            estimated |= row.private == ESTIMATED_EXIT;
            ticks = ticks.saturating_add(row.cpu_ticks);
            read = read.saturating_add(row.read);
            write = write.saturating_add(row.write);
        }
        let private = private?;
        let activity = &self.activity;
        // Rows are sorted by (PID, creation time). As in Summary, the
        // current instance wins PID reuse, then the newest exit. PDH only
        // reports live owners, whereas network events include former ones.
        let owns = |pid: u32, live_only: bool| {
            let end = self.rows.partition_point(|row| row.pid <= pid);
            self.rows[..end].last().is_some_and(|row| {
                row.pid == pid
                    && (!live_only || row.live())
                    && match target {
                        Target::Application(run) => row.run == run,
                        Target::Process(id) => row.id() == id,
                    }
            })
        };
        let gpu_memory = activity
            .gpu_memory
            .as_deref()
            .map(|values| sum_pairs(values, |pid| owns(pid, true)));
        let rates = self.elapsed.map(|elapsed| {
            let seconds = elapsed.as_secs_f64();
            Rates {
                cpu: (ticks != UNKNOWN)
                    .then(|| ticks as f64 / (100_000. * seconds * f64::from(processors.max(1)))),
                disk: self.disk_elapsed.map(|span| {
                    let seconds = span.as_secs_f64();
                    [read as f64 / seconds, write as f64 / seconds]
                }),
                network: activity.network_elapsed.map(|span| {
                    sum_pairs(&activity.network, |pid| owns(pid, false))
                        .map(|b| b as f64 / span.as_secs_f64())
                }),
                gpu: activity.gpu_elapsed.map(|span| {
                    // Sum members by engine before choosing the busiest one.
                    let mut engines = Vec::new();
                    for &(pid, engine, time) in &activity.gpu {
                        if owns(pid, true) {
                            if engine >= engines.len() {
                                engines.resize(engine + 1, Duration::ZERO);
                            }
                            engines[engine] += time;
                        }
                    }
                    super::gpu::busiest(&engines, span).map_or(0., |(_, share)| share * 100.)
                }),
                npu: activity.npu_elapsed.map(|span| {
                    let busy = activity
                        .npu
                        .iter()
                        .filter(|(pid, _)| owns(*pid, true))
                        .map(|(_, time)| *time)
                        .sum();
                    f64::from(super::npu::utilization(busy, span, activity.npu_engines))
                }),
                estimated,
            }
        });
        Some(Usage {
            private,
            gpu_memory,
            rates,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::network::Traffic;

    #[test]
    fn sparse_activity_uses_the_owner_in_each_frame() {
        let first = Counters {
            pid: 11,
            created: 1,
            run: 1,
            private: 100,
            cpu_ticks: 0,
            read: 0,
            write: 0,
        };
        let other = Counters { pid: 12, ..first };
        let old = Counters {
            pid: 13,
            private: EXITED,
            ..first
        };
        let reused = Counters {
            pid: 13,
            created: 2,
            run: 2,
            ..first
        };
        let second = Duration::from_secs(1);
        let ms = Duration::from_millis;
        let mut frame = Frame {
            at: Instant::now(),
            stamp: 1,
            interval: second,
            elapsed: Some(second),
            active: None,
            disk_elapsed: None,
            rows: Box::new([first, other, old, reused]),
            exits: vec![],
            activity: Activity::default(),
        };
        let base = frame.bytes();
        let activity = &mut frame.activity;
        activity.record_network(
            second,
            HashMap::from([
                (
                    11,
                    Traffic {
                        received: 80,
                        sent: 50,
                        loopback_received: 40,
                        loopback_sent: 10,
                    },
                ),
                (
                    12,
                    Traffic {
                        received: 10,
                        sent: 10,
                        loopback_received: 10,
                        loopback_sent: 10,
                    },
                ),
                (
                    13,
                    Traffic {
                        received: 300,
                        ..Default::default()
                    },
                ),
            ]),
        );
        assert_eq!(activity.network.len(), 2);
        activity.gpu_elapsed = Some(second);
        activity.gpu = Box::new([
            (11, 0, ms(500)),
            (12, 0, ms(250)),
            (12, 1, ms(600)),
            (13, 1, ms(900)),
        ]);
        activity.gpu_memory = Some(Box::new([(11, [10, 40]), (12, [20, 40])]));
        activity.npu_elapsed = Some(ms(500));
        activity.npu_engines = 2;
        activity.npu = Box::new([(11, ms(200)), (12, ms(300))]);
        assert!(frame.bytes() > base);
        let app = frame.point(Some(Target::Application(1)), 1).usage.unwrap();
        assert_eq!(app.gpu_memory, Some([30, 80]));
        let rates = app.rates.unwrap();
        assert_eq!(rates.gpu, Some(75.));
        assert_eq!(rates.npu, Some(50.));
        assert_eq!(rates.network, Some([40., 40.]));
        let process = frame
            .point(Some(Target::Process(first.id())), 1)
            .usage
            .unwrap();
        assert_eq!(process.rates.unwrap().gpu, Some(50.));
        assert_eq!(process.gpu_memory, Some([10, 40]));
        let second_run = frame.point(Some(Target::Application(2)), 1).usage.unwrap();
        assert_eq!(second_run.rates.unwrap().network, Some([300., 0.]));
        assert_eq!(second_run.rates.unwrap().npu, Some(0.));
        assert_eq!(second_run.gpu_memory, Some([0, 0]));

        frame.elapsed = None;
        let baseline = frame.point(Some(Target::Application(1)), 1).usage.unwrap();
        assert!(baseline.rates.is_none());
        assert_eq!(baseline.gpu_memory, app.gpu_memory);
    }
}
