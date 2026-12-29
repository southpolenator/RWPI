//! Microsoft-Windows-Kernel-File on x64. In v1 IssuingThreadId follows the
//! pointers instead of occupying a pointer-sized slot before FileObject.

mod cache;
mod handles;

use super::{Consumer, Provider, Session, Split, EVENT_RECORD, GUID, TRACE_LEVEL_VERBOSE};
use crate::model::disk::{DiskBytes, FileIo, FileRequest, FileStats};
use cache::Cache;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};
use windows::Win32::System::Diagnostics::Etw::{
    EnableTraceEx2, FileIoGuid, EVENT_CONTROL_CODE_DISABLE_PROVIDER,
    EVENT_CONTROL_CODE_ENABLE_PROVIDER,
};

const KERNEL_FILE: GUID = GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289);
const KERNEL_RUNDOWN: GUID = GUID::from_u128(0x3b9c9951_3480_4220_9377_9c8e5184f5cd);
const FILENAME: u64 = 0x10;
// FileIO includes Close and Flush. Also request Create, Read and Write.
const KEYWORDS: u64 = FILENAME | 0x20 | 0x80 | 0x100 | 0x200;
const IRP_NOCACHE: u32 = 1;
const IRP_PAGING_IO: u32 = 2;

const RESOLUTION_WINDOW: Duration = Duration::from_secs(8);
const LOOKUP_INTERVAL: Duration = Duration::from_secs(3);
const MIN_BYTES: u64 = 64 * 1024;

pub(crate) struct FileEvents {
    session: Session<Counter>,
    started: Instant,
    checked: AtomicBool,
    fallback: Mutex<Option<(Instant, Session<Rundown>)>>,
    disk_enabled: bool,
}

struct Rundown(Weak<Counter>);

impl Consumer for Rundown {
    const RAW_TIMESTAMPS: bool = true;
    fn on_event(&self, record: &EVENT_RECORD) {
        if record.EventHeader.ProviderId == FileIoGuid
            && record.EventHeader.EventDescriptor.Opcode == 36
        {
            if let Some(counter) = self.0.upgrade() {
                counter.on_event(record);
            }
        }
    }
}

impl FileEvents {
    pub(crate) fn stopped(&self) -> bool {
        self.session.stopped()
    }

    fn fallback(&self) -> anyhow::Result<()> {
        let session = Session::start(
            "Rundown",
            &[],
            64,
            128,
            Rundown(Arc::downgrade(&self.session.consumer)),
        )?;
        // SAFETY: the consumer is open and its session lives through the call.
        super::check(
            unsafe {
                EnableTraceEx2(
                    session.session,
                    &KERNEL_RUNDOWN,
                    EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                    0,
                    FILENAME,
                    0,
                    500,
                    None,
                )
            },
            "dedicated filename rundown",
        )?;
        session.flush();
        *self.fallback.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((Instant::now(), session));
        Ok(())
    }

