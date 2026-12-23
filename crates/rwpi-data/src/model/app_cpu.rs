//! Per-application CPU use: the processor time each process used between two
//! readings of the system process list, grouped into applications as in
//! [`crate::model::apps`], with the activity that makes the kernel work for a process
//! (context switches, page faults, I/O) and per-thread detail.
//!
//! Processes that exit between two readings are not in the second one; the
//! collector supplies them separately ([`ExitedProcess`]) with their final
//! counters, so their processor time is not lost.

use std::collections::HashMap;
use std::time::Duration;

use crate::model::apps::{AppKind, ProcessInfo, Service};
use crate::model::process_map::AppMap;

/// Cumulative counters of one process, as the system process list reports them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProcessCounters {
    /// Processor time in user mode and in the kernel, in 100 ns units.
    pub user_time: u64,
    pub kernel_time: u64,
    /// Processor cycles, user mode and kernel together.
    pub cycles: u64,
    /// Page faults, hard and soft; the kernel's 32-bit counter, which wraps.
    pub page_faults: u32,
    /// Page faults that read from disk (wraps too).
    pub hard_faults: u32,
    pub read_operations: u64,
    pub write_operations: u64,
    /// I/O that is neither read nor write: device controls, file queries, …
    pub other_operations: u64,
    /// Bytes moved by read and write operations: files (cache hits included),
    /// pipes and devices, not only the disk.
    pub read_bytes: u64,
    pub write_bytes: u64,
    pub handles: u32,
    pub threads: u32,
}

/// Cumulative counters of one thread.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThreadCounters {
    pub tid: u32,
    /// Creation time (FILETIME units); tells a reused thread ID apart.
    pub create_time: u64,
    pub user_time: u64,
    pub kernel_time: u64,
    /// The kernel's 32-bit counter, which wraps.
    pub context_switches: u32,
    /// `KTHREAD_STATE` and `KWAIT_REASON`; see [`thread_state`].
    pub state: u32,
    pub wait_reason: u32,
    pub priority: i32,
    /// Start address the kernel reports. For kernel threads (System process) it
    /// is the routine in a driver; zero when Windows hides it (not elevated).
    pub start_address: u64,
}

/// One process in a reading of the process list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessReading {
    pub info: ProcessInfo,
    pub counters: ProcessCounters,
    pub threads: Vec<ThreadCounters>,
}

/// How a process ended.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ExitInfo {
    /// Exit time (FILETIME units); 0 when unknown.
    pub time: u64,
    pub code: Option<u32>,
    /// Its processor time is estimated from cycles: the process was gone before
    /// it could be opened, and the exit event gives cycles, not times. Soft page
    /// faults and other I/O are then unknown.
    pub estimated: bool,
}

/// A process that exited: counters when it was last counted and at its end.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExitedProcess {
    pub info: ProcessInfo,
    /// At the last reading it was in; zero when it never was in one. Equal to
    /// `last` once its end has been counted, so it adds nothing more.
    pub counted: ProcessCounters,
    pub last: ProcessCounters,
    pub exit: ExitInfo,
}

/// Processor time of all logical processors since boot, in 100 ns units.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemTimes {
    pub idle: u64,
    /// Includes idle, DPC and interrupt time, as Windows reports it.
    pub kernel: u64,
    pub user: u64,
    pub dpc: u64,
    pub interrupt: u64,
}

impl SystemTimes {
    fn since(&self, earlier: &SystemTimes) -> SystemTimes {
        SystemTimes {
            idle: self.idle.saturating_sub(earlier.idle),
            kernel: self.kernel.saturating_sub(earlier.kernel),
            user: self.user.saturating_sub(earlier.user),
            dpc: self.dpc.saturating_sub(earlier.dpc),
            interrupt: self.interrupt.saturating_sub(earlier.interrupt),
        }
    }
}

/// One reading of every process and the processors' times.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CpuReading {
    pub processes: Vec<ProcessReading>,
    pub system: SystemTimes,
}

