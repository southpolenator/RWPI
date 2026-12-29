//! Disk data model: physical disks, their volumes and activity, the Disk view's
//! chart history, and physical disk I/O per process.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::model::history::{History, Timed};
use crate::model::memory::format_bytes;
use crate::model::process_map::ProcessId;

/// What a disk stores data on.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum DiskKind {
    /// No seek penalty: flash (NVMe, SATA SSD, eMMC).
    Ssd,
    /// Seek penalty: spinning platters.
    Hdd,
}

impl DiskKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ssd => "SSD",
            Self::Hdd => "HDD",
        }
    }
}

/// A volume (drive letter or mount point) and its space.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Volume {
    /// "C:\".
    pub path: String,
    pub label: String,
    pub file_system: String,
    pub size: u64,
    pub free: u64,
}

impl Volume {
    pub fn used(&self) -> u64 {
        self.size.saturating_sub(self.free)
    }
}

/// A physical disk as Windows describes it; changes only when disks or volumes
/// come and go.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct DiskInfo {
    /// `\\.\PhysicalDrive<number>`; PDH names its instance "<number> C: D:".
    pub number: u32,
    pub model: String,
    pub kind: Option<DiskKind>,
    /// "NVMe", "SATA", "USB", …
    pub bus: Option<String>,
    pub size: u64,
    pub removable: bool,
    /// Its volumes with a drive letter or mount point.
    pub volumes: Vec<Volume>,
}

impl DiskInfo {
    /// "Disk 0 (C: D:)".
    pub fn name(&self) -> String {
        let letters: Vec<&str> = self
            .volumes
            .iter()
            .map(|v| v.path.trim_end_matches('\\'))
            .collect();
        if letters.is_empty() {
            format!("Disk {}", self.number)
        } else {
            format!("Disk {} ({})", self.number, letters.join(" "))
        }
    }
}

/// What a disk did between two readings.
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
pub struct DiskUse {
    pub number: u32,
    /// Share of the time the disk was busy, 0–100 % (Task Manager's "Active time").
    pub active: f32,
    /// Bytes per second.
    pub read: f64,
    pub write: f64,
    /// Operations per second.
    pub reads: f64,
    pub writes: f64,
    /// Average time an operation took, in seconds.
    pub response: f64,
    /// Operations waiting or in progress when read.
    pub queue: f64,
}

/// What the Disk view's charts and the toolbar's tab need, all cheap to read (PDH
/// counters), so it is sampled even while the view is hidden.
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
pub struct DiskUsage {
    /// Every physical disk, by number.
    pub disks: Vec<DiskUse>,
}

impl DiskUsage {
    /// The busiest disk's active time, as Task Manager shows per disk.
    pub fn busiest(&self) -> Option<f32> {
        self.disks.iter().map(|d| d.active).reduce(f32::max)
    }

    /// Bytes per second read and written over all disks.
    pub fn total(&self) -> (f64, f64) {
        self.disks
            .iter()
            .fold((0., 0.), |(r, w), d| (r + d.read, w + d.write))
    }

    pub fn disk(&self, number: u32) -> Option<&DiskUse> {
        self.disks.iter().find(|d| d.number == number)
    }
}

/// A full reading: the disks with their description and volumes.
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
pub struct DiskSample {
    /// By number; a disk without a description (it could not be opened) is
    /// still listed with its activity.
    pub disks: Vec<(Option<DiskInfo>, DiskUse)>,
    pub usage: DiskUsage,
}

/// Disk use at one moment: a point of the Disk view's charts.
#[derive(Debug, Clone, PartialEq)]
pub struct DiskUsePoint {
    pub at: Instant,
    pub interval: Duration,
    pub usage: DiskUsage,
}

impl Timed for DiskUsePoint {
    fn at(&self) -> Instant {
        self.at
    }

    fn interval(&self) -> Duration {
        self.interval
    }
}

pub type DiskHistory = History<DiskUsePoint>;