    pub(crate) fn start() -> anyhow::Result<Self> {
        let provider = Provider {
            guid: KERNEL_FILE,
            keywords: KEYWORDS,
            level: TRACE_LEVEL_VERBOSE as u8,
        };
        let mut frequency = 0;
        // SAFETY: the frequency output is writable for this call.
        unsafe { windows::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) }?;
        let session = Session::start(
            "Files",
            &[provider],
            64,
            128,
            Counter {
                frequency: frequency as u64,
                ..Default::default()
            },
        )?;
        // Keep the two streams on the same clock and consumer. Failure of
        // the optional disk provider must leave file requests available.
        // SAFETY: this session is live and the provider GUID is constant.
        let status = unsafe {
            EnableTraceEx2(
                session.session,
                &super::KERNEL_DISK,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                super::TRACE_LEVEL_INFORMATION as u8,
                super::KEYWORD_DISK_IO,
                0,
                500,
                None,
            )
        };
        let disk_enabled = super::check(status, "physical disk activity")
            .inspect_err(|e| tracing::warn!("{e:#}"))
            .is_ok();
        let files = Self {
            session,
            started: Instant::now(),
            checked: AtomicBool::new(false),
            fallback: Mutex::default(),
            disk_enabled,
        };
        files.request_names(false);
        Ok(files)
    }

    // Only request the snapshot after OpenTrace. A bounded provider timeout
    // waits for the callback, but delivery by ProcessTrace is still asynchronous.
    fn request_names(&self, retry: bool) {
        let configure = |action| {
            // SAFETY: the session stays live during the call and the GUID is constant.
            let status = unsafe {
                EnableTraceEx2(
                    self.session.session,
                    &KERNEL_RUNDOWN,
                    action,
                    0,
                    FILENAME,
                    0,
                    500,
                    None,
                )
            };
            super::check(status, "file name rundown")
        };
        if retry {
            let _ = configure(EVENT_CONTROL_CODE_DISABLE_PROVIDER.0);
        }
        if let Err(e) = configure(EVENT_CONTROL_CODE_ENABLE_PROVIDER.0) {
            tracing::debug!("file name rundown unavailable: {e:#}");
        }
    }

    pub(crate) fn take(&self, cut: bool) -> [FileIo; 2] {
        if self.stopped() {
            // Only drain buffered activity. A new session will request names.
            let mut batches = self.session.consumer.take(cut);
            batches[1].interrupted = true;
            batches[1].disk_unavailable = !self.disk_enabled;
            return batches;
        }
        let [lost_events, lost_buffers] = self.session.flush();
        {
            let mut fallback = self.fallback.lock().unwrap_or_else(PoisonError::into_inner);
            if fallback
                .as_ref()
                .is_some_and(|(started, _)| started.elapsed() >= Duration::from_secs(2))
            {
                fallback.take();
            }
        }
        let counter = &self.session.consumer;
        if self.started.elapsed() >= Duration::from_secs(2)
            && !self.checked.swap(true, Ordering::Relaxed)
        {
            let empty = counter
                .names
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .rundown
                == 0;
            if empty {
                if let Err(e) = self.fallback() {
                    tracing::debug!("dedicated filename rundown failed: {e:#}, retrying in place");
                    self.request_names(true);
                }
            }
        }
        let mut io = counter.take(cut);
        io[1].lost_events = lost_events.into();
        io[1].lost_buffers = lost_buffers.into();
        io[1].disk_unavailable = !self.disk_enabled;
        let targets = counter
            .names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .targets(Instant::now());
        if !targets.is_empty() {
            handles::resolve(std::sync::Arc::downgrade(counter), targets);
        }
        io
    }
}

#[derive(Default)]
struct Counter {
    frequency: u64,
    names: Mutex<Names>,
    counts: Split<FileIo>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Lookup {
    Key(u64),
    Object(u64),
}

impl Lookup {
    fn new(key: u64, object: u64) -> Option<Self> {
        if key != 0 {
            Some(Self::Key(key))
        } else if object != 0 {
            Some(Self::Object(object))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy)]
struct Target {
    lookup: Lookup,
    id: u64,
    object: u64,
    pid: u32,
}

struct Missing {
    target: Target,
    since: Instant,
    bytes: u64,
    attempted: bool,
}

enum NameEvent {
    Create,
    Delete,
    Rundown,
}

#[derive(Default)]
struct Names {
    keys: Cache<262_144>,
    objects: Cache<65_536>,
    // Some live opens only supply a path with Create. A request links
    // that open to the identifier on subsequent disk completions.
    disk_opens: Cache<65_536>,
    missing: HashMap<Lookup, Missing>,
    answers: HashMap<u64, String>,
    last_scan: Option<Instant>,
    rundown: u64,
    matched: u64,
    misses: u64,
    recovered: u64,
}

impl Names {
    fn defer(&mut self, lookup: Lookup, object: u64, pid: u32, bytes: u64) -> Option<u64> {
        if self.missing.len() >= FileIo::MAX_ROWS && !self.missing.contains_key(&lookup) {
            return None;
        }
        let missing = self.missing.entry(lookup).or_insert_with(|| {
            // Keep IDs distinct across simultaneous hosts (UI and service)
            // and across trace restarts within either process.
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let id = (u64::from(std::process::id()) << 32) | (serial & 0xffff_ffff);
            Missing {
                target: Target {
                    lookup,
                    id,
                    object,
                    pid,
                },
                since: Instant::now(),
                bytes: 0,
                attempted: false,
            }
        });
        if missing.target.object == 0 && object != 0 {
            missing.target.object = object;
            missing.target.pid = pid;
        }
        missing.bytes = missing.bytes.saturating_add(bytes);
        Some(missing.target.id)
    }

