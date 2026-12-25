//! Microsoft-Windows-Kernel-File on x64. In v1 IssuingThreadId follows the
//! pointers instead of occupying a pointer-sized slot before FileObject.

use super::{Consumer, Provider, Session, Split, EVENT_RECORD, GUID, TRACE_LEVEL_VERBOSE};
use crate::model::disk::{DiskBytes, FileIo, FileRequest, FileStats};
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use windows::Win32::System::Diagnostics::Etw::{
    EnableTraceEx2, FileIoGuid, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
};

const KERNEL_FILE: GUID = GUID::from_u128(0xedd08927_9cc4_4e65_b970_c2560fb5c289);
const KERNEL_RUNDOWN: GUID = GUID::from_u128(0x3b9c9951_3480_4220_9377_9c8e5184f5cd);
const FILENAME: u64 = 0x10;
// FileIO includes Close and Flush. Also request Create, Read and Write.
const KEYWORDS: u64 = FILENAME | 0x20 | 0x80 | 0x100 | 0x200;
const MAX_NAMES: usize = 65_536;
const IRP_NOCACHE: u32 = 1;
const IRP_PAGING_IO: u32 = 2;

pub(crate) struct FileEvents(Session<Counter>);

impl FileEvents {
    pub(crate) fn start() -> anyhow::Result<Self> {
        let provider = Provider {
            guid: KERNEL_FILE,
            keywords: KEYWORDS,
            level: TRACE_LEVEL_VERBOSE as u8,
        };
        let session = Session::start("Files", &[provider], 64, 64, Counter::default())?;
        // Request open file names once, after subscribing to changes. This
        // optional provider emits classic FileIo/FileRundown (opcode 36) into
        // the same session. Continue with live names if it is unavailable.
        // SAFETY: the session is live and the GUID is valid for this call.
        let status = unsafe {
            EnableTraceEx2(
                session.session,
                &KERNEL_RUNDOWN,
                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                0,
                FILENAME,
                0,
                0,
                None,
            )
        };
        if let Err(e) = super::check(status, "file name rundown") {
            tracing::debug!("file name rundown unavailable: {e:#}");
        }
        Ok(Self(session))
    }

    pub(crate) fn take(&self, cut: bool) -> [FileIo; 2] {
        self.0.flush();
        self.0.consumer.take(cut)
    }
}

#[derive(Default)]
struct Counter {
    names: Mutex<Names>,
    counts: Split<Batch>,
}

// Keep unresolved keys private to the collector. A rundown event can arrive
// after I/O for the same key. Never delay a reading beyond its own interval.
#[derive(Default)]
struct Batch {
    io: FileIo,
    waiting: HashMap<u64, HashMap<u32, FileStats>>,
    waiting_rows: usize,
}

impl Batch {
    fn record(&mut self, pid: u32, path: &str, key: u64, stats: FileStats) {
        if !path.is_empty() || key == 0 {
            self.io.record(pid, path, stats);
        } else if let Some(total) = self.waiting.get_mut(&key).and_then(|p| p.get_mut(&pid)) {
            total.add(stats);
        } else if self.waiting_rows < FileIo::MAX_ROWS {
            self.waiting.entry(key).or_default().insert(pid, stats);
            self.waiting_rows += 1;
        } else {
            self.io.record(pid, "", stats);
        }
    }

    fn resolve(&mut self, key: u64, path: &str) {
        if let Some(processes) = self.waiting.remove(&key) {
            self.waiting_rows -= processes.len();
            for (pid, stats) in processes {
                self.io.record(pid, path, stats);
            }
        }
    }

    fn finish(mut self) -> FileIo {
        for processes in self.waiting.into_values() {
            for (pid, stats) in processes {
                self.io.record(pid, "", stats);
            }
        }
        self.io
    }
}

enum NameEvent {
    Create,
    Delete,
    Rundown,
}

#[derive(Default)]
struct Names {
    // FileKey identifies a file across opens. FileObject is specific to
    // an open and often gives us a name before a key has been reported.
    keys: HashMap<u64, String>,
    objects: HashMap<u64, String>,
}

fn pointer(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at + 8)?.try_into().ok()?))
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

fn remember(names: &mut HashMap<u64, String>, key: u64, data: &[u8]) {
    if key == 0 {
        return;
    }
    // Bound the cache even when close events are lost under load.
    if names.len() >= MAX_NAMES {
        names.clear();
    }
    let wide: Vec<_> = data
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .take_while(|&c| c != 0)
        .collect();
    if wide.is_empty() {
        names.remove(&key);
    } else {
        names.insert(key, String::from_utf16_lossy(&wide));
    }
}

impl Counter {
    fn take(&self, cut: bool) -> [FileIo; 2] {
        let batches = if cut {
            self.counts.cut()
        } else {
            self.counts.take()
        };
        batches.map(Batch::finish)
    }

    fn name(&self, data: &[u8], event: NameEvent) -> Option<()> {
        let key = pointer(data, 0)?;
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        match event {
            NameEvent::Delete => {
                names.keys.remove(&key);
            }
            // Live names take priority over a snapshot, even under pressure.
            NameEvent::Rundown
                if names.keys.contains_key(&key) || names.keys.len() >= MAX_NAMES =>
            {
                return Some(())
            }
            NameEvent::Rundown | NameEvent::Create => {
                remember(&mut names.keys, key, data.get(8..)?)
            }
        }
        // On deletion, settle missing names as unknown before the key can be
        // reused. Late names may resolve both sides of Clear but never mix them.
        let path = names.keys.get(&key).map_or("", String::as_str);
        let mut parts = self
            .counts
            .parts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for batch in parts.iter_mut() {
            batch.resolve(key, path);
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
                remember(
                    &mut names.objects,
                    pointer(data, object)?,
                    data.get(path..)?,
                );
            }
            14 => {
                let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
                names.objects.remove(&pointer(data, object)?);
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
                let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
                let path = names.objects.get(&file).or_else(|| names.keys.get(&key));
                self.counts.add(stamp, |batch| {
                    batch.record(pid, path.map_or("", String::as_str), key, stats)
                });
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
        if record.UserData.is_null()
            || !(rundown
                || (header.ProviderId == KERNEL_FILE && matches!(event.Id, 10..=12 | 14..=16 | 21)))
        {
            return;
        }
        // SAFETY: ETW keeps UserDataLength bytes at UserData valid during this callback.
        let data = unsafe {
            std::slice::from_raw_parts(record.UserData.cast::<u8>(), record.UserDataLength.into())
        };
        if rundown {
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
            assert_eq!(c.take(false)[1].processes[&4][""].bytes.read, 65537);
            let key = name(9, "new");
            c.event(10, 0, &key, 4, 4).unwrap();
            c.event(16, version, &io, 4, 5).unwrap();
            assert_eq!(c.take(false)[1].processes[&4]["new"].bytes.written, 65537);
            c.event(11, 0, &key, 4, 6).unwrap();
            c.event(16, version, &io, 4, 7).unwrap();
            assert_eq!(c.take(false)[1].processes[&4][""].bytes.written, 65537);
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