/// The top of a throughput chart in bytes per second: a power of two at least
/// `bytes` and at least 64 KB/s, so the quarter lines fall on round binary
/// amounts ("256 KB/s", "1.0 MB/s") and an idle disk does not magnify noise.
pub fn chart_scale(bytes: f64) -> u64 {
    const MIN: u64 = 64 * 1024;
    if !bytes.is_finite() || bytes <= MIN as f64 {
        return MIN;
    }
    let mut scale = MIN;
    while (scale as f64) < bytes {
        match scale.checked_mul(2) {
            Some(next) => scale = next,
            None => return u64::MAX,
        }
    }
    scale
}

/// Bytes per second: "0 B/s", "12.3 MB/s".
pub fn format_rate(bytes: f64) -> String {
    format!("{}/s", format_bytes(bytes.max(0.).round() as u64))
}

/// A response time: "0.4 ms", "12 ms", "1.2 s".
pub fn format_response(seconds: f64) -> String {
    let ms = seconds * 1000.;
    if ms < 10. {
        format!("{ms:.1} ms")
    } else if ms < 1000. {
        format!("{ms:.0} ms")
    } else {
        format!("{seconds:.1} s")
    }
}

/// Counters for a single path. Paging and non-cached are independent flags,
/// so their byte counts can overlap. Ordinary requests have neither flag.
#[derive(
    Debug, Default, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize,
)]
pub struct FileStats {
    pub bytes: DiskBytes,
    pub paging: DiskBytes,
    pub non_cached: DiskBytes,
    pub ordinary: DiskBytes,
    pub flushes: u64,
    /// Only completed disk transfers have a physical device and response time.
    pub disk: Option<u32>,
    pub priority: Option<u8>,
    pub reads: u64,
    pub writes: u64,
    pub response_ns: u64,
    pub timed: u64,
    /// Latest request in event time, even if a name was resolved out of order.
    pub last: Option<FileRequest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct FileRequest {
    pub stamp: i64,
    pub tid: Option<u32>,
    /// Flush requests have no byte offset.
    pub offset: Option<u64>,
}

impl FileStats {
    pub fn response_seconds(&self) -> Option<f64> {
        (self.timed > 0).then(|| self.response_ns as f64 / self.timed as f64 / 1e9)
    }

    pub fn average_size(&self) -> Option<u64> {
        self.bytes.total().checked_div(self.reads + self.writes)
    }

    pub fn add(&mut self, other: Self) {
        self.bytes.add(other.bytes);
        self.paging.add(other.paging);
        self.non_cached.add(other.non_cached);
        self.ordinary.add(other.ordinary);
        self.flushes += other.flushes;
        self.disk = other.disk;
        self.reads += other.reads;
        self.writes += other.writes;
        self.response_ns = self.response_ns.saturating_add(other.response_ns);
        self.timed += other.timed;
        if other.last.map(|r| r.stamp) >= self.last.map(|r| r.stamp) {
            self.last = other.last;
            self.priority = other.priority;
        }
    }
}

/// File I/O by issuing PID and path. Empty paths are final unknowns.
/// Pending requests are also displayed as unknown until they acquire a name.
#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct FileIo {
    pub processes: HashMap<u32, HashMap<String, FileStats>>,
    /// Unresolved requests, separate from processes until named or expired.
    /// The second key is an opaque, short-lived ID assigned by the collector.
    pub pending: HashMap<(u32, u64, Option<u32>), FileStats>,
    pub physical: HashMap<(u32, u32), HashMap<String, FileStats>>,
    /// Drive path to original NT name, populated by the interactive worker.
    pub originals: HashMap<String, String>,
    pub lost_events: u64,
    pub lost_buffers: u64,
    pub interrupted: bool,
    pub disk_unavailable: bool,
    physical_rows: usize,
    pub resolved: HashMap<u64, String>,
    pub truncated: bool,
    rows: usize,
}

impl FileIo {
    // A client may stop draining while other subscribers keep the trace alive.
    pub const MAX_ROWS: usize = 16_384;

    pub fn incomplete(&self) -> bool {
        self.interrupted || self.lost_events != 0 || self.lost_buffers != 0
    }

    pub fn named(&self) -> impl Iterator<Item = (u32, &String, FileStats)> {
        self.processes
            .iter()
            .map(|(&pid, paths)| (pid, paths))
            .chain(self.physical.iter().map(|(&(pid, _), paths)| (pid, paths)))
            .flat_map(|(pid, paths)| paths.iter().map(move |(path, &stats)| (pid, path, stats)))
    }