/// What a process or application used between two readings. Shares are of the
/// time of all logical processors (0–1), so they add up over processes and a busy
/// single thread on 8 processors is 1/8; rates are per second.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct CpuUse {
    pub user: f64,
    pub kernel: f64,
    /// Processor time of exited processes known only as cycles: estimated, and
    /// not split into user mode and kernel.
    pub estimated: f64,
    pub context_switches: f64,
    pub page_faults: f64,
    pub hard_faults: f64,
    pub reads: f64,
    pub writes: f64,
    pub other_io: f64,
    /// Bytes read and written per second by read and write operations.
    pub read_bytes: f64,
    pub write_bytes: f64,
    /// At the second reading.
    pub threads: u32,
    pub handles: u32,
    /// Processor time since the process started (summed for an application).
    pub cpu_time: Duration,
}

impl CpuUse {
    pub fn total(&self) -> f64 {
        self.user + self.kernel + self.estimated
    }

    /// Read, write and other I/O operations per second.
    pub fn io(&self) -> f64 {
        self.reads + self.writes + self.other_io
    }

    /// The part of the processor time known to be split that was spent in the
    /// kernel, 0–1; `None` when none was.
    pub fn kernel_part(&self) -> Option<f64> {
        let split = self.user + self.kernel;
        (split > 0.).then(|| self.kernel / split)
    }

    pub fn add(&mut self, other: &CpuUse) {
        self.user += other.user;
        self.kernel += other.kernel;
        self.estimated += other.estimated;
        self.context_switches += other.context_switches;
        self.page_faults += other.page_faults;
        self.hard_faults += other.hard_faults;
        self.reads += other.reads;
        self.writes += other.writes;
        self.other_io += other.other_io;
        self.read_bytes += other.read_bytes;
        self.write_bytes += other.write_bytes;
        self.threads += other.threads;
        self.handles += other.handles;
        self.cpu_time += other.cpu_time;
    }
}

/// A thread that ran or switched between the two readings.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ThreadCpu {
    pub tid: u32,
    pub create_time: u64,
    pub user: f64,
    pub kernel: f64,
    pub context_switches: f64,
    pub state: u32,
    pub wait_reason: u32,
    pub priority: i32,
    pub start_address: u64,
    /// Name the program gave the thread (`SetThreadDescription`), when read.
    pub name: Option<String>,
    /// Module of the start address, e.g. `ntdll.dll` or a driver, when read.
    pub start: Option<String>,
}

impl ThreadCpu {
    pub fn total(&self) -> f64 {
        self.user + self.kernel
    }
}

#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ProcessCpu {
    pub pid: u32,
    pub parent_pid: u32,
    pub create_time: u64,
    pub name: String,
    /// What the process does in its application; see [`crate::model::roles`].
    pub role: Option<String>,
    pub window_titles: Vec<String>,
    pub path: Option<String>,
    pub services: Option<Vec<Service>>,
    pub command_line: Option<String>,
    pub usage: CpuUse,
    /// Threads that ran or switched, most processor time first; none once exited.
    pub threads: Vec<ThreadCpu>,
    /// Set when the process has exited (and is still listed for a while).
    pub exit: Option<ExitInfo>,
}

/// An application, service, Windows component or kernel group; see
/// [`crate::model::apps`].
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AppCpu {
    /// Stable across readings, and the same as in [`crate::model::attribution`].
    pub key: String,
    pub kind: AppKind,
    pub name: String,
    pub image: String,
    pub path: Option<String>,
    pub services: Vec<Service>,
    /// Indices into [`AppsCpu::processes`].
    pub processes: Vec<usize>,
    pub usage: CpuUse,
    /// Every process of it has exited.
    pub exited: bool,
}

/// Processor time between two readings that is not any process's, as shares of
/// all processors' time.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct SystemCpu {
    /// Everything but idle: processes, interrupts and DPCs.
    pub busy: f64,
    /// Hardware interrupts and deferred procedure calls (drivers' work after an
    /// interrupt); charged to no process.
    pub interrupt: f64,
    pub dpc: f64,
    /// Busy time not accounted for by processes, interrupts or DPCs: processes
    /// that exited unseen, plus rounding (times advance in clock ticks), so small
    /// amounts are noise.
    pub unattributed: f64,
}

