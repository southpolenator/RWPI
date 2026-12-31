//! One read-only scan under the caller's identity. No tracing or file content reads.
use crate::model::open_files::Snapshot;

#[cfg(not(windows))]
pub(crate) fn scan(_: impl Fn() -> bool) -> anyhow::Result<Snapshot> {
    anyhow::bail!("open files requires Windows")
}

#[cfg(windows)]
pub(crate) use imp::scan;

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::{
        collectors::{
            identity::nt_to_dos_paths, process::ProcessLister, process_control::open_instance,
        },
        model::{
            open_files::{OpenFile, Uses},
            process_map::ProcessId,
        },
    };
    use anyhow::{ensure, Context};
    use std::{
        collections::{hash_map::Entry, HashMap},
        mem::size_of,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows::{
        Wdk::System::Threading::{NtQueryInformationProcess, ProcessHandleInformation},
        Win32::{
            Foundation::{
                DuplicateHandle, GetLastError, SetLastError, DUPLICATE_HANDLE_OPTIONS,
                ERROR_INVALID_PARAMETER, HANDLE, NO_ERROR, STATUS_BUFFER_TOO_SMALL,
                STATUS_INFO_LENGTH_MISMATCH,
            },
            Storage::FileSystem::{
                GetFileType, GetFinalPathNameByHandleW, FILE_NAME_OPENED, FILE_TYPE_DISK,
                FILE_TYPE_UNKNOWN, GETFINALPATHNAMEBYHANDLE_FLAGS, VOLUME_NAME_NT,
            },
            System::{
                Memory::{
                    MemoryRegionInfo, QueryVirtualMemoryInformation, VirtualQueryEx,
                    MEMORY_BASIC_INFORMATION, MEM_IMAGE, MEM_MAPPED,
                    WIN32_MEMORY_REGION_INFORMATION,
                },
                ProcessStatus::GetMappedFileNameW,
                Threading::{
                    GetCurrentProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_INFORMATION,
                    PROCESS_VM_READ,
                },
            },
        },
    };

    // PROCESS_HANDLE_SNAPSHOT_INFORMATION on x64 has a two-word header followed by
    // five-word PROCESS_HANDLE_TABLE_ENTRY_INFO records, without kernel pointers.
    fn entries(words: &[u64]) -> Option<&[[u64; 5]]> {
        let count = *words.first()? as usize;
        words.get(2..)?.as_chunks::<5>().0.get(..count)
    }

    fn handles(process: HANDLE, buf: &mut Vec<u64>) -> anyhow::Result<&[[u64; 5]]> {
        loop {
            let mut needed = 0;
            // SAFETY: live process, aligned output buffer and writable byte count.
            let status = unsafe {
                NtQueryInformationProcess(
                    process,
                    ProcessHandleInformation,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH || status == STATUS_BUFFER_TOO_SMALL {
                let words = (buf.len() * 2).max(needed as usize / 8 + 512);
                ensure!(
                    words <= 8 * 1024 * 1024,
                    "process handle snapshot too large"
                );
                buf.resize(words, 0);
                continue;
            }
            status.ok().context("ProcessHandleInformation")?;
            return entries(buf).context("truncated handle snapshot");
        }
    }

    fn file_type(buf: &mut Vec<u64>) -> anyhow::Result<u64> {
        // Type indices are assigned by Windows. Learn this boot's from a known file,
        // then close it before scanning RWPI itself.
        let file = std::fs::File::open(std::env::current_exe()?)?;
        // SAFETY: pseudo handle valid for the current process.
        handles(unsafe { GetCurrentProcess() }, buf)?
            .iter()
            .find(|e| e[0] == file.as_raw_handle() as u64)
            .map(|e| e[3] >> 32)
            .context("file object type unavailable")
    }

    fn disk_name(process: HANDLE, value: u64, name: &mut [u16]) -> Option<usize> {
        let mut copy = HANDLE::default();
        // SAFETY: Windows validates the observed handle. Request no access and never
        // close or modify the source. Only inspect the resulting local duplicate.
        unsafe {
            DuplicateHandle(
                process,
                HANDLE(value as *mut _),
                GetCurrentProcess(),
                &mut copy,
                0,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        }
        .ok()?;
        // SAFETY: successful duplication transfers ownership once.
        let _owned = unsafe { OwnedHandle::from_raw_handle(copy.0) };
        // Windows also returns UNKNOWN for devices it successfully queried.
        // SAFETY: the local duplicate is live and last error is thread-local.
        let kind = unsafe {
            SetLastError(NO_ERROR);
            GetFileType(copy)
        };
        match kind {
            FILE_TYPE_UNKNOWN => {
                // SAFETY: no intervening Windows call since GetFileType.
                (unsafe { GetLastError() } == NO_ERROR).then_some(0)
            }
            FILE_TYPE_DISK => {
                // SAFETY: writable slice and live local handle.
                let n = unsafe {
                    GetFinalPathNameByHandleW(
                        copy,
                        name,
                        GETFINALPATHNAMEBYHANDLE_FLAGS(FILE_NAME_OPENED.0 | VOLUME_NAME_NT.0),
                    )
                } as usize;
                (n > 0 && n < name.len()).then_some(n)
            }
            // Pipes, consoles and other devices have no disk path.
            _ => Some(0),
        }
    }

    fn pagefile_backed(process: HANDLE, region: &MEMORY_BASIC_INFORMATION) -> bool {
        let mut info = WIN32_MEMORY_REGION_INFORMATION::default();
        // SAFETY: Windows interprets the address in the target. Output is the right
        // size and the union's Flags field is a u32 bit mask.
        unsafe {
            QueryVirtualMemoryInformation(
                process,
                region.AllocationBase,
                MemoryRegionInfo,
                (&raw mut info).cast(),
                size_of::<WIN32_MEMORY_REGION_INFORMATION>(),
                None,
            )
            .is_ok()
                && info.Anonymous.Flags & (1 << 3) != 0 // MappedPageFile
        }
    }

    // Bound the per-process map as well as the returned snapshot. The
    // service may temporarily hold the rows, archive and shared section.
    const MAX_ROWS: usize = 1 << 20;
    const MAX_PATH_BYTES: usize = 128 << 20;

    #[derive(Default)]
    struct Budget {
        rows: usize,
        bytes: usize,
        truncated: bool,
    }

    impl Budget {
        fn record<'a>(
            &mut self,
            paths: &'a mut HashMap<String, Uses>,
            path: String,
        ) -> Option<&'a mut Uses> {
            match paths.entry(path) {
                Entry::Occupied(entry) => Some(entry.into_mut()),
                Entry::Vacant(entry) => {
                    let bytes = entry.key().len();
                    if self.rows == MAX_ROWS || bytes > MAX_PATH_BYTES - self.bytes {
                        self.truncated = true;
                        return None;
                    }
                    self.rows += 1;
                    self.bytes += bytes;
                    Some(entry.insert(Uses::default()))
                }
            }
        }
    }

    struct Scan<F> {
        cancelled: F,
        file_type: u64,
        handles: Vec<u64>,
        name: Vec<u16>,
        paths: HashMap<String, Uses>,
        budget: Budget,
    }

    impl<F: Fn() -> bool> Scan<F> {
        fn files(&mut self, id: ProcessId) -> Option<bool> {
            let proc =
                open_instance(id, PROCESS_QUERY_INFORMATION | PROCESS_DUP_HANDLE, false).ok()??;
            let process = HANDLE(proc.as_raw_handle());
            let mut complete = true;
            for entry in handles(process, &mut self.handles).ok()? {
                if entry[3] >> 32 != self.file_type {
                    continue;
                }
                if (self.cancelled)() {
                    return None;
                }
                match disk_name(process, entry[0], &mut self.name) {
                    None => complete = false,
                    Some(0) => {}
                    Some(n) => {
                        self.budget
                            .record(&mut self.paths, String::from_utf16_lossy(&self.name[..n]))?
                            .handles += 1
                    }
                }
            }
            Some(complete)
        }

        fn mappings(&mut self, id: ProcessId) -> Option<bool> {
            let proc =
                open_instance(id, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false).ok()??;
            let process = HANDLE(proc.as_raw_handle());
            let mut complete = true;
            let mut address = 0usize;
            let mut previous = None;
            let mut region = MEMORY_BASIC_INFORMATION::default();
            while !(self.cancelled)() {
                // SAFETY: writable record and remote lookup key. No process memory is read.
                let written = unsafe {
                    VirtualQueryEx(
                        process,
                        Some(address as *const _),
                        &mut region,
                        size_of::<MEMORY_BASIC_INFORMATION>(),
                    )
                };
                if written == 0 {
                    // SAFETY: thread-local error of the preceding call. The walk
                    // ends with ERROR_INVALID_PARAMETER above the highest address.
                    return Some(
                        complete
                            && address != 0
                            && unsafe { GetLastError() } == ERROR_INVALID_PARAMETER,
                    );
                }
                address = (region.BaseAddress as usize)
                    .checked_add(region.RegionSize)
                    .filter(|&next| next > address)?;
                if !matches!(region.Type, MEM_MAPPED | MEM_IMAGE)
                    || previous == Some(region.AllocationBase)
                {
                    continue;
                }
                previous = Some(region.AllocationBase);
                // SAFETY: the remote allocation base is only a lookup key, the
                // caller owns the output buffer for the duration of the query.
                let n =
                    unsafe { GetMappedFileNameW(process, region.AllocationBase, &mut self.name) }
                        as usize;
                if n == 0 || n >= self.name.len() {
                    // Anonymous shared memory also has MEM_MAPPED but no file name.
                    if n != 0 || region.Type == MEM_IMAGE || !pagefile_backed(process, &region) {
                        complete = false;
                    }
                    continue;
                }
                self.budget
                    .record(&mut self.paths, String::from_utf16_lossy(&self.name[..n]))?
                    .mappings += 1;
            }
            None
        }
    }

    pub(crate) fn scan(cancelled: impl Fn() -> bool) -> anyhow::Result<Snapshot> {
        // A manual request can precede the first working-set scan, which
        // otherwise enables this privilege in an elevated host.
        crate::collectors::token::enable_process_debug_privilege();
        let mut handles = vec![0; 8192];
        let mut scan = Scan {
            cancelled,
            file_type: file_type(&mut handles)?,
            handles,
            name: vec![0; 32768],
            paths: HashMap::new(),
            budget: Budget::default(),
        };
        let to_dos = nt_to_dos_paths();
        let mut result = Snapshot::default();
        for entry in ProcessLister::default().entries()? {
            ensure!(!(scan.cancelled)(), "scan cancelled");
            let owner = ProcessId {
                pid: entry.memory.pid,
                create_time: entry.create_time,
            };
            let files = scan.files(owner);
            let mappings = if scan.budget.truncated {
                None
            } else {
                scan.mappings(owner)
            };
            if !scan.budget.truncated && (files != Some(true) || mappings != Some(true)) {
                result.unreadable += 1;
            }
            let process: std::sync::Arc<str> = entry.memory.name.into();
            for (name, uses) in scan.paths.drain() {
                ensure!(!(scan.cancelled)(), "scan cancelled");
                result.rows.push(OpenFile {
                    owner,
                    process: process.clone(),
                    path: to_dos(&name).unwrap_or(name),
                    uses,
                });
            }
            if scan.budget.truncated {
                result.truncated = true;
                break;
            }
        }
        Ok(result)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn snapshot_limits_charge_a_path_once_per_process() {
            let mut paths = HashMap::new();
            let mut budget = Budget {
                rows: MAX_ROWS - 1,
                ..Budget::default()
            };
            budget.record(&mut paths, "a".into()).unwrap().handles += 1;
            budget.record(&mut paths, "a".into()).unwrap().mappings += 1;
            assert!(!budget.truncated);
            assert_eq!((budget.rows, budget.bytes), (MAX_ROWS, 1));
            paths.clear();
            assert!(budget.record(&mut paths, "a".into()).is_none());
            assert!(budget.truncated);
            assert!(paths.is_empty());

            let mut budget = Budget {
                bytes: MAX_PATH_BYTES - 1,
                ..Budget::default()
            };
            assert!(budget.record(&mut paths, "a".into()).is_some());
            assert!(!budget.truncated);
            assert!(budget.record(&mut paths, "b".into()).is_none());
            assert!(budget.truncated);
        }

        #[test]
        fn bounded_handle_snapshot() {
            assert_eq!(entries(&[1, 0, 10, 20, 30, 40, 50]).unwrap().len(), 1);
            assert!(entries(&[2, 0, 10, 20, 30, 40, 50]).is_none());
            assert!(entries(&[]).is_none());
        }

        #[test]
        fn own_file_and_loaded_image_are_separate() {
            let mut handles = vec![0; 8192];
            let mut scan = Scan {
                cancelled: || false,
                file_type: file_type(&mut handles).unwrap(),
                handles,
                name: vec![0; 32768],
                paths: HashMap::new(),
                budget: Budget::default(),
            };
            let entry = ProcessLister::default()
                .entries()
                .unwrap()
                .into_iter()
                .find(|p| p.memory.pid == std::process::id())
                .unwrap();
            let id = ProcessId {
                pid: entry.memory.pid,
                create_time: entry.create_time,
            };
            let _file = std::fs::File::open("Cargo.toml").unwrap();
            scan.files(id).unwrap();
            scan.mappings(id).unwrap();
            let usage = |suffix: &str| {
                scan.paths
                    .iter()
                    .find(|(p, _)| p.to_lowercase().ends_with(suffix))
                    .unwrap()
                    .1
            };
            assert!(usage(r"\rwpi-data\cargo.toml").handles > 0);
            assert_eq!(usage(r"\rwpi-data\cargo.toml").mappings, 0);
            assert!(usage(r"\ntdll.dll").mappings > 0);
            let reused = ProcessId {
                create_time: 0,
                ..id
            };
            assert!(scan.files(reused).is_none());
            assert!(scan.mappings(reused).is_none());
        }
    }
}