    pub(crate) fn defer(&mut self, pid: u32, id: u64, stats: FileStats) {
        if let Some(total) = self.pending.get_mut(&(pid, id, stats.disk)) {
            total.add(stats);
        } else if self.pending.len() < Self::MAX_ROWS {
            self.pending.insert((pid, id, stats.disk), stats);
        } else {
            self.record(pid, "", stats);
        }
    }

    pub(crate) fn record(&mut self, pid: u32, path: &str, stats: FileStats) {
        if let Some(disk) = stats.disk {
            if let Some(total) = self
                .physical
                .get_mut(&(pid, disk))
                .and_then(|p| p.get_mut(path))
            {
                total.add(stats);
            } else if self.physical_rows < Self::MAX_ROWS {
                self.physical
                    .entry((pid, disk))
                    .or_default()
                    .insert(path.to_owned(), stats);
                self.physical_rows += 1;
            } else {
                self.truncated = true;
            }
            return;
        }
        if let Some(total) = self
            .processes
            .get_mut(&pid)
            .and_then(|files| files.get_mut(path))
        {
            total.add(stats);
        } else if self.rows < Self::MAX_ROWS {
            self.processes
                .entry(pid)
                .or_default()
                .insert(path.to_owned(), stats);
            self.rows += 1;
        } else {
            self.truncated = true;
        }
    }
}

/// Bytes read and written in a disk or file I/O sample.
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
pub struct DiskBytes {
    pub read: u64,
    pub written: u64,
}

impl DiskBytes {
    pub fn add(&mut self, other: DiskBytes) {
        self.read += other.read;
        self.written += other.written;
    }

    pub fn total(self) -> u64 {
        self.read + self.written
    }

    pub fn is_empty(self) -> bool {
        self.total() == 0
    }
}

/// Physical disk I/O per process instance between two readings, from the disk
/// event trace (elevated), which names the process that issued each I/O; PIDs
/// are resolved to instances as for network traffic.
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
pub struct AppsDisk {
    pub processes: HashMap<ProcessId, DiskBytes>,
    /// Time the counts cover.
    pub interval: Duration,
    /// I/O of PIDs not in the process list it was resolved with (processes
    /// that started and exited unseen).
    pub unattributed: DiskBytes,
}

impl AppsDisk {
    /// I/O by issuing PID over `interval`, resolved by `instance` (see
    /// [`crate::model::network::instance_of_pid`]).
    pub fn of(
        instance: impl Fn(u32) -> Option<ProcessId>,
        by_process: &HashMap<u32, DiskBytes>,
        interval: Duration,
    ) -> Self {
        let mut disk = Self {
            interval,
            ..Self::default()
        };
        for (&pid, &bytes) in by_process {
            match instance(pid) {
                Some(id) => disk.processes.entry(id).or_default().add(bytes),
                None => disk.unattributed.add(bytes),
            }
        }
        disk
    }

    /// The combined I/O of `processes`.
    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> DiskBytes {
        let mut sum = DiskBytes::default();
        for id in processes {
            if let Some(b) = self.processes.get(id) {
                sum.add(*b);
            }
        }
        sum
    }

    /// Bytes per second of `bytes` over the interval.
    pub fn rate(&self, bytes: u64) -> f64 {
        let seconds = self.interval.as_secs_f64();
        if seconds > 0. {
            bytes as f64 / seconds
        } else {
            0.
        }
    }
}

/// Physical disk I/O added up per process instance over a period, from the
/// trace's counts as they are read.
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
pub struct DiskPeriod {
    pub processes: HashMap<ProcessId, DiskBytes>,
    pub unattributed: DiskBytes,
    /// How long I/O was counted during the period.
    pub covered: Duration,
}

impl DiskPeriod {
    /// Adds a reading's I/O.
    pub fn add(&mut self, disk: &AppsDisk) {
        self.covered += disk.interval;
        self.unattributed.add(disk.unattributed);
        for (id, bytes) in &disk.processes {
            self.processes.entry(*id).or_default().add(*bytes);
        }
    }