#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct AppsCpu {
    pub processes: Vec<ProcessCpu>,
    pub apps: Vec<AppCpu>,
    pub system: SystemCpu,
    /// Time between the two readings.
    pub interval: Duration,
    /// Process start and exit events were received (elevated), so processes that
    /// started and exited between the readings are included.
    pub exit_events: bool,
    /// Logical processors the shares are of: a share times this is processor
    /// time in cores.
    pub logical_processors: usize,
}

impl AppsCpu {
    /// The application with key `key`.
    pub fn app(&self, key: &str) -> Option<&AppCpu> {
        self.apps.iter().find(|app| app.key == key)
    }

    /// Processes' combined use.
    pub fn processes_total(&self) -> CpuUse {
        let mut total = CpuUse::default();
        for p in &self.processes {
            total.add(&p.usage);
        }
        total
    }
}

const TICKS_PER_SECOND: f64 = 10_000_000.;

/// Processor time per cycle (100 ns units) over the processes in both readings,
/// to turn the cycles of exited processes into time; `None` without data.
pub(crate) fn time_per_cycle(
    before: &HashMap<(u32, u64), &ProcessReading>,
    current: &CpuReading,
) -> Option<f64> {
    let (mut ticks, mut cycles) = (0u64, 0u64);
    for p in &current.processes {
        if let Some(was) = before.get(&(p.info.pid, p.info.create_time)) {
            let (now, was) = (p.counters, was.counters);
            ticks +=
                (now.user_time + now.kernel_time).saturating_sub(was.user_time + was.kernel_time);
            cycles += now.cycles.saturating_sub(was.cycles);
        }
    }
    (ticks > 0 && cycles > 0).then(|| ticks as f64 / cycles as f64)
}

/// Processor time as a duration.
fn cpu_time(c: &ProcessCounters) -> Duration {
    Duration::from_nanos(
        c.user_time
            .saturating_add(c.kernel_time)
            .saturating_mul(100),
    )
}