    fn settle(&mut self, lookup: Lookup, path: &str) {
        if let Some(missing) = self.missing.remove(&lookup) {
            if missing.since.elapsed() < RESOLUTION_WINDOW && self.answers.len() < FileIo::MAX_ROWS
            {
                self.answers.insert(missing.target.id, path.to_owned());
            }
        }
    }

    fn close(&mut self, object: u64, key: u64) {
        self.objects.remove(object);
        self.disk_opens.remove(key);
        self.settle(Lookup::Object(object), "");
        if let Some(missing) = self.missing.get_mut(&Lookup::Key(key)) {
            if missing.target.object == object {
                // Further rundown can still identify the key, but a duplicate
                // obtained for this open must never name a recycled object.
                missing.target.object = 0;
            }
        }
    }

    fn targets(&mut self, now: Instant) -> Vec<Target> {
        if self
            .last_scan
            .is_some_and(|t| now.duration_since(t) < LOOKUP_INTERVAL)
        {
            return Vec::new();
        }
        let mut candidates: Vec<_> = self
            .missing
            .values_mut()
            .filter(|m| !m.attempted && m.target.object != 0 && m.bytes >= MIN_BYTES)
            .collect();
        candidates.sort_unstable_by_key(|m| std::cmp::Reverse(m.bytes));
        candidates.truncate(16);
        if !candidates.is_empty() {
            self.last_scan = Some(now);
        }
        candidates
            .into_iter()
            .map(|m| {
                m.attempted = true;
                m.target
            })
            .collect()
    }

    fn recovered(&mut self, target: Target, path: String) {
        let Some(current) = self.missing.get(&target.lookup) else {
            return;
        };
        if current.target.id != target.id
            || current.target.object != target.object
            || current.since.elapsed() >= RESOLUTION_WINDOW
            || path.is_empty()
        {
            return;
        }
        self.recovered += 1;
        self.settle(target.lookup, &path);
        match target.lookup {
            Lookup::Key(key) => self.keys.insert(key, path, true),
            Lookup::Object(object) => self.objects.insert(object, path, true),
        }
    }
}

fn pointer(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn filename(data: &[u8]) -> String {
    let wide: Vec<_> = data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|&c| c != 0)
        .collect();
    String::from_utf16_lossy(&wide)
}

impl Counter {
    fn take(&self, cut: bool) -> [FileIo; 2] {
        let (mut batches, answers) = {
            let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
            let now = Instant::now();
            names
                .missing
                .retain(|_, m| now.duration_since(m.since) < RESOLUTION_WINDOW);
            tracing::debug!(
                rundown = names.rundown,
                keys = names.keys.len(),
                objects = names.objects.len(),
                key_evictions = names.keys.evictions,
                object_evictions = names.objects.evictions,
                matched = names.matched,
                misses = names.misses,
                pending = names.missing.len(),
                handle_matches = names.recovered,
                "file name coverage"
            );
            let batches = if cut {
                self.counts.cut()
            } else {
                self.counts.take()
            };
            (batches, std::mem::take(&mut names.answers))
        };
        // A resolution can apply to either side of a cut. Only a subscriber
        // that actually received the ID can use it for an earlier interval.
        if !answers.is_empty() {
            for io in &mut batches {
                for ((pid, id, _), stats) in std::mem::take(&mut io.pending) {
                    if let Some(path) = answers.get(&id) {
                        io.record(pid, path, stats);
                    } else {
                        io.defer(pid, id, stats);
                    }
                }
            }
            batches[1].resolved = answers;
        }
        batches
    }

    fn name(&self, data: &[u8], event: NameEvent) -> Option<()> {
        let key = pointer(data, 0)?;
        if key == 0 {
            return None;
        }
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        if matches!(event, NameEvent::Delete) {
            names.keys.remove(key);
            names.disk_opens.remove(key);
            names.settle(Lookup::Key(key), "");
            return Some(());
        }
        let path = filename(data.get(8..)?);
        let rundown = matches!(event, NameEvent::Rundown);
        if rundown {
            if path.is_empty() {
                return None;
            }
            names.rundown += 1;
            if names.keys.contains(key) {
                return Some(());
            }
        }
        let active = !rundown || names.missing.contains_key(&Lookup::Key(key));
        names.settle(Lookup::Key(key), &path);
        names.keys.insert(key, path, active);
        Some(())
    }