    pub fn sum<'a>(&self, processes: impl IntoIterator<Item = &'a ProcessId>) -> DiskBytes {
        let mut sum = DiskBytes::default();
        for id in processes {
            if let Some(b) = self.processes.get(id) {
                sum.add(*b);
            }
        }
        sum
    }

    pub fn total(&self) -> DiskBytes {
        let mut total = self.unattributed;
        for b in self.processes.values() {
            total.add(*b);
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KB: u64 = 1024;

    #[test]
    fn chart_scale_is_a_power_of_two_of_at_least_64_kb() {
        assert_eq!(chart_scale(0.), 64 * KB);
        assert_eq!(chart_scale(f64::NAN), 64 * KB);
        assert_eq!(chart_scale(64. * 1024. + 1.), 128 * KB);
        assert_eq!(chart_scale(3_000_000.), 4 * KB * KB);
    }

    #[test]
    fn formats_rates_and_response_times() {
        assert_eq!(format_rate(0.), "0 B/s");
        assert_eq!(format_rate(1536.), "1.5 KB/s");
        assert_eq!(format_response(0.0004), "0.4 ms");
        assert_eq!(format_response(0.012), "12 ms");
        assert_eq!(format_response(1.25), "1.2 s");
    }

    #[test]
    fn file_row_limit_keeps_counting_existing_paths() {
        let mut io = FileIo::default();
        let read = FileStats {
            bytes: DiskBytes {
                read: 5,
                written: 0,
            },
            ..Default::default()
        };
        for i in 0..FileIo::MAX_ROWS {
            io.record(1, &i.to_string(), read);
        }
        assert!(!io.truncated);
        io.record(2, "excess", read);
        io.record(1, "0", read);
        assert!(io.truncated);
        assert!(!io.processes.contains_key(&2));
        assert_eq!(io.processes[&1]["0"].bytes.read, 10);
    }

    #[test]
    fn usage_totals_and_busiest() {
        let usage = DiskUsage {
            disks: vec![
                DiskUse {
                    number: 0,
                    active: 12.,
                    read: 100.,
                    write: 50.,
                    ..DiskUse::default()
                },
                DiskUse {
                    number: 1,
                    active: 40.,
                    read: 1.,
                    write: 2.,
                    ..DiskUse::default()
                },
            ],
        };
        assert_eq!(usage.busiest(), Some(40.));
        assert_eq!(usage.total(), (101., 52.));
        assert_eq!(usage.disk(1).map(|d| d.active), Some(40.));
        assert_eq!(DiskUsage::default().busiest(), None);
    }

    #[test]
    fn names_a_disk_by_its_volumes() {
        let mut info = DiskInfo {
            number: 1,
            ..DiskInfo::default()
        };
        assert_eq!(info.name(), "Disk 1");
        info.volumes = vec![
            Volume {
                path: "C:\\".into(),
                ..Volume::default()
            },
            Volume {
                path: "D:\\".into(),
                ..Volume::default()
            },
        ];
        assert_eq!(info.name(), "Disk 1 (C: D:)");
    }

    #[test]
    fn io_is_resolved_by_process_and_added_up_over_a_period() {
        let id = |pid| ProcessId {
            pid,
            create_time: 1,
        };
        let processes = [(id(7), true), (id(8), true)];
        let bytes = |read, written| DiskBytes { read, written };
        let by_process: HashMap<u32, DiskBytes> = [
            (7, bytes(4096, 8192)),
            (8, bytes(512, 512)),
            (999, bytes(1, 1)),
        ]
        .into();
        let disk = AppsDisk::of(
            crate::model::network::instance_of_pid(&processes),
            &by_process,
            Duration::from_secs(2),
        );
        assert_eq!(disk.processes[&id(7)], bytes(4096, 8192));
        assert_eq!(disk.unattributed, bytes(1, 1));
        assert_eq!(disk.sum(&[id(7), id(8)]).total(), 4096 + 8192 + 1024);
        assert_eq!(disk.rate(4096), 2048.);

        let mut period = DiskPeriod::default();
        period.add(&disk);
        period.add(&disk);
        assert_eq!(period.covered, Duration::from_secs(4));
        assert_eq!(period.sum(&[id(8)]), bytes(1024, 1024));
        assert_eq!(period.total().read, 2 * (4096 + 512 + 1));
    }
}