/// What every process used between `previous` and `current`, `interval` apart,
/// on `logical_processors` processors, including the processes in `exited`,
/// grouped into applications by `apps` (which should know every one of them).
/// Processes and threads are matched by ID and creation time; one started in
/// between is counted from its start.
pub fn app_cpu(
    previous: &CpuReading,
    current: &CpuReading,
    exited: &[ExitedProcess],
    interval: Duration,
    logical_processors: usize,
    apps: &AppMap,
) -> AppsCpu {
    let seconds = interval.as_secs_f64().max(1e-3);
    let capacity = seconds * TICKS_PER_SECOND * logical_processors.max(1) as f64;
    let share = |ticks: f64| ticks / capacity;
    let ticks = |now: u64, was: u64| share(now.saturating_sub(was) as f64);
    let rate = |n: u64| n as f64 / seconds;

    let before: HashMap<(u32, u64), &ProcessReading> = previous
        .processes
        .iter()
        .map(|p| ((p.info.pid, p.info.create_time), p))
        .collect();
    let per_cycle = time_per_cycle(&before, current);

    // Exited processes first, as listed below.
    let infos: Vec<ProcessInfo> = exited
        .iter()
        .map(|e| e.info.clone())
        .chain(current.processes.iter().map(|p| p.info.clone()))
        .collect();
    let membership = apps.membership(&infos);
    let mut roles = membership.roles.into_iter();

    let mut processes: Vec<ProcessCpu> = Vec::with_capacity(infos.len());
    for e in exited {
        let (was, now) = (e.counted, e.last);
        let io = |now: u64, was: u64| rate(now.saturating_sub(was));
        let usage = if e.exit.estimated {
            let cycles = now.cycles.saturating_sub(was.cycles);
            CpuUse {
                estimated: per_cycle.map_or(0., |t| share(cycles as f64 * t)),
                hard_faults: rate(u64::from(now.hard_faults.wrapping_sub(was.hard_faults))),
                reads: io(now.read_operations, was.read_operations),
                writes: io(now.write_operations, was.write_operations),
                read_bytes: io(now.read_bytes, was.read_bytes),
                write_bytes: io(now.write_bytes, was.write_bytes),
                // Up to the last reading it was in; its own time is unknown.
                cpu_time: cpu_time(&was),
                ..Default::default()
            }
        } else {
            CpuUse {
                user: ticks(now.user_time, was.user_time),
                kernel: ticks(now.kernel_time, was.kernel_time),
                page_faults: rate(u64::from(now.page_faults.wrapping_sub(was.page_faults))),
                hard_faults: rate(u64::from(now.hard_faults.wrapping_sub(was.hard_faults))),
                reads: io(now.read_operations, was.read_operations),
                writes: io(now.write_operations, was.write_operations),
                other_io: io(now.other_operations, was.other_operations),
                read_bytes: io(now.read_bytes, was.read_bytes),
                write_bytes: io(now.write_bytes, was.write_bytes),
                cpu_time: cpu_time(&now),
                ..Default::default()
            }
        };
        processes.push(ProcessCpu {
            pid: e.info.pid,
            parent_pid: e.info.parent_pid,
            create_time: e.info.create_time,
            name: e.info.name.clone(),
            role: roles.next().flatten(),
            window_titles: Vec::new(),
            path: e.info.path.clone(),
            services: e.info.services.clone(),
            command_line: e.info.command_line.clone(),
            usage,
            threads: Vec::new(),
            exit: Some(e.exit),
        });
    }

    for p in &current.processes {
        let role = roles.next().flatten();
        let old = before.get(&(p.info.pid, p.info.create_time));
        let was = old.map(|o| o.counters).unwrap_or_default();
        let now = p.counters;
        let old_threads: HashMap<(u32, u64), &ThreadCounters> = old
            .map(|o| {
                o.threads
                    .iter()
                    .map(|t| ((t.tid, t.create_time), t))
                    .collect()
            })
            .unwrap_or_default();
        let mut switches = 0u64;
        let mut threads: Vec<ThreadCpu> = p
            .threads
            .iter()
            .filter_map(|t| {
                let was = old_threads.get(&(t.tid, t.create_time));
                let user = t.user_time.saturating_sub(was.map_or(0, |w| w.user_time));
                let kernel = t
                    .kernel_time
                    .saturating_sub(was.map_or(0, |w| w.kernel_time));
                let switched = u64::from(
                    t.context_switches
                        .wrapping_sub(was.map_or(0, |w| w.context_switches)),
                );
                switches += switched;
                (user + kernel + switched > 0).then(|| ThreadCpu {
                    tid: t.tid,
                    create_time: t.create_time,
                    user: share(user as f64),
                    kernel: share(kernel as f64),
                    context_switches: rate(switched),
                    state: t.state,
                    wait_reason: t.wait_reason,
                    priority: t.priority,
                    start_address: t.start_address,
                    name: None,
                    start: None,
                })
            })
            .collect();
        threads.sort_by(|a, b| {
            b.total()
                .total_cmp(&a.total())
                .then(b.context_switches.total_cmp(&a.context_switches))
                .then(a.tid.cmp(&b.tid))
        });
        processes.push(ProcessCpu {
            pid: p.info.pid,
            parent_pid: p.info.parent_pid,
            create_time: p.info.create_time,
            name: p.info.name.clone(),
            role,
            window_titles: p.info.window_titles.clone(),
            path: p.info.path.clone(),
            services: p.info.services.clone(),
            command_line: p.info.command_line.clone(),
            usage: CpuUse {
                user: ticks(now.user_time, was.user_time),
                kernel: ticks(now.kernel_time, was.kernel_time),
                context_switches: rate(switches),
                page_faults: rate(u64::from(now.page_faults.wrapping_sub(was.page_faults))),
                hard_faults: rate(u64::from(now.hard_faults.wrapping_sub(was.hard_faults))),
                reads: rate(now.read_operations.saturating_sub(was.read_operations)),
                writes: rate(now.write_operations.saturating_sub(was.write_operations)),
                other_io: rate(now.other_operations.saturating_sub(was.other_operations)),
                read_bytes: rate(now.read_bytes.saturating_sub(was.read_bytes)),
                write_bytes: rate(now.write_bytes.saturating_sub(was.write_bytes)),
                threads: now.threads,
                handles: now.handles,
                cpu_time: cpu_time(&now),
                ..Default::default()
            },
            threads,
            exit: None,
        });
    }

    let apps = membership
        .groups
        .into_iter()
        .map(|g| {
            let mut usage = CpuUse::default();
            for &i in &g.processes {
                usage.add(&processes[i].usage);
            }
            AppCpu {
                exited: g.processes.iter().all(|&i| processes[i].exit.is_some()),
                key: g.key,
                kind: g.kind,
                name: g.name,
                image: g.image,
                path: g.path,
                services: g.services,
                processes: g.processes,
                usage,
            }
        })
        .collect();

    let system = current.system.since(&previous.system);
    let all = (system.kernel + system.user).max(1) as f64;
    let busy = (1. - system.idle as f64 / all).clamp(0., 1.);
    let interrupt = system.interrupt as f64 / all;
    let dpc = system.dpc as f64 / all;
    let in_processes: f64 = processes.iter().map(|p| p.usage.total()).sum();
    AppsCpu {
        processes,
        apps,
        system: SystemCpu {
            busy,
            interrupt,
            dpc,
            unattributed: (busy - interrupt - dpc - in_processes).max(0.),
        },
        interval,
        exit_events: false,
        logical_processors: logical_processors.max(1),
    }
}

