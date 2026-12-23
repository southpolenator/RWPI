//! Per-application CPU use over a period chosen by the user (since the app
//! started, or since "clear"): what every process used between the reading at
//! its start and the latest one, processes that started and exited in between
//! included, as processor time and counts.

use std::time::Duration;

use crate::model::app_cpu::{AppsCpu, CpuUse, ExitInfo};
use crate::model::apps::{AppKind, Service};

/// Amounts used over a period: processor time in seconds, events as counts.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CpuTotals {
    pub user: f64,
    pub kernel: f64,
    /// Exited processes known only from cycles; not split into user and kernel.
    pub estimated: f64,
    pub context_switches: f64,
    pub page_faults: f64,
    pub hard_faults: f64,
    pub reads: f64,
    pub writes: f64,
    pub other_io: f64,
    /// Bytes read and written by read and write operations.
    pub read_bytes: f64,
    pub write_bytes: f64,
}

impl CpuTotals {
    /// Processor time in seconds.
    pub fn time(&self) -> f64 {
        self.user + self.kernel + self.estimated
    }

    pub fn io(&self) -> f64 {
        self.reads + self.writes + self.other_io
    }

    /// `usage` over `seconds` on `processors` logical processors.
    fn add(&mut self, usage: &CpuUse, seconds: f64, processors: f64) {
        let time = seconds * processors;
        self.user += usage.user * time;
        self.kernel += usage.kernel * time;
        self.estimated += usage.estimated * time;
        self.context_switches += usage.context_switches * seconds;
        self.page_faults += usage.page_faults * seconds;
        self.hard_faults += usage.hard_faults * seconds;
        self.reads += usage.reads * seconds;
        self.writes += usage.writes * seconds;
        self.other_io += usage.other_io * seconds;
        self.read_bytes += usage.read_bytes * seconds;
        self.write_bytes += usage.write_bytes * seconds;
    }

    pub fn sum(&mut self, other: &CpuTotals) {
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
    }
}

/// A process instance seen during the period.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProcessTotals {
    pub pid: u32,
    pub parent_pid: u32,
    pub create_time: u64,
    pub name: String,
    pub role: Option<String>,
    pub window_titles: Vec<String>,
    pub path: Option<String>,
    pub services: Option<Vec<Service>>,
    pub command_line: Option<String>,
    /// Key of its application in the latest sample it was in.
    pub app: String,
    pub totals: CpuTotals,
    /// It was not running at the start of the period.
    pub started: bool,
    pub exit: Option<ExitInfo>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppTotals {
    pub key: String,
    pub kind: AppKind,
    pub name: String,
    pub image: String,
    pub path: Option<String>,
    pub services: Vec<Service>,
    /// Indices into [`CpuPeriod::processes`].
    pub processes: Vec<usize>,
    pub totals: CpuTotals,
    /// Its processes that started, and that exited, during the period.
    pub started: usize,
    pub exited: usize,
}

impl AppTotals {
    /// Every process of it has exited.
    pub fn ended(&self) -> bool {
        self.exited == self.processes.len()
    }
}

/// CPU use over a period.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CpuPeriod {
    pub processes: Vec<ProcessTotals>,
    pub apps: Vec<AppTotals>,
    /// How long the period is.
    pub measured: Duration,
    pub logical_processors: usize,
}

impl CpuPeriod {
    /// The period `span` covers (what every process used from its start to its
    /// end, as [`crate::model::app_cpu::app_cpu`] computes it between those two
    /// readings), which started at `since` (FILETIME units): processes created
    /// later started during it.
    pub fn of(span: &AppsCpu, since: u64) -> Self {
        let seconds = span.interval.as_secs_f64();
        let processors = span.logical_processors.max(1) as f64;
        let mut processes = Vec::with_capacity(span.processes.len());
        let mut apps = Vec::with_capacity(span.apps.len());
        for app in &span.apps {
            let mut totals = AppTotals {
                key: app.key.clone(),
                kind: app.kind,
                name: app.name.clone(),
                image: app.image.clone(),
                path: app.path.clone(),
                services: app.services.clone(),
                ..Default::default()
            };
            for p in app.processes.iter().map(|&i| &span.processes[i]) {
                let mut used = CpuTotals::default();
                used.add(&p.usage, seconds, processors);
                let started = p.create_time > since;
                totals.totals.sum(&used);
                totals.started += usize::from(started);
                totals.exited += usize::from(p.exit.is_some());
                totals.processes.push(processes.len());
                processes.push(ProcessTotals {
                    pid: p.pid,
                    parent_pid: p.parent_pid,
                    create_time: p.create_time,
                    name: p.name.clone(),
                    role: p.role.clone(),
                    window_titles: p.window_titles.clone(),
                    path: p.path.clone(),
                    services: p.services.clone(),
                    command_line: p.command_line.clone(),
                    app: app.key.clone(),
                    totals: used,
                    started,
                    exit: p.exit,
                });
            }
            apps.push(totals);
        }
        Self {
            processes,
            apps,
            measured: span.interval,
            logical_processors: span.logical_processors,
        }
    }

