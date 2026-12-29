//! Best-effort lookup for active opens missing from the filename rundown.
//! Keep filesystem calls off ETW and service threads. A stalled filesystem
//! can occupy at most one worker across all sessions, with no queued work.

use super::{Counter, Target};
use crate::collectors::{kernel::query_system, token};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{PoisonError, Weak};
use windows::Wdk::System::SystemInformation::SYSTEM_INFORMATION_CLASS;
use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS, HANDLE};
use windows::Win32::Storage::FileSystem::{
    GetFileType, GetFinalPathNameByHandleW, FILE_NAME_OPENED, FILE_TYPE_DISK,
    GETFINALPATHNAMEBYHANDLE_FLAGS, VOLUME_NAME_NT,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

static BUSY: AtomicBool = AtomicBool::new(false);

struct Permit;

impl Drop for Permit {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Release);
    }
}

pub(super) fn resolve(counter: Weak<Counter>, targets: Vec<Target>) {
    if BUSY.swap(true, Ordering::Acquire) {
        return;
    }
    let permit = Permit;
    if let Err(e) = std::thread::Builder::new()
        .name("file-names".into())
        .spawn(move || {
            let _permit = permit;
            if let Err(e) = lookup(counter, &targets) {
                tracing::debug!("file handle lookup unavailable: {e:#}");
            }
        })
    {
        tracing::debug!("starting file name worker: {e}");
    }
}

const EXTENDED_HANDLES: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(64);

// SYSTEM_HANDLE_INFORMATION_EX on x64 has a two-word header followed
// by five-word SYSTEM_HANDLE_TABLE_ENTRY_INFO_EX records.
fn entries(snapshot: &[u64]) -> impl Iterator<Item = &[u64; 5]> {
    let count = snapshot.first().copied().unwrap_or_default() as usize;
    snapshot
        .get(2..)
        .unwrap_or_default()
        .as_chunks::<5>()
        .0
        .iter()
        .take(count)
}

fn duplicate(pid: u32, handle: u64) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess has no pointer arguments.
    let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }.ok()?;
    // SAFETY: successful OpenProcess transfers a new handle.
    let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let mut copy = HANDLE::default();
    // SAFETY: the source process is open and copy is writable. The kernel
    // validates the observed handle. Request no data access or inheritance.
    unsafe {
        DuplicateHandle(
            HANDLE(process.as_raw_handle()),
            HANDLE(handle as *mut _),
            GetCurrentProcess(),
            &mut copy,
            0,
            false,
            DUPLICATE_HANDLE_OPTIONS(0),
        )
    }
    .ok()?;
    // SAFETY: the duplicate belongs to this process and is closed once.
    Some(unsafe { OwnedHandle::from_raw_handle(copy.0) })
}

fn disk_path(handle: &OwnedHandle) -> Option<String> {
    let raw = HANDLE(handle.as_raw_handle());
    // SAFETY: handle remains owned for both queries.
    if unsafe { GetFileType(raw) } != FILE_TYPE_DISK {
        return None;
    }
    let mut buf = vec![0u16; 32768];
    // SAFETY: the supplied slice is writable and the handle is still live.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            raw,
            &mut buf,
            GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_OPENED.0 | VOLUME_NAME_NT.0),
        )
    } as usize;
    (len > 0 && len < buf.len()).then(|| String::from_utf16_lossy(&buf[..len]))
}

fn lookup(counter: Weak<Counter>, targets: &[Target]) -> anyhow::Result<()> {
    token::enable_process_debug_privilege();
    let snapshot = query_system(EXTENDED_HANDLES)?;
    let mut copies = Vec::new();
    for &target in targets {
        let Some(entry) = entries(&snapshot)
            .find(|entry| entry[0] == target.object && entry[1] == u64::from(target.pid))
        else {
            continue;
        };
        if let Some(handle) = duplicate(target.pid, entry[2]) {
            copies.push((target, handle));
        }
    }
    drop(snapshot);
    if copies.is_empty() {
        return Ok(());
    }
    // A source handle may have been closed and reused between enumeration
    // and duplication. Confirm the duplicate still names the exact object.
    let check = query_system(EXTENDED_HANDLES)?;
    for (target, handle) in copies {
        if counter.strong_count() == 0 {
            break;
        }
        if !entries(&check).any(|entry| {
            entry[0] == target.object
                && entry[1] == u64::from(std::process::id())
                && entry[2] == handle.as_raw_handle() as u64
        }) {
            continue;
        }
        if let Some(path) = disk_path(&handle) {
            if let Some(counter) = counter.upgrade() {
                counter
                    .names
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recovered(target, path);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_handle_records_by_count_and_length() {
        let mut buf = [1, 0, 33, 55, 77, 0, 0, 44, 66, 88, 0, 0];
        assert_eq!(entries(&buf).count(), 1);
        buf[0] = 99;
        assert_eq!(entries(&buf[..11]).count(), 1);
        assert_eq!(entries(&[]).count(), 0);
    }

    #[test]
    fn zero_access_duplicate_can_name_a_local_file() {
        let file = std::fs::File::open("Cargo.toml").unwrap();
        let handle = duplicate(std::process::id(), file.as_raw_handle() as u64).unwrap();
        assert!(disk_path(&handle).unwrap().ends_with("Cargo.toml"));
    }
}