/// What a thread is doing, from its `KTHREAD_STATE` and, when waiting, its
/// `KWAIT_REASON`: "Running", "Waiting: page in", …
pub fn thread_state(state: u32, wait_reason: u32) -> String {
    let state_name = match state {
        0 => "Initialized",
        1 => "Ready",
        2 => "Running",
        3 => "Standby",
        4 => "Terminated",
        5 => "Waiting",
        6 => "Transition",
        7 => "Deferred ready",
        9 => "Waiting for swap-in",
        _ => "Unknown state",
    };
    if state != 5 {
        return state_name.into();
    }
    let reason = match wait_reason {
        0 | 7 => "executive",
        1 | 8 => "free page",
        2 | 9 => "page in",
        3 | 10 => "pool allocation",
        4 | 11 => "delay (sleep)",
        5 | 12 => "suspended",
        6 | 13 => "user request",
        15 => "queue (thread pool, I/O completion)",
        16 => "LPC receive",
        17 => "LPC reply",
        18 => "virtual memory",
        19 => "page out",
        20 => "rendezvous",
        21 => "keyed event",
        22 => "terminated",
        23 => "process swap-in",
        24 => "CPU rate control",
        25 => "callout stack",
        26 => "kernel",
        27 => "resource",
        28 => "push lock",
        29 => "mutex",
        30 => "quantum end",
        31 => "dispatch interrupt",
        32 => "preempted",
        33 => "yield",
        34 => "fast mutex",
        35 => "guarded mutex",
        36 => "rundown",
        37 => "alert by thread ID",
        38 => "deferred preemption",
        39 => "physical fault",
        _ => return state_name.into(),
    };
    format!("{state_name}: {reason}")
}

/// "12.3%" of all processors' time; "<0.1%" for less, "0%" for none.
pub fn format_share(share: f64) -> String {
    let percent = share * 100.;
    if percent <= 0. {
        "0%".into()
    } else if percent < 0.05 {
        "<0.1%".into()
    } else {
        format!("{percent:.1}%")
    }
}

/// A per-second rate rounded to a whole number, "1,234"; "<1" for less.
pub fn format_rate(rate: f64) -> String {
    if rate <= 0. {
        "0".into()
    } else if rate < 0.5 {
        "<1".into()
    } else {
        crate::model::cpu::format_count(rate.round() as u64)
    }
}

/// Processor time per second in cores, without the unit: "0.92" (920 ms of
/// processor time each second); "<0.01" for less, "0" for none.
pub fn format_cores(cores: f64) -> String {
    if cores <= 0. {
        "0".into()
    } else if cores < 0.005 {
        "<0.01".into()
    } else {
        format!("{cores:.2}")
    }
}