    /// The application with key `key`.
    pub fn app(&self, key: &str) -> Option<&AppTotals> {
        self.apps.iter().find(|app| app.key == key)
    }

    /// `seconds` of processor time as a share of all processors' time over the
    /// period, 0–1.
    pub fn share(&self, seconds: f64) -> f64 {
        let capacity = self.measured.as_secs_f64() * self.logical_processors.max(1) as f64;
        if capacity > 0. {
            seconds / capacity
        } else {
            0.
        }
    }
}

/// "1 h 02 min", "4 min 07 s", "12 s", "0.2 s": how long a period is.
pub fn format_period(period: Duration) -> String {
    if period < Duration::from_secs(10) {
        return format!("{:.1} s", period.as_secs_f64());
    }
    let s = period.as_secs();
    match (s / 3600, s / 60 % 60, s % 60) {
        (0, 0, s) => format!("{s} s"),
        (0, m, s) => format!("{m} min {s:02} s"),
        (h, m, _) => format!("{h} h {m:02} min"),
    }
}

/// Processor time over a period: "12.3 s", "4 min 07 s".
pub fn format_seconds(seconds: f64) -> String {
    if seconds <= 0. {
        "0 s".into()
    } else if seconds < 0.05 {
        "<0.1 s".into()
    } else if seconds < 60. {
        format!("{seconds:.1} s")
    } else {
        format_period(Duration::from_secs_f64(seconds))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::app_cpu::{AppCpu, ProcessCpu};

    /// A period of `seconds` on 4 processors with one application of
    /// `processes`: (pid, share of all processors, context switches/s, exited);
    /// process `pid` was created at time `pid`.
    fn span(seconds: u64, processes: &[(u32, f64, f64, bool)]) -> AppsCpu {
        AppsCpu {
            processes: processes
                .iter()
                .map(|&(pid, share, switches, exited)| ProcessCpu {
                    pid,
                    create_time: u64::from(pid),
                    name: format!("p{pid}.exe"),
                    usage: CpuUse {
                        user: share,
                        context_switches: switches,
                        ..Default::default()
                    },
                    exit: exited.then(ExitInfo::default),
                    ..Default::default()
                })
                .collect(),
            apps: vec![AppCpu {
                key: "app:a".into(),
                name: "A".into(),
                processes: (0..processes.len()).collect(),
                ..Default::default()
            }],
            interval: Duration::from_secs(seconds),
            logical_processors: 4,
            ..Default::default()
        }
    }

    #[test]
    fn turns_shares_and_rates_into_time_and_counts() {
        // Started at time 1: process 1 ran then, process 2 started later and
        // exited.
        let period = CpuPeriod::of(&span(4, &[(1, 0.25, 10., false), (2, 0.5, 0., true)]), 1);
        assert_eq!(period.measured, Duration::from_secs(4));
        // A quarter of 4 processors for 4 s is 4 s of processor time.
        assert_eq!(period.processes[0].totals.user, 4.);
        assert_eq!(period.processes[0].totals.context_switches, 40.);
        assert!(!period.processes[0].started);
        assert!(period.processes[1].started);
        let app = period.app("app:a").expect("app");
        assert_eq!(app.name, "A");
        assert_eq!(app.totals.time(), 12.);
        assert_eq!((app.started, app.exited), (1, 1));
        assert!(!app.ended());
        // 12 s of 16 processor-seconds.
        assert_eq!(period.share(app.totals.time()), 0.75);
    }

    #[test]
    fn an_application_whose_processes_all_exited_has_ended() {
        let period = CpuPeriod::of(&span(1, &[(5, 0.1, 0., true)]), 0);
        assert!(period.app("app:a").is_some_and(AppTotals::ended));
    }

    #[test]
    fn formats_periods() {
        assert_eq!(format_period(Duration::from_millis(203)), "0.2 s");
        assert_eq!(format_period(Duration::from_secs(12)), "12 s");
        assert_eq!(format_period(Duration::from_secs(247)), "4 min 07 s");
        assert_eq!(format_period(Duration::from_secs(3720)), "1 h 02 min");
        assert_eq!(format_seconds(0.), "0 s");
        assert_eq!(format_seconds(12.34), "12.3 s");
        assert_eq!(format_seconds(247.), "4 min 07 s");
    }
}