    // Kernel-Disk v0 on x64 carries the filename key at offset 24, the
    // issuing PID in the header and completion latency in QPC ticks.
    fn disk_event(&self, id: u16, version: u8, data: &[u8], pid: u32, stamp: i64) -> Option<()> {
        if version != 0 || !matches!(id, super::DISK_READ | super::DISK_WRITE) {
            return None;
        }
        let disk = word(data, 0)?;
        let flags = word(data, 4)?;
        let size = u64::from(word(data, 8)?);
        if size == 0 {
            return None;
        }
        let key = pointer(data, 24)?;
        let ticks = pointer(data, 40)?;
        let read = id == super::DISK_READ;
        let ns = (u128::from(ticks) * 1_000_000_000)
            .checked_div(u128::from(self.frequency))
            .and_then(|v| u64::try_from(v).ok());
        let stats = FileStats {
            bytes: if read {
                DiskBytes {
                    read: size,
                    written: 0,
                }
            } else {
                DiskBytes {
                    read: 0,
                    written: size,
                }
            },
            disk: Some(disk),
            priority: match (flags >> 17) & 7 {
                0 => Some(2),
                n @ 1..=5 => Some((n - 1) as u8),
                _ => None,
            },
            reads: u64::from(read),
            writes: u64::from(!read),
            response_ns: ns.unwrap_or_default(),
            timed: u64::from(ns.is_some()),
            last: Some(FileRequest {
                stamp,
                tid: None,
                offset: Some(pointer(data, 16)?),
            }),
            ..Default::default()
        };
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        let Names {
            keys,
            objects,
            disk_opens,
            matched,
            ..
        } = &mut *names;
        if let Some(path) = keys
            .get(key)
            .or_else(|| objects.get(key))
            .or_else(|| disk_opens.get(key))
        {
            *matched += 1;
            self.counts.add(stamp, |io| io.record(pid, path, stats));
        } else {
            names.misses += 1;
            // A disk key is not a process handle. Only a file request can
            // supply the corresponding open for the background resolver.
            let id = Lookup::new(key, 0).and_then(|lookup| names.defer(lookup, 0, pid, size));
            self.counts.add(stamp, |io| match id {
                Some(id) => io.defer(pid, id, stats),
                None => io.record(pid, "", stats),
            });
        }
        Some(())
    }

    fn event(&self, id: u16, version: u8, data: &[u8], pid: u32, stamp: i64) -> Option<()> {
        let object = match version {
            0 => 16,
            1 => 8,
            _ => return None,
        };
        match id {
            10 => return self.name(data, NameEvent::Create),
            11 => return self.name(data, NameEvent::Delete),
            12 => {
                let path = if version == 0 { 36 } else { 32 };
                let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
                let file = pointer(data, object)?;
                names.settle(Lookup::Object(file), "");
                names
                    .objects
                    .insert(file, filename(data.get(path..)?), true);
            }
            14 => {
                let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
                names.close(pointer(data, object)?, pointer(data, object + 8)?);
            }
            15 | 16 | 21 => {
                // Read and Write have a leading ByteOffset. Flush starts at the IRP.
                let base = if id == 21 { 0 } else { 8 };
                let file = pointer(data, base + object)?;
                let key = pointer(data, base + object + 8)?;
                let tid = if version == 0 {
                    u32::try_from(pointer(data, base + 8)?).ok()
                } else {
                    Some(word(data, base + 24)?)
                };
                let mut stats = FileStats::default();
                let offset = if id == 21 {
                    stats.flushes = 1;
                    None
                } else {
                    let at = if version == 0 { 40 } else { 36 };
                    let size = u64::from(word(data, at)?);
                    let flags = word(data, at + 4)?;
                    if size == 0 {
                        return None;
                    }
                    stats.reads = u64::from(id == 15);
                    stats.writes = u64::from(id == 16);
                    stats.bytes = if id == 15 {
                        DiskBytes {
                            read: size,
                            written: 0,
                        }
                    } else {
                        DiskBytes {
                            read: 0,
                            written: size,
                        }
                    };
                    if flags & IRP_PAGING_IO != 0 {
                        stats.paging = stats.bytes;
                    }
                    if flags & IRP_NOCACHE != 0 {
                        stats.non_cached = stats.bytes;
                    }
                    if flags & (IRP_NOCACHE | IRP_PAGING_IO) == 0 {
                        stats.ordinary = stats.bytes;
                    }
                    // Negative sentinel offsets do not identify a file position.
                    pointer(data, 0).filter(|&offset| offset <= i64::MAX as u64)
                };
                stats.last = Some(FileRequest {
                    stamp,
                    tid: tid.filter(|&id| id != 0 && id != u32::MAX),
                    offset,
                });
                let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
                if key != 0 && !names.keys.contains(key) && !names.disk_opens.contains(key) {
                    if let Some(path) = names.objects.get(file).map(str::to_owned) {
                        names.settle(Lookup::Key(key), &path);
                        names.disk_opens.insert(key, path, true);
                    }
                }
                let Names {
                    objects,
                    keys,
                    matched,
                    ..
                } = &mut *names;
                if let Some(path) = objects.get(file).or_else(|| keys.get(key)) {
                    *matched += 1;
                    self.counts.add(stamp, |io| io.record(pid, path, stats));
                } else {
                    names.misses += 1;
                    let id = Lookup::new(key, file)
                        .and_then(|lookup| names.defer(lookup, file, pid, stats.bytes.total()));
                    self.counts.add(stamp, |io| match id {
                        Some(id) => io.defer(pid, id, stats),
                        None => io.record(pid, "", stats),
                    });
                }
            }
            _ => return None,
        }
        Some(())
    }
}

impl Consumer for Counter {
    const RAW_TIMESTAMPS: bool = true;