/// Processor time as Task Manager shows it: "0:04:17", "12:03:55".
pub fn format_cpu_time(time: Duration) -> String {
    let s = time.as_secs();
    format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`super::app_cpu`] grouped by a map of exactly the processes it sees.
    fn app_cpu(
        previous: &CpuReading,
        current: &CpuReading,
        exited: &[ExitedProcess],
        interval: Duration,
        logical_processors: usize,
    ) -> AppsCpu {
        let infos: Vec<ProcessInfo> = exited
            .iter()
            .map(|e| e.info.clone())
            .chain(current.processes.iter().map(|p| p.info.clone()))
            .collect();
        super::app_cpu(
            previous,
            current,
            exited,
            interval,
            logical_processors,
            &AppMap::of(&infos),
        )
    }

    const SECOND: u64 = 10_000_000;

    fn process(pid: u32, parent: u32, name: &str, user: u64, kernel: u64) -> ProcessReading {
        ProcessReading {
            info: ProcessInfo {
                pid,
                name: name.into(),
                parent_pid: parent,
                create_time: u64::from(pid) * 10,
                ..Default::default()
            },
            counters: ProcessCounters {
                user_time: user,
                kernel_time: kernel,
                ..Default::default()
            },
            threads: Vec::new(),
        }
    }

    fn thread(tid: u32, user: u64, kernel: u64, switches: u32) -> ThreadCounters {
        ThreadCounters {
            tid,
            create_time: 1,
            user_time: user,
            kernel_time: kernel,
            context_switches: switches,
            ..Default::default()
        }
    }

    fn reading(processes: Vec<ProcessReading>) -> CpuReading {
        CpuReading {
            processes,
            ..Default::default()
        }
    }

    #[test]
    fn cpu_and_period_keep_the_process_image_and_hosted_services() {
        let mut host = process(10, 1, "host.exe", 0, 0);
        host.info.path = Some(r"C:\Main\host.exe".into());
        host.info.services = Some(vec![Service {
            name: "worker".into(),
            display_name: "Worker Service".into(),
        }]);
        let mut helper = process(11, 10, "helper.exe", 0, 0);
        helper.info.path = Some(r"D:\Tools\helper.exe".into());
        helper.info.services = Some(vec![]);
        let current = reading(vec![host, helper]);
        let cpu = app_cpu(&reading(vec![]), &current, &[], Duration::from_secs(1), 1);
        let period = crate::model::cpu_period::CpuPeriod::of(&cpu, 0);
        for p in &cpu.processes {
            let expected = &current
                .processes
                .iter()
                .find(|r| r.info.pid == p.pid)
                .unwrap()
                .info;
            assert_eq!(p.path, expected.path);
            assert_eq!(p.services, expected.services);
            let total = period.processes.iter().find(|t| t.pid == p.pid).unwrap();
            assert_eq!(total.path, expected.path);
            assert_eq!(total.services, expected.services);
        }
    }

    #[test]
    fn shares_are_of_all_processors_and_add_up_per_app() {
        // 2 s on 4 processors: 8 processor-seconds.
        let previous = reading(vec![
            process(100, 1, "app.exe", SECOND, 0),
            process(101, 100, "helper.exe", 0, 0),
        ]);
        let current = reading(vec![
            // 2 s user, 2 s kernel in the interval.
            process(100, 1, "app.exe", 3 * SECOND, 2 * SECOND),
            process(101, 100, "helper.exe", 0, 4 * SECOND),
        ]);
        let cpu = app_cpu(&previous, &current, &[], Duration::from_secs(2), 4);
        assert_eq!(cpu.processes[0].usage.user, 0.25);
        assert_eq!(cpu.processes[0].usage.kernel, 0.25);
        assert_eq!(cpu.processes[1].usage.kernel, 0.5);
        assert_eq!(cpu.apps.len(), 1, "the helper is part of the app");
        let app = &cpu.apps[0];
        assert_eq!(app.usage.total(), 1.0);
        assert_eq!(app.usage.kernel_part(), Some(0.75));
        assert_eq!(app.usage.cpu_time, Duration::from_secs(9));
        assert!(!app.exited);
    }

    #[test]
    fn new_and_reused_processes_count_from_their_start() {
        let previous = reading(vec![process(200, 1, "old.exe", 50 * SECOND, 0)]);
        let mut reused = process(200, 1, "new.exe", SECOND, 0);
        reused.info.create_time += 1;
        let current = reading(vec![reused, process(300, 1, "started.exe", 0, SECOND)]);
        let cpu = app_cpu(&previous, &current, &[], Duration::from_secs(1), 1);
        assert_eq!(cpu.processes[0].usage.user, 1.0, "PID reused: not a delta");
        assert_eq!(cpu.processes[1].usage.kernel, 1.0);
    }

    #[test]
    fn threads_that_ran_are_kept_busiest_first_with_wrapping_switches() {
        let mut before = process(100, 1, "app.exe", 0, 0);
        before.threads = vec![
            thread(1, 0, 0, u32::MAX - 1),
            thread(2, SECOND, 0, 5),
            thread(3, 0, 0, 7),
        ];
        let mut after = process(100, 1, "app.exe", 0, 0);
        after.threads = vec![
            // Switched 3 times (the counter wrapped), no time.
            thread(1, 0, 0, 1),
            thread(2, 2 * SECOND, SECOND, 5),
            // Idle: left out.
            thread(3, 0, 0, 7),
            // Started in between.
            thread(4, 0, SECOND / 2, 2),
        ];
        let cpu = app_cpu(
            &reading(vec![before]),
            &reading(vec![after]),
            &[],
            Duration::from_secs(1),
            2,
        );
        let p = &cpu.processes[0];
        let tids: Vec<u32> = p.threads.iter().map(|t| t.tid).collect();
        assert_eq!(tids, [2, 4, 1]);
        assert_eq!(p.threads[0].user, 0.5);
        assert_eq!(p.threads[0].kernel, 0.5);
        assert_eq!(p.threads[2].context_switches, 3.);
        assert_eq!(p.usage.context_switches, 5.);
    }

    #[test]
    fn interrupts_dpcs_and_unattributed_time_are_shares_of_processor_time() {
        let previous = CpuReading::default();
        let current = CpuReading {
            // 0.1 of 1 processor-second in processes.
            processes: vec![process(100, 1, "app.exe", SECOND / 10, 0)],
            system: SystemTimes {
                idle: 60,
                kernel: 80,
                user: 20,
                dpc: 5,
                interrupt: 2,
            },
        };
        let cpu = app_cpu(&previous, &current, &[], Duration::from_secs(1), 1);
        assert_eq!(cpu.system.busy, 0.4);
        assert_eq!(cpu.system.dpc, 0.05);
        assert_eq!(cpu.system.interrupt, 0.02);
        assert!((cpu.system.unattributed - 0.23).abs() < 1e-9);
    }

    fn exited(
        pid: u32,
        parent: u32,
        counted: ProcessCounters,
        last: ProcessCounters,
        estimated: bool,
    ) -> ExitedProcess {
        ExitedProcess {
            info: ProcessInfo {
                pid,
                name: "helper.exe".into(),
                parent_pid: parent,
                create_time: u64::from(pid) * 10,
                ..Default::default()
            },
            counted,
            last,
            exit: ExitInfo {
                time: 1,
                code: Some(0),
                estimated,
            },
        }
    }

    #[test]
    fn exited_processes_count_until_their_end_and_join_their_app() {
        let app = process(100, 1, "app.exe", 0, 0);
        let counted = ProcessCounters {
            user_time: SECOND,
            ..Default::default()
        };
        let last = ProcessCounters {
            user_time: 2 * SECOND,
            kernel_time: SECOND,
            ..Default::default()
        };
        let gone = [
            // Seen at the previous reading: counted from there.
            exited(101, 100, counted, last, false),
            // Already counted in an earlier interval: listed, adds nothing.
            exited(102, 100, last, last, false),
        ];
        let cpu = app_cpu(
            &reading(vec![app.clone()]),
            &reading(vec![app]),
            &gone,
            Duration::from_secs(1),
            2,
        );
        assert_eq!(cpu.apps.len(), 1, "exited helpers stay in their app");
        let app = &cpu.apps[0];
        assert!(!app.exited, "the app itself runs");
        assert_eq!(app.processes.len(), 3);
        assert_eq!(cpu.processes[0].usage.user, 0.5);
        assert_eq!(cpu.processes[0].usage.kernel, 0.5);
        assert!(cpu.processes[0].exit.is_some());
        assert_eq!(cpu.processes[1].usage.total(), 0.);
        assert_eq!(app.usage.total(), 1.0);
    }

    #[test]
    fn cycles_of_processes_seen_only_at_exit_are_converted_with_the_running_ones_ratio() {
        // Running: 1 s of processor time for 2e9 cycles.
        let mut before = process(100, 1, "app.exe", 0, 0);
        before.counters.cycles = 1_000_000_000;
        let mut after = process(100, 1, "app.exe", SECOND, 0);
        after.counters.cycles = 3_000_000_000;
        let last = ProcessCounters {
            cycles: 1_000_000_000,
            read_operations: 8,
            ..Default::default()
        };
        let cpu = app_cpu(
            &reading(vec![before]),
            &reading(vec![after]),
            &[exited(500, 4242, ProcessCounters::default(), last, true)],
            Duration::from_secs(1),
            2,
        );
        let gone = cpu.processes.iter().find(|p| p.pid == 500).expect("listed");
        // 1e9 cycles = 0.5 s of 2 processor-seconds.
        assert_eq!(gone.usage.estimated, 0.25);
        assert_eq!((gone.usage.user, gone.usage.kernel), (0., 0.));
        assert_eq!(gone.usage.reads, 8.);
        let own_app = cpu
            .apps
            .iter()
            .find(|a| a.processes.iter().any(|&i| cpu.processes[i].pid == 500))
            .expect("grouped");
        assert!(
            own_app.exited,
            "its parent is unknown: an app of its own, exited"
        );
        assert_eq!(own_app.usage.kernel_part(), None);
    }

    #[test]
    fn a_running_process_that_reused_an_exited_pid_keeps_its_children() {
        let parent = process(100, 1, "new.exe", 0, 0);
        let mut child = process(300, 100, "child.exe", 0, 0);
        child.info.create_time = 5000;
        // The exited process had PID 100 too; the child must find the running
        // process as its parent.
        let mut gone = exited(
            100,
            1,
            ProcessCounters::default(),
            ProcessCounters::default(),
            false,
        );
        gone.info.name = "old.exe".into();
        let current = reading(vec![parent, child]);
        let cpu = app_cpu(
            &current.clone(),
            &current,
            &[gone],
            Duration::from_secs(1),
            1,
        );
        let child_app = cpu
            .apps
            .iter()
            .find(|a| a.processes.iter().any(|&i| cpu.processes[i].pid == 300))
            .expect("grouped");
        assert!(child_app
            .processes
            .iter()
            .any(|&i| cpu.processes[i].name == "new.exe" && cpu.processes[i].exit.is_none()));
    }

    #[test]
    fn formats() {
        assert_eq!(format_share(0.), "0%");
        assert_eq!(format_share(0.0001), "<0.1%");
        assert_eq!(format_share(0.1234), "12.3%");
        assert_eq!(format_rate(0.2), "<1");
        assert_eq!(format_rate(1234.4), "1,234");
        assert_eq!(format_cores(0.), "0");
        assert_eq!(format_cores(0.001), "<0.01");
        assert_eq!(format_cores(0.924), "0.92");
        assert_eq!(
            format_cpu_time(Duration::from_secs(3 * 3600 + 7)),
            "3:00:07"
        );
        assert_eq!(thread_state(2, 0), "Running");
        assert_eq!(thread_state(5, 9), "Waiting: page in");
        assert_eq!(thread_state(5, 200), "Waiting");
    }
}