    fn on_event(&self, record: &EVENT_RECORD) {
        let header = &record.EventHeader;
        let event = header.EventDescriptor;
        let rundown = header.ProviderId == FileIoGuid && event.Opcode == 36;
        let disk = header.ProviderId == super::KERNEL_DISK;
        if record.UserData.is_null()
            || !(disk
                || rundown
                || (header.ProviderId == KERNEL_FILE && matches!(event.Id, 10..=12 | 14..=16 | 21)))
        {
            return;
        }
        // SAFETY: ETW keeps UserDataLength bytes at UserData valid during this callback.
        let data = unsafe {
            std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength.into())
        };
        if disk {
            self.disk_event(
                event.Id,
                event.Version,
                data,
                header.ProcessId,
                header.TimeStamp,
            );
        } else if rundown {
            self.name(data, NameEvent::Rundown);
        } else {
            self.event(
                event.Id,
                event.Version,
                data,
                header.ProcessId,
                header.TimeStamp,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(key: u64, path: &str) -> Vec<u8> {
        let mut data = key.to_le_bytes().to_vec();
        data.extend(path.encode_utf16().flat_map(u16::to_le_bytes));
        data
    }

    fn request(version: u8, flush: bool, flags: u32) -> Vec<u8> {
        let mut data = Vec::new();
        if !flush {
            data.extend((1u64 << 40).to_le_bytes());
        }
        data.extend(1u64.to_le_bytes());
        if version == 0 {
            data.extend(42u64.to_le_bytes());
        }
        data.extend(7u64.to_le_bytes());
        data.extend(9u64.to_le_bytes());
        if version == 1 {
            data.extend(42u32.to_le_bytes());
        }
        if !flush {
            data.extend(65537u32.to_le_bytes());
            data.extend(flags.to_le_bytes());
        }
        data
    }

    #[test]
    fn disk_key_learned_from_live_open_expires_on_close() {
        let c = Counter::default();
        let mut open = vec![0; 32];
        open[8] = 7;
        open.extend("input".encode_utf16().flat_map(u16::to_le_bytes));
        let mut completion = [0; 48];
        completion[8] = 128;
        completion[24] = 9;
        c.event(12, 1, &open, 42, 0).unwrap();
        c.event(15, 1, &request(1, false, 0), 42, 1).unwrap();
        c.disk_event(10, 0, &completion, 4, 2).unwrap();
        let [_, first] = c.take(false);
        assert_eq!(first.physical[&(4, 0)]["input"].bytes.read, 128);
        c.event(14, 1, &request(1, true, 0), 42, 3).unwrap();
        c.disk_event(10, 0, &completion, 4, 4).unwrap();
        let [_, second] = c.take(false);
        assert!(second.physical.is_empty());
        assert_eq!(second.pending.len(), 1);
    }

    #[test]
    fn disk_completions_keep_device_latency_priority_and_requests_separate() {
        let c = Counter {
            frequency: 10_000_000,
            ..Default::default()
        };
        c.name(&name(9, "video.mp4"), NameEvent::Rundown).unwrap();
        c.event(15, 1, &request(1, false, 0), 42, 0).unwrap();
        let mut data = [0u8; 48];
        data[0] = 3;
        data[4..8].copy_from_slice(&(4u32 << 17).to_le_bytes());
        data[8..12].copy_from_slice(&4096u32.to_le_bytes());
        data[24] = 9;
        data[40..48].copy_from_slice(&20000u64.to_le_bytes());
        c.disk_event(10, 0, &data, 42, 2).unwrap();
        data[40..48].copy_from_slice(&40000u64.to_le_bytes());
        data[4..8].fill(0);
        c.disk_event(11, 0, &data, 42, 1).unwrap();
        data[0] = 4;
        c.disk_event(11, 0, &data, 42, 3).unwrap();
        assert!(c.disk_event(10, 0, &data[..47], 42, 4).is_none());
        let [_, io] = c.take(false);
        let stats = io.physical[&(42, 3)]["video.mp4"];
        assert_eq!(stats.priority, Some(3));
        assert_eq!(stats.response_seconds(), Some(0.003));
        assert_eq!(stats.average_size(), Some(4096));
        assert_eq!((stats.reads, stats.writes), (1, 1));
        assert_eq!(io.physical[&(42, 4)]["video.mp4"].bytes.total(), 4096);
        assert_eq!(io.processes[&42]["video.mp4"].bytes.total(), 65537);
    }

    #[test]
    fn physical_transfers_follow_the_test_path() {
        if !crate::collectors::elevation::is_elevated() {
            eprintln!("skipping physical transfers without elevation");
            return;
        }
        let events = FileEvents::start().unwrap();
        // Exercise the separate snapshot listener even when the primary worked.
        events.fallback().unwrap();
        const BYTES: usize = 3 << 20;
        let pid = std::process::id();
        let suffix = format!("rwpi-disk-{pid}-{BYTES}.tmp");
        super::super::super::unbuffered_write_and_read(BYTES);
        let mut stats = FileStats::default();
        for _ in 0..25 {
            std::thread::sleep(Duration::from_millis(200));
            let [_, io] = events.take(false);
            assert!(!io.disk_unavailable);
            for (owner, path, s) in io.named() {
                if owner == pid && s.disk.is_some() && path.ends_with(&suffix) {
                    stats.add(s);
                }
            }
            if stats.bytes.read >= BYTES as u64 && stats.bytes.written >= BYTES as u64 {
                break;
            }
        }
        eprintln!(
            "physical bytes {:?}, disk {:?}, operations {}, average response {:?} s, priority {:?}",
            stats.bytes,
            stats.disk,
            stats.timed,
            stats.response_seconds(),
            stats.priority
        );
        assert!(stats.bytes.read >= BYTES as u64 && stats.bytes.written >= BYTES as u64);
        assert!(stats.priority.is_some() && stats.timed >= 2);
        assert!(stats.response_seconds().is_some_and(|s| s > 0. && s < 5.));
    }

    #[test]
    fn names_files_opened_before_tracing() {
        use std::io::{Read, Seek, Write};
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_FLAG_DELETE_ON_CLOSE;

        if !crate::collectors::elevation::is_elevated() {
            eprintln!("skipping live file rundown and handle lookup without elevation");
            return;
        }
        let pid = std::process::id();
        for handles_only in [false, true] {
            let open = |suffix| {
                let name = format!("rwpi-existing-{pid}-{handles_only}-{suffix}.tmp");
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true)
                    .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
                    .open(std::env::temp_dir().join(&name))
                    .unwrap();
                (file, name)
            };
            let (mut input, source) = open("input");
            let (mut output, destination) = open("output");
            let mut data = vec![42u8; 256 * 1024];
            input.write_all(&data).unwrap();
            output.write_all(&data).unwrap();
            let files = if handles_only {
                // Deliberately omit both the snapshot and live filename events.
                let provider = Provider {
                    guid: KERNEL_FILE,
                    keywords: 0x100 | 0x200,
                    level: TRACE_LEVEL_VERBOSE as u8,
                };
                FileEvents {
                    session: Session::start("Files", &[provider], 64, 128, Counter::default())
                        .unwrap(),
                    started: Instant::now(),
                    checked: AtomicBool::new(true),
                    fallback: Mutex::default(),
                    disk_enabled: false,
                }
            } else {
                FileEvents::start().unwrap()
            };
            let deadline = Instant::now() + Duration::from_secs(12);
            let (mut read, mut written) = (false, false);
            while !(read && written) && Instant::now() < deadline {
                input.rewind().unwrap();
                input.read_exact(&mut data).unwrap();
                output.rewind().unwrap();
                output.write_all(&data).unwrap();
                std::thread::sleep(Duration::from_millis(200));
                let [_, io] = files.take(false);
                if let Some(paths) = io.processes.get(&pid) {
                    for (path, stats) in paths {
                        read |= path.ends_with(&source) && stats.bytes.read > 0;
                        written |= path.ends_with(&destination) && stats.bytes.written > 0;
                    }
                }
            }
            let names = files.session.consumer.names.lock().unwrap();
            eprintln!("handles_only={handles_only} read={read} write={written} rundown={} keys={} evictions={} handle_matches={} hits={} misses={}",
                names.rundown, names.keys.len(), names.keys.evictions, names.recovered, names.matched, names.misses);
            assert!(read && written);
            if handles_only {
                assert!(names.recovered >= 2);
            }
        }
    }

    #[test]
    fn late_rundown_repairs_previous_intervals_without_recounting() {
        let c = Counter::default();
        let io = request(1, false, 0);
        c.event(15, 1, &io, 4, 1).unwrap();
        let [_, first] = c.take(false);
        let (&(pid, id, _), stats) = first.pending.iter().next().unwrap();
        assert_eq!(pid, 4);
        assert_eq!(stats.bytes.read, 65537);
        c.event(16, 1, &io, 4, 2).unwrap();
        c.name(&name(9, "input"), NameEvent::Rundown).unwrap();
        let [_, next] = c.take(false);
        assert_eq!(next.resolved[&id], "input");
        assert_eq!(next.processes[&4]["input"].bytes.total(), 65537);
        assert!(next.pending.is_empty());
        assert!(c.take(false)[1].resolved.is_empty());
    }

    #[test]
    fn closed_reused_and_expired_targets_reject_late_handle_results() {
        let mut names = Names::default();
        let lookup = Lookup::Key(9);
        let id = names.defer(lookup, 7, 42, MIN_BYTES - 1).unwrap();
        let now = Instant::now();
        assert!(names.targets(now).is_empty());
        names.defer(lookup, 7, 42, 1);
        let target = names.targets(now)[0];
        names.close(7, 9);
        names.recovered(target, "closed".into());
        assert!(!names.keys.contains(9));
        names.settle(lookup, "");
        let next = names.defer(lookup, 7, 42, MIN_BYTES).unwrap();
        assert_ne!(id, next);
        names.recovered(target, "stale".into());
        assert!(!names.keys.contains(9));
        assert!(names.targets(now).is_empty());
        let target = names.targets(now + LOOKUP_INTERVAL)[0];
        names.recovered(target, "valid".into());
        assert_eq!(names.keys.get(9), Some("valid"));
        assert_eq!(names.answers[&next], "valid");
        names.defer(Lookup::Object(8), 8, 42, MIN_BYTES);
        let target = names.targets(now + LOOKUP_INTERVAL * 2)[0];
        names.missing.get_mut(&target.lookup).unwrap().since -= RESOLUTION_WINDOW;
        names.recovered(target, "expired".into());
        assert!(!names.objects.contains(8));
    }

    #[test]
    fn reads_and_writes_follow_open_close_and_file_key_lifetimes() {
        for (version, object, path) in [(0, 16, 36), (1, 8, 32)] {
            let c = Counter::default();
            let mut open = vec![0; path];
            open[object] = 7;
            open.extend("文.txt\0".encode_utf16().flat_map(u16::to_le_bytes));
            c.event(12, version, &open, 4, 0).unwrap();
            let io = request(version, false, 0);
            c.event(15, version, &io, 4, 1).unwrap();
            let read = c.take(false)[1].processes[&4]["文.txt"];
            assert_eq!(read.ordinary.read, 65537);
            assert_eq!(read.last.unwrap().offset, Some(1 << 40));
            assert_eq!(read.last.unwrap().tid, Some(42));
            c.event(14, version, &open, 4, 2).unwrap();
            c.event(15, version, &io, 4, 3).unwrap();
            assert_eq!(
                c.take(false)[1].pending.values().next().unwrap().bytes.read,
                65537
            );
            let key = name(9, "new");
            c.event(10, 0, &key, 4, 4).unwrap();
            c.event(16, version, &io, 4, 5).unwrap();
            assert_eq!(c.take(false)[1].processes[&4]["new"].bytes.written, 65537);
            c.event(11, 0, &key, 4, 6).unwrap();
            c.event(16, version, &io, 4, 7).unwrap();
            assert_eq!(
                c.take(false)[1]
                    .pending
                    .values()
                    .next()
                    .unwrap()
                    .bytes
                    .written,
                65537
            );
            assert!(c.event(16, version, &io[..io.len() - 1], 4, 8).is_none());
            assert!(c.event(15, 2, &io, 4, 8).is_none());
        }
    }

    #[test]
    fn rundown_resolves_pending_io_and_keeps_flushes_separate_from_bytes() {
        for v in [0, 1] {
            let c = Counter::default();
            let write = request(v, false, IRP_PAGING_IO | IRP_NOCACHE);
            c.event(16, v, &write, 4, 1).unwrap();
            let mut payload = name(9, "mapped.dat");
            let mut record = EVENT_RECORD::default();
            record.EventHeader.ProviderId = FileIoGuid;
            record.EventHeader.EventDescriptor.Opcode = 36;
            record.UserData = payload.as_mut_ptr().cast();
            record.UserDataLength = payload.len() as u16;
            c.on_event(&record);
            c.event(15, v, &request(v, false, IRP_NOCACHE), 4, 2)
                .unwrap();
            let flush = request(v, true, 0);
            c.event(21, v, &flush, 4, 3).unwrap();
            c.event(21, v, &flush, 8, 4).unwrap();
            let [_, result] = c.take(false);
            let stats = result.processes[&4]["mapped.dat"];
            assert_eq!(stats.bytes.total(), 2 * 65537);
            assert!(stats.ordinary.is_empty());
            assert_eq!(stats.paging.written, 65537);
            assert_eq!(stats.non_cached, stats.bytes);
            assert_eq!(stats.flushes, 1);
            assert_eq!(stats.last.unwrap().tid, Some(42));
            assert_eq!(stats.last.unwrap().offset, None);
            let only_flush = result.processes[&8]["mapped.dat"];
            assert!(only_flush.bytes.is_empty());
            assert_eq!(only_flush.flushes, 1);
            assert!(c.event(21, v, &flush[..flush.len() - 1], 4, 5).is_none());
        }
    }

    #[test]
    fn late_names_respect_clear_deletion_and_newer_live_names() {
        let c = Counter::default();
        let io = request(1, false, IRP_PAGING_IO);
        c.take(true);
        c.event(15, 1, &io, 4, 0).unwrap();
        c.event(16, 1, &io, 4, i64::MAX).unwrap();
        c.name(&name(9, "a"), NameEvent::Rundown).unwrap();
        let [before, after] = c.take(false);
        assert_eq!(before.processes[&4]["a"].paging.read, 65537);
        assert_eq!(after.processes[&4]["a"].paging.written, 65537);
        c.event(11, 0, &name(9, ""), 4, 1).unwrap();
        c.event(15, 1, &io, 4, i64::MAX).unwrap();
        c.event(11, 0, &name(9, ""), 4, 2).unwrap();
        c.event(10, 0, &name(9, "b"), 4, 3).unwrap();
        c.name(&name(9, "stale"), NameEvent::Rundown).unwrap();
        c.event(16, 1, &io, 4, i64::MAX).unwrap();
        let [_, result] = c.take(false);
        assert_eq!(result.processes[&4][""].bytes.read, 65537);
        assert_eq!(result.processes[&4]["b"].bytes.written, 65537);
    }
}
