//! Event tracing (ETW) in real-time sessions, which need administrator rights:
//!
//! - process start and exit events from `Microsoft-Windows-Kernel-Process`, so
//!   processes that start and exit between two readings of the process list are
//!   not missed ([`ProcessEvents`]);
//! - bytes read from and written to physical disks per issuing process, from
//!   `Microsoft-Windows-Kernel-Disk` ([`DiskEvents`]);
//! - file requests by path from `Microsoft-Windows-Kernel-File` ([`FileEvents`]);
//! - bytes sent and received per process from `Microsoft-Windows-Kernel-Network`
//!   ([`NetworkEvents`]);
//! - hardware cache misses at context switches ([`pmc`]);
//! - Windows' energy estimates per application and component, from
//!   `Microsoft-Windows-Energy-Estimation-Engine` ([`EnergyEvents`]);
//! - GPU and NPU allocations, users and segment placements from
//!   `Microsoft-Windows-DxgKrnl` ([`gpu_allocations`]).
//!
//! Real-time sessions hand events to their consumer in buffers, at least once a
//! second (`FlushTimer`) or when `flush` asks; the consumer runs `ProcessTrace` on
//! its own thread, which sleeps until events arrive.

/// A process start or exit, as the kernel reports it.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum ProcessEvent {
    Started {
        pid: u32,
        /// FILETIME units, as in the process list.
        create_time: u64,
        parent_pid: u32,
        /// NT path of the image (`\Device\HarddiskVolume3\…`).
        image: String,
    },
    Stopped {
        pid: u32,
        create_time: u64,
        exit_time: u64,
        exit_code: u32,
        /// Processor cycles over its whole life; Windows reports no times here.
        cycles: u64,
        /// Lifetime transfers. Version 0 does not report them.
        transfers_kib: Option<[u32; 2]>,
        read_operations: u64,
        write_operations: u64,
        hard_faults: u32,
        /// File name of the image.
        image: String,
    },
}

/// Disk I/O whose effect tests know: `bytes` written to a temporary file and
/// read back by the calling thread, unbuffered, so every byte goes to the disk
/// and the I/O is this process's.
#[cfg(all(test, windows))]
pub(crate) fn unbuffered_write_and_read(bytes: usize) {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, ReadFile, SetFilePointerEx, WriteFile, CREATE_ALWAYS, DELETE,
        FILE_ATTRIBUTE_TEMPORARY, FILE_BEGIN, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_NO_BUFFERING,
        FILE_FLAG_WRITE_THROUGH, FILE_READ_DATA, FILE_SHARE_NONE, FILE_WRITE_DATA,
    };
    use windows::Win32::System::Memory::{
        VirtualAlloc, VirtualFree, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE,
    };

    let path = std::env::temp_dir().join(format!("rwpi-disk-{}-{bytes}.tmp", std::process::id()));
    // SAFETY: plain allocation; page-aligned, as unbuffered I/O needs.
    let buffer = unsafe { VirtualAlloc(None, bytes, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE) };
    assert!(!buffer.is_null());
    // SAFETY: the buffer is bytes long and writable.
    let data = unsafe { std::slice::from_raw_parts_mut(buffer.cast::<u8>(), bytes) };
    data.fill(5);
    // SAFETY: valid path; no security attributes or template.
    let file = unsafe {
        CreateFileW(
            &HSTRING::from(path.as_os_str()),
            // Delete-on-close needs delete access; unbuffered files
            // refuse append access, which FILE_GENERIC_WRITE has.
            (FILE_READ_DATA | FILE_WRITE_DATA | DELETE).0,
            FILE_SHARE_NONE,
            None,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_TEMPORARY
                | FILE_FLAG_NO_BUFFERING
                | FILE_FLAG_WRITE_THROUGH
                | FILE_FLAG_DELETE_ON_CLOSE,
            None,
        )
    }
    .expect("create");
    let mut done = 0u32;
    // SAFETY: the handle is open; the buffer is valid for bytes.
    unsafe { WriteFile(file, Some(data), Some(&mut done), None) }.expect("write");
    assert_eq!(done as usize, bytes);
    // SAFETY: the handle is open.
    unsafe { SetFilePointerEx(file, 0, None, FILE_BEGIN) }.expect("seek");
    // SAFETY: as for the write.
    unsafe { ReadFile(file, Some(data), Some(&mut done), None) }.expect("read");
    assert_eq!(done as usize, bytes);
    // SAFETY: opened above, closed once (deleting the file).
    let _ = unsafe { windows::Win32::Foundation::CloseHandle(file) };
    // SAFETY: allocated above, released once.
    let _ = unsafe { VirtualFree(buffer, 0, MEM_RELEASE) };
}

#[cfg(windows)]
pub use imp::pmc;
#[cfg(windows)]
pub(crate) use imp::{
    gpu_allocations, profile::CpuProfile, DiskEvents, EnergyEvents, FileEvents, NetworkEvents,
    ProcessEvents,
};

#[cfg(windows)]
mod imp {
    mod files;
    #[cfg(test)]
    mod history;
    pub(crate) use files::FileEvents;
    pub mod pmc;
    pub(super) mod profile;
    use std::collections::{BTreeSet, HashMap, VecDeque};
    use std::mem::size_of;
    use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::JoinHandle;

    use crate::model::disk::DiskBytes;
    use crate::model::gpu::GpuAllocation;
    use crate::model::network::Traffic;
    use crate::model::power::{EnergyCycle, EnergyEvent, EnergyRecord, UnknownEnergy};
    use anyhow::{bail, Context as _};
    use windows::core::{GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, WIN32_ERROR};
    use windows::Win32::System::Diagnostics::Etw::{
        CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, QueryAllTracesW,
        StartTraceW, TdhGetProperty, TdhGetPropertySize, CONTROLTRACE_HANDLE,
        EVENT_CONTROL_CODE_CAPTURE_STATE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
        EVENT_TRACE_CONTROL, EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_STOP,
        EVENT_TRACE_LOGFILEW, EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_PROPERTIES,
        EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD,
        PROCESS_TRACE_MODE_REAL_TIME, PROPERTY_DATA_DESCRIPTOR, TRACE_LEVEL_INFORMATION,
        TRACE_LEVEL_VERBOSE, WNODE_FLAG_TRACED_GUID,
    };
    use windows::Win32::System::Performance::QueryPerformanceCounter;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::ProcessEvent;

    /// Amounts added up as events arrive, split at a moment (`cut`): those of
    /// events stamped before it apart from those after, whenever they arrive.
    /// A flush only asks Windows to hand the buffers over; they reach the
    /// consumer thread a little later, so arrival cannot tell before from
    /// after. Sessions stamp events with the performance counter
    /// (`ClientContext` 1).
    struct Split<T> {
        cut: AtomicI64,
        /// Before the cut, and after it.
        parts: Mutex<[T; 2]>,
    }

    impl<T: Default> Default for Split<T> {
        fn default() -> Self {
            Self {
                cut: AtomicI64::new(i64::MIN),
                parts: Mutex::new([T::default(), T::default()]),
            }
        }
    }

    impl<T: Default> Split<T> {
        /// Adds an event stamped `stamp` with `add`.
        fn add(&self, stamp: i64, add: impl FnOnce(&mut T)) {
            let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
            let after = stamp >= self.cut.load(Ordering::Relaxed);
            add(&mut parts[usize::from(after)]);
        }

        /// What was added since the previous call, before the cut and after.
        fn take(&self) -> [T; 2] {
            std::mem::take(&mut *self.parts.lock().unwrap_or_else(PoisonError::into_inner))
        }

        /// Takes what was added (as `take`) and cuts now.
        fn cut(&self) -> [T; 2] {
            let mut parts = self.parts.lock().unwrap_or_else(PoisonError::into_inner);
            let mut now = 0;
            // SAFETY: writes the counter into `now`; cannot fail on Windows XP
            // and later.
            let _ = unsafe { QueryPerformanceCounter(&mut now) };
            self.cut.store(now, Ordering::Relaxed);
            std::mem::take(&mut *parts)
        }
    }

    /// Sessions are named `RWPI-<kind>-<PID>-<process creation time>-<n>`: one per
    /// collector, so instances (and tests) do not share one. Only ordinary
    /// collectors clean up their orphaned sessions. Profilers are left alone.
    const SESSION_PREFIX: &str = "RWPI-";
    /// Most sessions Windows runs at once.
    const MAX_SESSIONS: usize = 64;
    /// Room for a session name in the properties block (`MAX_PATH`, as
    /// `QueryAllTracesW` may return any session's name).
    const NAME_LEN: usize = 260;
    /// `Microsoft-Windows-Kernel-Process`.
    const KERNEL_PROCESS: GUID = GUID::from_u128(0x22fb2cd6_0e7b_422b_a0c7_2fad1fd0e716);
    /// `WINEVENT_KEYWORD_PROCESS`: process start and stop, no threads or images.
    const KEYWORD_PROCESS: u64 = 0x10;
    const EVENT_STARTED: u16 = 1;
    const EVENT_STOPPED: u16 = 2;
    /// `Microsoft-Windows-Kernel-Network`.
    const KERNEL_NETWORK: GUID = GUID::from_u128(0x7dd42a49_5329_4832_8dfd_43d979153a88);
    /// `KERNEL_NETWORK_KEYWORD_IPV4 | KERNEL_NETWORK_KEYWORD_IPV6`.
    const KEYWORD_IP: u64 = 0x10 | 0x20;
    /// `Microsoft-Windows-Kernel-Disk`.
    const KERNEL_DISK: GUID = GUID::from_u128(0xc7bde69a_e1e0_4177_b6ef_283ad1525271);
    /// The provider declares no keywords; its events (read, write, flush) carry
    /// this one.
    const KEYWORD_DISK_IO: u64 = 0x8000_0000_0000_0000;
    /// "%3 bytes read from disk %1", "%3 bytes written to disk %1".
    const DISK_READ: u16 = 10;
    const DISK_WRITE: u16 = 11;
    /// Fixed layout of both events (no manifest templates, as with network):
    /// DiskNumber, IrpFlags, TransferSize, Reserved (u32 each), ByteOffset (u64),
    /// FileObject, Irp (pointers), HighResResponseTime (u64): 48 bytes, measured.
    /// The header names the issuing process and thread (measured: a thread's
    /// unbuffered I/O came with its own process and thread ID; the cache
    /// manager's write-back with System's).
    const DISK_SIZE_OFFSET: usize = 8;
    /// Queued events kept while nobody drains them; older ones are dropped.
    const MAX_QUEUED: usize = 50_000;
    /// `INVALID_PROCESSTRACE_HANDLE`.
    const INVALID_TRACE: u64 = u64::MAX;

    /// Handles the events of a session on its consumer thread.
    trait Consumer: Send + Sync + 'static {
        // ProcessTrace otherwise converts performance-counter stamps to FILETIME.
        const RAW_TIMESTAMPS: bool = false;
        fn on_event(&self, record: &EVENT_RECORD);
    }

    /// A provider to enable, with the keywords that select its events.
    struct Provider {
        guid: GUID,
        keywords: u64,
        level: u8,
    }

    /// A running session with its consumer thread; stopped when dropped.
    struct Session<C: Consumer> {
        /// NUL-terminated.
        name: Vec<u16>,
        session: CONTROLTRACE_HANDLE,
        trace: PROCESSTRACE_HANDLE,
        consumer: Arc<C>,
        /// The `Arc` handed to the callback as its context; reclaimed on drop,
        /// after the consumer thread has ended.
        context: *const C,
        thread: Option<JoinHandle<()>>,
        lost: [AtomicU32; 2],
    }

    // SAFETY: `context` is the raw form of an `Arc<C>` the consumer thread already
    // shares; the session is only started, flushed and stopped through its handles,
    // which any thread may use. Moving it is sound when the consumer may be shared.
    unsafe impl<C: Consumer + Send + Sync> Send for Session<C> {}

    /// `EVENT_TRACE_PROPERTIES` followed by room for the session and log file
    /// names, as `StartTraceW`, `ControlTraceW` and `QueryAllTracesW` want it.
    #[repr(C)]
    struct Properties {
        header: EVENT_TRACE_PROPERTIES,
        name: [u16; NAME_LEN],
        log_file: [u16; NAME_LEN],
    }

    impl Properties {
        fn new() -> Box<Self> {
            let mut p = Box::new(Properties {
                header: EVENT_TRACE_PROPERTIES::default(),
                name: [0; NAME_LEN],
                log_file: [0; NAME_LEN],
            });
            p.header.Wnode.BufferSize = size_of::<Properties>() as u32;
            p.header.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
            p.header.LogFileNameOffset = std::mem::offset_of!(Properties, log_file) as u32;
            p
        }

        /// For starting a session with buffers of `buffer_kb` KB, at most
        /// `max_buffers` of them.
        fn for_session(buffer_kb: u32, max_buffers: u32) -> Box<Self> {
            let mut p = Self::new();
            p.header.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            // Query performance counter timestamps.
            p.header.Wnode.ClientContext = 1;
            p.header.LogFileMode =
                EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;
            p.header.BufferSize = buffer_kb;
            p.header.MinimumBuffers = 2;
            p.header.MaximumBuffers = max_buffers;
            p.header.FlushTimer = 1;
            // A real-time session has no log file.
            p.header.LogFileNameOffset = 0;
            p
        }

        /// The session name `QueryAllTracesW` filled in.
        fn name(&self) -> String {
            let end = self.name.iter().position(|&u| u == 0).unwrap_or(NAME_LEN);
            String::from_utf16_lossy(&self.name[..end])
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Creation time of a process (FILETIME units).
    fn creation_time(process: HANDLE) -> Option<u64> {
        let (mut create, mut exit, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is valid and the out-pointers are writable FILETIMEs.
        unsafe { GetProcessTimes(process, &mut create, &mut exit, &mut kernel, &mut user) }.ok()?;
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Some(ticks(create))
    }

    /// Only a known exit or recycled PID proves a session is orphaned.
    fn owner_gone(pid: u32, create_time: u64) -> bool {
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let process = match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            Ok(process) => process,
            Err(error) => {
                return error.code()
                    == windows::Win32::Foundation::ERROR_INVALID_PARAMETER.to_hresult()
            }
        };
        let gone = creation_time(process).is_some_and(|created| created != create_time);
        // SAFETY: opened above, closed only here.
        let _ = unsafe { CloseHandle(process) };
        gone
    }

    fn session_owner(name: &str) -> Option<(&str, crate::model::process_map::ProcessId)> {
        let mut parts = name.strip_prefix(SESSION_PREFIX)?.split('-');
        let kind = parts.next()?;
        let pid = parts.next()?.parse().ok()?;
        let create_time = parts.next()?.parse().ok()?;
        parts.next()?.parse::<u32>().ok()?;
        (parts.next().is_none() && pid != 0 && create_time != 0).then_some((
            kind,
            crate::model::process_map::ProcessId { pid, create_time },
        ))
    }

    /// A new session name of `kind` for this process.
    fn session_name(kind: &str) -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // SAFETY: the pseudo handle of the current process needs no closing.
        let created = creation_time(unsafe { GetCurrentProcess() }).unwrap_or(0);
        format!(
            "{SESSION_PREFIX}{kind}-{}-{created}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Enumerate without modifying any sessions. A missing name must not
    /// prevent reporting a counter session by its logger ID.
    fn visit_sessions(mut visit: impl FnMut(&Properties)) {
        let mut properties: Vec<Box<Properties>> =
            (0..MAX_SESSIONS).map(|_| Properties::new()).collect();
        let mut pointers: Vec<*mut EVENT_TRACE_PROPERTIES> = properties
            .iter_mut()
            .map(|p| std::ptr::from_mut(&mut p.header))
            .collect();
        let mut count = 0u32;
        // SAFETY: every pointer is a valid properties block with room for both
        // names at the offsets it states; `count` is a valid out-pointer.
        let status = unsafe { QueryAllTracesW(&mut pointers, &mut count) };
        if status != ERROR_SUCCESS {
            tracing::debug!("cannot list trace sessions: {status:?}");
            return;
        }
        for p in properties.iter().take(count as usize) {
            visit(p);
        }
    }

    /// Only ordinary RWPI providers are eligible for orphan cleanup. Never
    /// stop a system logger or a profiling session discovered by enumeration.
    fn stop_leftovers() {
        visit_sessions(|p| {
            if p.header.LogFileMode
                & windows::Win32::System::Diagnostics::Etw::EVENT_TRACE_SYSTEM_LOGGER_MODE
                != 0
            {
                return;
            }
            let name = p.name();
            let Some((
                "Processes" | "Network" | "Disk" | "Files" | "Rundown" | "Energy" | "Gpu",
                owner,
            )) = session_owner(&name)
            else {
                return;
            };
            if owner_gone(owner.pid, owner.create_time) {
                tracing::info!("stopping trace session {name}, left behind by an ended process");
                let _ = control(
                    CONTROLTRACE_HANDLE::default(),
                    &wide(&name),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
        });
    }

    fn check(error: WIN32_ERROR, what: &str) -> anyhow::Result<()> {
        if error == ERROR_SUCCESS {
            Ok(())
        } else {
            Err(windows::core::Error::from(error.to_hresult())).context(what.to_string())
        }
    }

    /// `name` is NUL-terminated; it identifies the session when `session` is the
    /// default (zero) handle.
    fn control(
        session: CONTROLTRACE_HANDLE,
        name: &[u16],
        code: EVENT_TRACE_CONTROL,
    ) -> WIN32_ERROR {
        let mut properties = Properties::new();
        // SAFETY: `properties` is a valid EVENT_TRACE_PROPERTIES with room for the
        // names; `name` is NUL-terminated and outlives the call.
        unsafe { ControlTraceW(session, PCWSTR(name.as_ptr()), &mut properties.header, code) }
    }

    impl<C: Consumer> Session<C> {
        /// Starts a session of `kind` with `providers`, and its consumer thread
        /// handing events to `consumer`. Fails without administrator rights.
        fn start(
            kind: &str,
            providers: &[Provider],
            buffer_kb: u32,
            max_buffers: u32,
            consumer: C,
        ) -> anyhow::Result<Self> {
            stop_leftovers();
            Self::start_configured(
                kind,
                providers,
                Properties::for_session(buffer_kb, max_buffers),
                consumer,
                |_| Ok(()),
            )
        }

        fn start_configured(
            kind: &str,
            providers: &[Provider],
            mut properties: Box<Properties>,
            consumer: C,
            configure: impl FnOnce(CONTROLTRACE_HANDLE) -> anyhow::Result<()>,
        ) -> anyhow::Result<Self> {
            let name = wide(&session_name(kind));
            let mut session = CONTROLTRACE_HANDLE::default();
            // SAFETY: `properties` is valid with room for the name; `name` is
            // NUL-terminated and `session` a valid out-pointer.
            let status =
                unsafe { StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut properties.header) };
            check(status, "StartTraceW")?;

            // From here on the session exists; stop it if anything else fails.
            let started = (|| {
                configure(session)?;
                for provider in providers {
                    // SAFETY: `session` was just started; the GUID outlives the
                    // call.
                    check(
                        unsafe {
                            EnableTraceEx2(
                                session,
                                &provider.guid,
                                EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                                provider.level,
                                provider.keywords,
                                0,
                                0,
                                None,
                            )
                        },
                        "EnableTraceEx2",
                    )?;
                }
                let consumer = Arc::new(consumer);
                let context = Arc::into_raw(consumer.clone());
                let mut logger_name = name.clone();
                let mut logfile = EVENT_TRACE_LOGFILEW {
                    LoggerName: PWSTR(logger_name.as_mut_ptr()),
                    Context: context.cast_mut().cast(),
                    ..Default::default()
                };
                let mode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
                logfile.Anonymous1.ProcessTraceMode = if C::RAW_TIMESTAMPS {
                    mode
                        | windows::Win32::System::Diagnostics::Etw::PROCESS_TRACE_MODE_RAW_TIMESTAMP
                } else {
                    mode
                };
                logfile.Anonymous2.EventRecordCallback = Some(on_event::<C>);
                // SAFETY: `logfile` is valid and its name outlives the call.
                let trace = unsafe { OpenTraceW(&mut logfile) };
                if trace.Value == INVALID_TRACE {
                    // SAFETY: the context was made by Arc::into_raw above and was
                    // not handed to any consumer.
                    drop(unsafe { Arc::from_raw(context) });
                    bail!("OpenTraceW: {}", windows::core::Error::from_win32());
                }
                let trace_value = trace.Value;
                let spawned = std::thread::Builder::new()
                    .name(format!("{kind}-events"))
                    .spawn(move || {
                        let trace = PROCESSTRACE_HANDLE { Value: trace_value };
                        // SAFETY: the handle was opened by OpenTraceW; the call
                        // returns when the session stops or the trace is closed.
                        let status = unsafe { ProcessTrace(&[trace], None, None) };
                        if status != ERROR_SUCCESS {
                            tracing::debug!("ProcessTrace ended: {status:?}");
                        }
                    });
                let thread = match spawned {
                    Ok(thread) => thread,
                    Err(e) => {
                        // SAFETY: opened above; no consumer thread uses it.
                        let _ = unsafe { CloseTrace(trace) };
                        // SAFETY: made by Arc::into_raw above, used by no thread.
                        drop(unsafe { Arc::from_raw(context) });
                        return Err(e).context("starting the event consumer thread");
                    }
                };
                Ok(Session {
                    name: name.clone(),
                    session,
                    trace,
                    consumer,
                    context,
                    thread: Some(thread),
                    lost: Default::default(),
                })
            })();
            if started.is_err() {
                let _ = control(session, &name, EVENT_TRACE_CONTROL_STOP);
            }
            started
        }

        /// Asks `provider` to replay the state it tracks (its "rundown" events,
        /// opcode DCStart), as a snapshot of what exists now.
        fn capture_state(&self, provider: &Provider) -> anyhow::Result<()> {
            // SAFETY: the session is running; the GUID outlives the call.
            check(
                unsafe {
                    EnableTraceEx2(
                        self.session,
                        &provider.guid,
                        EVENT_CONTROL_CODE_CAPTURE_STATE.0,
                        provider.level,
                        provider.keywords,
                        0,
                        0,
                        None,
                    )
                },
                "EnableTraceEx2(capture state)",
            )
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        fn flush(&self) -> [u32; 2] {
            if self.stopped() {
                return [0, 0];
            }
            let mut properties = Properties::new();
            // SAFETY: this session owns the live handle and terminated name.
            // The writable properties block includes room for both names.
            let status = unsafe {
                ControlTraceW(
                    self.session,
                    PCWSTR(self.name.as_ptr()),
                    &mut properties.header,
                    EVENT_TRACE_CONTROL_FLUSH,
                )
            };
            if status != ERROR_SUCCESS {
                tracing::debug!("flushing a trace session failed: {status:?}");
                return [0, 0];
            }
            let counts = [
                properties.header.EventsLost,
                properties.header.RealTimeBuffersLost,
            ];
            let delta = std::array::from_fn(|i| {
                counts[i].wrapping_sub(self.lost[i].swap(counts[i], Ordering::Relaxed))
            });
            if delta != [0, 0] {
                tracing::warn!(events=delta[0], buffers=delta[1], session=%String::from_utf16_lossy(&self.name[..self.name.len()-1]), "ETW data lost");
            }
            delta
        }

        fn stopped(&self) -> bool {
            self.thread.as_ref().is_none_or(JoinHandle::is_finished)
        }
    }

    impl<C: Consumer> Drop for Session<C> {
        fn drop(&mut self) {
            // After an external stop the handle is invalid. Use the unique
            // session name in case the consumer stopped before the logger.
            let handle = if self.stopped() {
                CONTROLTRACE_HANDLE::default()
            } else {
                self.session
            };
            let _ = control(handle, &self.name, EVENT_TRACE_CONTROL_STOP);
            // SAFETY: the handle came from OpenTraceW and is closed only here;
            // closing it ends ProcessTrace if stopping the session did not.
            let _ = unsafe { CloseTrace(self.trace) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            // SAFETY: made by Arc::into_raw in `start`; the consumer thread, the
            // only other user, has ended.
            drop(unsafe { Arc::from_raw(self.context) });
        }
    }

    /// Called by `ProcessTrace` on the consumer thread for every event.
    unsafe extern "system" fn on_event<C: Consumer>(record: *mut EVENT_RECORD) {
        // SAFETY: ETW passes a valid record for the duration of the call; its
        // context is the consumer `Session::start` handed over, alive until the
        // consumer thread (this one) has ended.
        let (record, consumer) = unsafe { (&*record, &*(*record).UserContext.cast::<C>()) };
        consumer.on_event(record);
    }

    /// Process start and exit events, queued for [`ProcessEvents::drain`].
    pub(crate) struct ProcessEvents {
        session: Session<ProcessQueue>,
    }

    #[derive(Default)]
    struct ProcessQueue(Mutex<VecDeque<ProcessEvent>>);

    impl Consumer for ProcessQueue {
        fn on_event(&self, record: &EVENT_RECORD) {
            if record.EventHeader.ProviderId != KERNEL_PROCESS {
                return;
            }
            let event = match record.EventHeader.EventDescriptor.Id {
                EVENT_STARTED => started(record),
                EVENT_STOPPED => stopped(record),
                _ => None,
            };
            let Some(event) = event else { return };
            let mut queue = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            if queue.len() >= MAX_QUEUED {
                queue.pop_front();
            }
            queue.push_back(event);
        }
    }

    impl ProcessEvents {
        pub(crate) fn stopped(&self) -> bool {
            self.session.stopped()
        }

        /// Starts a session and its consumer thread. Fails without administrator
        /// rights.
        pub(crate) fn start() -> anyhow::Result<Self> {
            let providers = [Provider {
                guid: KERNEL_PROCESS,
                keywords: KEYWORD_PROCESS,
                level: TRACE_LEVEL_INFORMATION as u8,
            }];
            // KB; process events are rare and small.
            let session = Session::start("Processes", &providers, 8, 16, ProcessQueue::default())?;
            Ok(Self { session })
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        pub(crate) fn flush(&self) {
            self.session.flush();
        }

        /// The events received so far, oldest first.
        pub(crate) fn drain(&self) -> Vec<ProcessEvent> {
            self.session
                .consumer
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(..)
                .collect()
        }
    }

    /// Bytes sent and received per process ID, added up as events arrive, for
    /// [`NetworkEvents::take`].
    pub(crate) struct NetworkEvents {
        session: Session<TrafficCounter>,
    }

    #[derive(Default)]
    struct TrafficCounter {
        by_pid: Split<HashMap<u32, Traffic>>,
        /// Events counted, for measuring the session's cost.
        events: std::sync::atomic::AtomicU64,
    }

    /// TCP and UDP send/receive events start with PID, size, destination and
    /// source. Both addresses are in network byte order. Reading fixed offsets
    /// avoids a TDH property lookup per packet on busy links.
    fn network_event(id: u16, data: &[u8]) -> Option<(u32, u32, bool, bool)> {
        // Event 18 ("copied on behalf of user") repeats received data.
        let (sent, ipv6) = match id {
            10 | 42 => (true, false),
            11 | 43 => (false, false),
            26 | 58 => (true, true),
            27 | 59 => (false, true),
            _ => return None,
        };
        let (pid, data) = data.split_first_chunk::<4>()?;
        let (size, addresses) = data.split_first_chunk::<4>()?;
        let loopback = if ipv6 {
            let (dst, src) = addresses.split_first_chunk::<16>()?;
            let src = src.first_chunk::<16>()?;
            // Dual-stack sockets can report IPv4-mapped loopback addresses.
            [dst, src]
                .into_iter()
                .any(|addr| std::net::Ipv6Addr::from(*addr).to_canonical().is_loopback())
        } else {
            let pair = addresses.first_chunk::<8>()?;
            pair[0] == 127 || pair[4] == 127
        };
        Some((
            u32::from_le_bytes(*pid),
            u32::from_le_bytes(*size),
            sent,
            loopback,
        ))
    }

    impl Consumer for TrafficCounter {
        fn on_event(&self, record: &EVENT_RECORD) {
            if record.EventHeader.ProviderId != KERNEL_NETWORK {
                return;
            }
            let id = record.EventHeader.EventDescriptor.Id;
            if record.UserData.is_null() {
                return;
            }
            // SAFETY: ETW keeps UserDataLength bytes valid during this callback.
            let data = unsafe {
                std::slice::from_raw_parts(
                    record.UserData.cast::<u8>(),
                    usize::from(record.UserDataLength),
                )
            };
            let Some((pid, size, sent, loopback)) = network_event(id, data) else {
                return;
            };
            self.events.fetch_add(1, Ordering::Relaxed);
            self.by_pid.add(record.EventHeader.TimeStamp, |by_pid| {
                let traffic = by_pid.entry(pid).or_default();
                if sent {
                    traffic.sent += u64::from(size);
                    if loopback {
                        traffic.loopback_sent += u64::from(size);
                    }
                } else {
                    traffic.received += u64::from(size);
                    if loopback {
                        traffic.loopback_received += u64::from(size);
                    }
                }
            });
        }
    }

    impl NetworkEvents {
        pub(crate) fn stopped(&self) -> bool {
            self.session.stopped()
        }

        /// Starts a session and its consumer thread. Fails without administrator
        /// rights.
        pub(crate) fn start() -> anyhow::Result<Self> {
            let providers = [Provider {
                guid: KERNEL_NETWORK,
                keywords: KEYWORD_IP,
                level: TRACE_LEVEL_INFORMATION as u8,
            }];
            // A busy link logs thousands of events per second; 64 KB buffers hold
            // ~1,300 of them each.
            let session = Session::start("Network", &providers, 64, 64, TrafficCounter::default())?;
            Ok(Self { session })
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        pub(crate) fn flush(&self) {
            self.session.flush();
        }

        /// The traffic per process ID since the previous call, before the
        /// latest `cut` and after it, and the number of events it came from.
        pub(crate) fn take(&self) -> ([HashMap<u32, Traffic>; 2], u64) {
            let counter = &self.session.consumer;
            (
                counter.by_pid.take(),
                counter.events.swap(0, Ordering::Relaxed),
            )
        }

        /// As `take` (without the count), then splits what comes next at now.
        pub(crate) fn cut(&self) -> [HashMap<u32, Traffic>; 2] {
            self.session.consumer.by_pid.cut()
        }
    }

    /// Bytes read from and written to physical disks per issuing process ID,
    /// added up as events arrive, for [`DiskEvents::take`].
    pub(crate) struct DiskEvents {
        session: Session<DiskCounter>,
    }

    #[derive(Default)]
    struct DiskCounter {
        by_process: Split<HashMap<u32, DiskBytes>>,
        /// Events counted, for measuring the session's cost.
        events: std::sync::atomic::AtomicU64,
    }

    impl Consumer for DiskCounter {
        fn on_event(&self, record: &EVENT_RECORD) {
            if record.EventHeader.ProviderId != KERNEL_DISK {
                return;
            }
            let read = match record.EventHeader.EventDescriptor.Id {
                DISK_READ => true,
                DISK_WRITE => false,
                _ => return,
            };
            if usize::from(record.UserDataLength) < DISK_SIZE_OFFSET + 4
                || record.UserData.is_null()
            {
                return;
            }
            // SAFETY: the record's user data holds `UserDataLength` bytes (checked
            // above to reach the size), valid for this callback.
            let data = unsafe {
                std::slice::from_raw_parts(record.UserData.cast::<u8>().add(DISK_SIZE_OFFSET), 4)
            };
            let size = u64::from(u32::from_le_bytes([data[0], data[1], data[2], data[3]]));
            self.events.fetch_add(1, Ordering::Relaxed);
            let header = &record.EventHeader;
            self.by_process.add(header.TimeStamp, |by_process| {
                let bytes = by_process.entry(header.ProcessId).or_default();
                if read {
                    bytes.read += size;
                } else {
                    bytes.written += size;
                }
            });
        }
    }

    impl DiskEvents {
        pub(crate) fn stopped(&self) -> bool {
            self.session.stopped()
        }

        /// Starts a session and its consumer thread. Fails without administrator
        /// rights.
        pub(crate) fn start() -> anyhow::Result<Self> {
            let providers = [Provider {
                guid: KERNEL_DISK,
                keywords: KEYWORD_DISK_IO,
                level: TRACE_LEVEL_INFORMATION as u8,
            }];
            // One event per disk operation; a fast NVMe disk does tens of
            // thousands per second under load.
            let session = Session::start("Disk", &providers, 64, 64, DiskCounter::default())?;
            Ok(Self { session })
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        pub(crate) fn flush(&self) {
            self.session.flush();
        }

        /// The I/O per process ID since the previous call, before the latest
        /// `cut` and after it, and the number of events it came from.
        pub(crate) fn take(&self) -> ([HashMap<u32, DiskBytes>; 2], u64) {
            let counter = &self.session.consumer;
            (
                counter.by_process.take(),
                counter.events.swap(0, Ordering::Relaxed),
            )
        }

        /// As `take` (without the count), then splits what comes next at now.
        pub(crate) fn cut(&self) -> [HashMap<u32, DiskBytes>; 2] {
            self.session.consumer.by_process.cut()
        }
    }

    /// `Microsoft-Windows-Energy-Estimation-Engine` (E3).
    const ENERGY_ESTIMATION: GUID = GUID::from_u128(0xddcc3826_a68a_4e0d_bcfd_9c06c27c6948);
    /// Task "QueryStats": one estimate cycle, from its Start to its Stop, with
    /// an `EnergyEstimate` event per application in between.
    const E3_QUERY_STATS: u16 = 3;
    /// Task "UnknownEnergy": energy E3 could not attribute.
    const E3_UNKNOWN_ENERGY: u16 = 15;
    const OPCODE_START: u8 = 1;
    const OPCODE_STOP: u8 = 2;
    /// Opcode "EnergyEstimate" (also used by task "CommittedStats", which
    /// repeats committed records without energies).
    const E3_OPCODE_ESTIMATE: u8 = 10;
    /// Opcode "UnknownEnergy".
    const E3_OPCODE_UNKNOWN: u8 = 25;
    /// Cycles kept while nobody takes them (E3 estimates about once a minute).
    const MAX_ENERGY_EVENTS: usize = 32;

    /// Windows' energy estimates, a cycle at a time, for [`EnergyEvents::take`].
    pub(crate) struct EnergyEvents {
        session: Session<EnergyQueue>,
    }

    #[derive(Default)]
    struct EnergyQueue {
        /// The cycle being received, from its Start event on.
        current: Mutex<Option<EnergyCycle>>,
        done: Mutex<VecDeque<EnergyEvent>>,
        /// The latest cycle and unknown energy, taken or not, for clients that
        /// join later.
        latest: Mutex<(Option<EnergyCycle>, Option<UnknownEnergy>)>,
    }

    impl EnergyQueue {
        fn push(&self, event: EnergyEvent) {
            {
                let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
                match &event {
                    EnergyEvent::Cycle(cycle) => latest.0 = Some(cycle.clone()),
                    EnergyEvent::Unknown(unknown) => latest.1 = Some(*unknown),
                }
            }
            let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
            if done.len() >= MAX_ENERGY_EVENTS {
                done.pop_front();
            }
            done.push_back(event);
        }
    }

    impl Consumer for EnergyQueue {
        fn on_event(&self, record: &EVENT_RECORD) {
            if record.EventHeader.ProviderId != ENERGY_ESTIMATION {
                return;
            }
            let descriptor = &record.EventHeader.EventDescriptor;
            let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
            match (descriptor.Task, descriptor.Opcode) {
                (E3_QUERY_STATS, OPCODE_START) => *current = Some(EnergyCycle::default()),
                (E3_QUERY_STATS, E3_OPCODE_ESTIMATE) => {
                    if let Some(energy) = energy_record(record) {
                        let cycle = current.get_or_insert_with(EnergyCycle::default);
                        cycle.duration_ms = cycle.duration_ms.max(energy.1);
                        cycle.records.push(energy.0);
                    }
                }
                (E3_QUERY_STATS, OPCODE_STOP) => {
                    if let Some(mut cycle) = current.take() {
                        if cycle.duration_ms > 0 && !cycle.records.is_empty() {
                            // ProcessTrace supplies FILETIME. A client can receive
                            // this same estimate again when rejoining the service.
                            cycle.ended_at = record.EventHeader.TimeStamp as u64;
                            self.push(EnergyEvent::Cycle(cycle));
                        }
                    }
                }
                (E3_UNKNOWN_ENERGY, E3_OPCODE_UNKNOWN) => {
                    let unknown = UnknownEnergy {
                        duration: number(record, "TotalDuration").unwrap_or(0),
                        energy: number(record, "UnknownEnergy").unwrap_or(0),
                        scale: number(record, "ScaleFactor").unwrap_or(0),
                    };
                    if unknown.duration > 0 && unknown.scale > 0 {
                        drop(current);
                        self.push(EnergyEvent::Unknown(unknown));
                    }
                }
                _ => {}
            }
        }
    }

    /// An `EnergyEstimate` event's record and the interval it covers (ms).
    fn energy_record(record: &EVENT_RECORD) -> Option<(EnergyRecord, u64)> {
        let get = |name| number(record, name).unwrap_or(0);
        let app = property_bytes(record, "AppName")
            .map(|bytes| utf16(&bytes))
            .unwrap_or_default();
        Some((
            EnergyRecord {
                app,
                cpu: get("CpuEnergy"),
                gpu: get("GpuEnergy"),
                display: get("DisplayEnergy"),
                disk: get("DiskEnergy"),
                network: get("NetworkEnergy"),
                mbb: get("MbbEnergy"),
                npu: get("NpuEnergy"),
                loss: get("LossEnergy"),
                other: get("OtherEnergy"),
                emi: get("EmiEnergy"),
            },
            number(record, "TimeInMSec")?,
        ))
    }

    impl EnergyEvents {
        pub(crate) fn stopped(&self) -> bool {
            self.session.stopped()
        }

        /// Starts a session and its consumer thread. Fails without administrator
        /// rights.
        pub(crate) fn start() -> anyhow::Result<Self> {
            let providers = [Provider {
                guid: ENERGY_ESTIMATION,
                keywords: u64::MAX,
                level: TRACE_LEVEL_VERBOSE as u8,
            }];
            // A few hundred small events a minute.
            let session = Session::start("Energy", &providers, 16, 16, EnergyQueue::default())?;
            Ok(Self { session })
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        pub(crate) fn flush(&self) {
            self.session.flush();
        }

        /// The latest cycle and unknown energy received, whoever took them.
        pub(crate) fn latest(&self) -> Vec<EnergyEvent> {
            let latest = self
                .session
                .consumer
                .latest
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let cycle = latest.0.clone().map(EnergyEvent::Cycle);
            let unknown = latest.1.map(EnergyEvent::Unknown);
            cycle.into_iter().chain(unknown).collect()
        }

        /// The cycles and unknown energy received since the previous call.
        pub(crate) fn take(&self) -> Vec<EnergyEvent> {
            self.session
                .consumer
                .done
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(..)
                .collect()
        }
    }

    const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
    /// A replayed allocation (`AdapterAllocation`): global handle, size, creator,
    /// adapter.
    const DXG_ADAPTER_ALLOCATION: u16 = 35;
    /// A process's (device's) replayed reference to an allocation
    /// (`DeviceAllocation`), shared ones opened by other processes included.
    const DXG_DEVICE_ALLOCATION: u16 = 38;
    const DXG_REPORT_SEGMENT: u16 = 78;
    /// Segment placements. `ReportCommittedAllocation` names a device allocation
    /// and has the Info opcode even during rundown. The other two name globals.
    const DXG_COMMITTED_ALLOCATION: u16 = 80;
    const DXG_COMMITTED_GLOBAL_ALLOCATION: u16 = 227;
    const DXG_MARKED_GLOBAL_ALLOCATION: u16 = 391;
    /// An adapter's pointer and LUID (`DpiReportAdapter`).
    const DXG_REPORT_ADAPTER: u16 = 110;
    /// `win:DC_Start`: the opcode of replayed (rundown) events.
    const OPCODE_DC_START: u8 = 3;

    /// Segment IDs start at one. A missing or out-of-range ID has no known bit.
    fn segment_bit(id: Option<u64>) -> u32 {
        match id {
            Some(i @ 1..=32) => 1 << (i - 1),
            _ => 0,
        }
    }

    #[derive(Default)]
    struct Placement {
        segments: u32,
        pinned: u32,
    }

    struct Allocation {
        size: u64,
        creator: u32,
        adapter: u64,
        supported: u32,
    }

    /// What the graphics kernel's replay says about allocations.
    #[derive(Default)]
    struct GpuState {
        /// By global allocation handle.
        allocations: HashMap<u64, Allocation>,
        /// By global allocation handle: the PIDs referencing it.
        users: HashMap<u64, BTreeSet<u32>>,
        /// A device's allocation handle and the global one it stands for.
        device_allocations: HashMap<u64, u64>,
        /// A segment can be reported before the device-to-global mapping.
        committed_devices: HashMap<u64, Placement>,
        resident_globals: HashMap<u64, Placement>,
        /// Dedicated segment mask per adapter pointer.
        dedicated: HashMap<u64, u32>,
        /// Adapter pointer to LUID.
        adapters: HashMap<u64, u64>,
    }

    impl GpuState {
        fn into_allocations(mut self) -> Vec<GpuAllocation> {
            // Several devices can report the same bytes. Resolve them only after
            // rundown and count each global allocation once, including marked
            // pages still occupying a segment after the residency request ended.
            for (device, placement) in self.committed_devices {
                if let Some(&global) = self.device_allocations.get(&device) {
                    let p = self.resident_globals.entry(global).or_default();
                    p.segments |= placement.segments;
                    p.pinned |= placement.pinned;
                }
            }
            self.allocations
                .into_iter()
                .map(|(global, a)| {
                    let dedicated = self.dedicated.get(&a.adapter).copied().unwrap_or(0);
                    let placement = self.resident_globals.get(&global);
                    GpuAllocation {
                        adapter: self.adapters.get(&a.adapter).copied().unwrap_or(0),
                        size: a.size,
                        creator: a.creator,
                        users: self
                            .users
                            .get(&global)
                            .map(|u| u.iter().copied().collect())
                            .unwrap_or_default(),
                        resident: placement.is_some(),
                        pinned_vram: placement.is_some_and(|p| p.pinned & dedicated != 0),
                        vram_only: a.supported != 0
                            && a.supported & !dedicated == 0
                            && placement.is_some_and(|p| p.segments & dedicated != 0),
                    }
                })
                .collect()
        }

        /// Returns whether this event is part of the allocation replay.
        fn record(&mut self, id: u16, opcode: u8, u64_of: impl Fn(&str) -> Option<u64>) -> bool {
            let replayed = opcode == OPCODE_DC_START;
            match id {
                DXG_ADAPTER_ALLOCATION if replayed => {
                    if let (Some(global), Some(size)) =
                        (u64_of("hVidMmGlobalAlloc"), u64_of("allocSize"))
                    {
                        let creator = u64_of("hProcessId").unwrap_or(0) as u32;
                        let adapter = u64_of("pDxgAdapter").unwrap_or(0);
                        // WDDM 2+ uses SupportedWriteSegmentSet for both reads
                        // and writes. Preferred and eviction segments differ.
                        let supported = u64_of("dwWriteSegment").unwrap_or(0) as u32;
                        self.allocations.insert(
                            global,
                            Allocation {
                                size,
                                creator,
                                adapter,
                                supported,
                            },
                        );
                    }
                }
                DXG_DEVICE_ALLOCATION if replayed => {
                    if let Some(global) = u64_of("hVidMmGlobalAlloc") {
                        let pid = u64_of("hProcessId").unwrap_or(0) as u32;
                        self.users.entry(global).or_default().insert(pid);
                        if let Some(device) = u64_of("hVidMmAlloc") {
                            self.device_allocations.insert(device, global);
                        }
                    }
                }
                DXG_REPORT_SEGMENT => {
                    if let (Some(adapter), Some(flags)) = (u64_of("pDxgAdapter"), u64_of("Flags")) {
                        // DXGK_SEGMENTFLAGS: exclude apertures and segments
                        // populated from system memory.
                        if flags & (0x1 | 0x40) == 0 {
                            *self.dedicated.entry(adapter).or_default() |=
                                segment_bit(u64_of("ulSegmentId"));
                        }
                    }
                }
                DXG_COMMITTED_ALLOCATION => {
                    if let Some(handle) = u64_of("hAllocationHandle") {
                        let segment = segment_bit(u64_of("ulSegmentId"));
                        let p = self.committed_devices.entry(handle).or_default();
                        p.segments |= segment;
                        if u64_of("Pinned").is_some_and(|v| v != 0) {
                            p.pinned |= segment;
                        }
                    }
                }
                DXG_COMMITTED_GLOBAL_ALLOCATION | DXG_MARKED_GLOBAL_ALLOCATION if replayed => {
                    if let Some(global) = u64_of("hGlobalAllocationHandle") {
                        self.resident_globals.entry(global).or_default().segments |=
                            segment_bit(u64_of("ulSegmentId"));
                    }
                }
                DXG_REPORT_ADAPTER => {
                    if let (Some(pointer), Some(luid)) =
                        (u64_of("pDxgAdapter"), u64_of("AdapterLuid"))
                    {
                        self.adapters.insert(pointer, luid);
                    }
                    return false;
                }
                _ => return false,
            }
            true
        }
    }

    #[derive(Default)]
    struct GpuRundown {
        state: Mutex<GpuState>,
        /// Replayed events seen, to tell when the replay is over.
        events: std::sync::atomic::AtomicU64,
    }

    impl Consumer for GpuRundown {
        fn on_event(&self, record: &EVENT_RECORD) {
            let header = &record.EventHeader;
            if header.ProviderId != DXGKRNL {
                return;
            }
            let event = &header.EventDescriptor;
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.record(event.Id, event.Opcode, |name| number(record, name)) {
                self.events.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Every GPU and NPU allocation with its size, creator, users and residency, from
    /// the graphics kernel's replay of its state (`Microsoft-Windows-DxgKrnl`,
    /// capture state). A session runs only for the snapshot: it ends once no
    /// replayed event arrived for `quiet`, or after `limit`. Needs administrator
    /// rights.
    pub(crate) fn gpu_allocations(
        quiet: std::time::Duration,
        limit: std::time::Duration,
    ) -> anyhow::Result<Vec<GpuAllocation>> {
        let provider = Provider {
            guid: DXGKRNL,
            keywords: u64::MAX,
            level: TRACE_LEVEL_VERBOSE as u8,
        };
        // The replay is ~10,000 events per thousand allocations, in bursts.
        let session = Session::start(
            "Gpu",
            std::slice::from_ref(&provider),
            1024,
            512,
            GpuRundown::default(),
        )?;
        session.capture_state(&provider)?;
        let started = std::time::Instant::now();
        let (mut seen, mut changed) = (0, std::time::Instant::now());
        while started.elapsed() < limit {
            std::thread::sleep(std::time::Duration::from_millis(50));
            session.flush();
            let now = session.consumer.events.load(Ordering::Relaxed);
            if now != seen {
                (seen, changed) = (now, std::time::Instant::now());
            } else if seen > 0 && changed.elapsed() >= quiet {
                break;
            }
        }
        let consumer = session.consumer.clone();
        drop(session);
        let state = std::mem::take(
            &mut *consumer
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner),
        );
        Ok(state.into_allocations())
    }

    fn started(record: &EVENT_RECORD) -> Option<ProcessEvent> {
        Some(ProcessEvent::Started {
            pid: property(record, "ProcessID")?,
            create_time: property(record, "CreateTime")?,
            parent_pid: property(record, "ParentProcessID")?,
            image: property_bytes(record, "ImageName")
                .map(|bytes| {
                    let units: Vec<u16> = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .take_while(|&u| u != 0)
                        .collect();
                    String::from_utf16_lossy(&units)
                })
                .unwrap_or_default(),
        })
    }

    fn stopped(record: &EVENT_RECORD) -> Option<ProcessEvent> {
        Some(ProcessEvent::Stopped {
            pid: property(record, "ProcessID")?,
            create_time: property(record, "CreateTime")?,
            exit_time: property(record, "ExitTime").unwrap_or(0),
            exit_code: property(record, "ExitCode").unwrap_or(0),
            // Version 0 of the event has no counters.
            cycles: property(record, "CPUCycleCount").unwrap_or(0),
            transfers_kib: property(record, "ReadTransferKiloBytes")
                .zip(property(record, "WriteTransferKiloBytes"))
                .map(|(read, write)| [read, write]),
            read_operations: u64::from(property::<u32>(record, "ReadOperationCount").unwrap_or(0)),
            write_operations: u64::from(
                property::<u32>(record, "WriteOperationCount").unwrap_or(0),
            ),
            hard_faults: property(record, "HardFaultCount").unwrap_or(0),
            image: property_bytes(record, "ImageName")
                .map(|bytes| {
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    String::from_utf8_lossy(&bytes[..end]).into_owned()
                })
                .unwrap_or_default(),
        })
    }

    /// The raw bytes of property `name`, decoded by TDH from the provider's
    /// manifest, so every version of the event is read the same way.
    fn property_bytes(record: &EVENT_RECORD, name: &str) -> Option<Vec<u8>> {
        let name = wide(name);
        let descriptor = [PROPERTY_DATA_DESCRIPTOR {
            PropertyName: name.as_ptr() as u64,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        }];
        let mut size = 0u32;
        // SAFETY: `record` is valid for this callback; the descriptor's name is
        // NUL-terminated and outlives the call.
        if unsafe { TdhGetPropertySize(record, None, &descriptor, &mut size) } != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: as above; `buf` holds the size TDH asked for.
        (unsafe { TdhGetProperty(record, None, &descriptor, &mut buf) } == 0).then_some(buf)
    }

    /// A fixed-size property: `u32`, `u64` (also FILETIME).
    fn property<T: FromLe>(record: &EVENT_RECORD, name: &str) -> Option<T> {
        T::from_le(&property_bytes(record, name)?)
    }

    /// An unsigned integer property of whichever width the manifest gives it
    /// (1, 2, 4 or 8 bytes).
    fn number(record: &EVENT_RECORD, name: &str) -> Option<u64> {
        let bytes = property_bytes(record, name)?;
        let mut le = [0u8; 8];
        let n = bytes.len();
        (matches!(n, 1 | 2 | 4 | 8)).then(|| {
            le[..n].copy_from_slice(&bytes);
            u64::from_le_bytes(le)
        })
    }

    /// A UTF-16 string property, up to its NUL.
    fn utf16(bytes: &[u8]) -> String {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        String::from_utf16_lossy(&units)
    }

    trait FromLe: Sized {
        fn from_le(bytes: &[u8]) -> Option<Self>;
    }

    impl FromLe for u32 {
        fn from_le(bytes: &[u8]) -> Option<Self> {
            Some(u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?))
        }
    }

    impl FromLe for u64 {
        fn from_le(bytes: &[u8]) -> Option<Self> {
            Some(u64::from_le_bytes(bytes.get(..8)?.try_into().ok()?))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{Read, Write};
        use std::time::{Duration, Instant};

        #[test]
        fn session_owner_requires_a_complete_rwpi_name() {
            let (kind, id) = session_owner("RWPI-Cache-44-9876-0").unwrap();
            assert_eq!((kind, id.pid, id.create_time), ("Cache", 44, 9876));
            for name in [
                "Profiler-Cache-44-9876-0",
                "RWPI-Cache-44-9876",
                "RWPI-Cache-44-0-0",
                "RWPI-Cache-44-9876-0-extra",
                "RWPI-Cache-44-9876-test",
            ] {
                assert!(session_owner(name).is_none());
            }
        }

        #[test]
        fn gpu_pinning_and_supported_segments_are_independent() {
            let mut state = GpuState::default();
            for (id, flags) in [(1, 1), (2, 0), (3, 0x40), (32, 0)] {
                state.record(78, 0, |key| match key {
                    "ulSegmentId" => Some(id),
                    "Flags" => Some(flags),
                    "pDxgAdapter" => Some(9),
                    _ => None,
                });
            }
            for (id, segment, supported, pin, expected) in [
                (1, 2, 2, 1, (true, true)),
                (2, 2, 3, 1, (true, false)),
                (3, 2, 2, 0, (false, true)),
                (4, 1, 1, 1, (false, false)),
                (5, 3, 4, 1, (false, false)),
                (6, 2, 0, 0, (false, false)),
                (7, 32, 1 << 31, 1, (true, true)),
                (8, 33, 2, 1, (false, false)),
            ] {
                let mut sample = GpuState {
                    dedicated: state.dedicated.clone(),
                    ..Default::default()
                };
                sample.record(35, 3, |key| match key {
                    "pDxgAdapter" => Some(9),
                    "hVidMmGlobalAlloc" => Some(id),
                    "allocSize" => Some(4096),
                    "dwWriteSegment" => Some(supported),
                    _ => None,
                });
                sample.device_allocations.insert(100, id);
                sample.record(80, 0, |key| match key {
                    "ulSegmentId" => Some(segment),
                    "Pinned" => Some(pin),
                    "hAllocationHandle" => Some(100),
                    _ => None,
                });
                let a = &sample.into_allocations()[0];
                assert_eq!((a.pinned_vram, a.vram_only), expected, "case {id}");
            }
        }

        #[test]
        fn gpu_residency_counts_each_segment_placement_once() {
            let mut state = GpuState::default();
            // ReportCommittedAllocation uses Info, even during capture state.
            // The two devices refer to the same shared surface, mapped later.
            for device in [10, 11] {
                state.record(80, 0, |key| (key == "hAllocationHandle").then_some(device));
            }
            state.record(227, 3, |key| {
                (key == "hGlobalAllocationHandle").then_some(2)
            });
            state.record(391, 3, |key| {
                (key == "hGlobalAllocationHandle").then_some(3)
            });
            // A MakeResident reference alone does not prove physical placement.
            state.record(374, 3, |key| (key == "pVidMmAlloc").then_some(12));
            for (device, global, pid) in [(10, 1, 7), (11, 1, 8), (12, 4, 7)] {
                state.record(38, 3, |key| match key {
                    "hVidMmAlloc" => Some(device),
                    "hVidMmGlobalAlloc" => Some(global),
                    "hProcessId" => Some(pid),
                    _ => None,
                });
            }
            for (global, size) in [(1, 100), (2, 20), (3, 300), (4, 400)] {
                state.allocations.insert(
                    global,
                    Allocation {
                        size,
                        creator: 7,
                        adapter: 1,
                        supported: 0,
                    },
                );
            }
            let allocations = state.into_allocations();
            let shares = crate::model::gpu::split(&allocations, |a| a.resident);
            assert_eq!(shares[&7].fair, 50 + 20 + 300);
            assert_eq!(shares[&8].fair, 50);
            assert_eq!(allocations.iter().map(|a| a.size).sum::<u64>(), 820);
        }

        #[test]
        fn network_events_identify_loopback_in_either_direction() {
            let mut data = [0u8; 40];
            data[..4].copy_from_slice(&123u32.to_le_bytes());
            data[4..8].copy_from_slice(&456u32.to_le_bytes());
            for id in [10, 11, 42, 43] {
                let sent = matches!(id, 10 | 42);
                data[8..16].copy_from_slice(&[192, 0, 2, 127, 10, 0, 0, 1]);
                assert_eq!(
                    network_event(id, &data[..16]),
                    Some((123, 456, sent, false))
                );
                data[12] = 127;
                assert_eq!(network_event(id, &data[..16]), Some((123, 456, sent, true)));
                data[8..16].copy_from_slice(&[127, 1, 2, 3, 10, 0, 0, 1]);
                assert_eq!(network_event(id, &data[..16]), Some((123, 456, sent, true)));
                assert_eq!(network_event(id, &data[..15]), None);
            }
            for id in [26, 27, 58, 59] {
                let sent = matches!(id, 26 | 58);
                data[8..24].copy_from_slice(&0x20010db8000000000000000000000001u128.to_be_bytes());
                data[24..].copy_from_slice(&std::net::Ipv6Addr::LOCALHOST.octets());
                assert_eq!(network_event(id, &data), Some((123, 456, sent, true)));
                data[39] = 2;
                assert_eq!(network_event(id, &data), Some((123, 456, sent, false)));
                let mapped = std::net::Ipv4Addr::LOCALHOST.to_ipv6_mapped();
                data[8..24].copy_from_slice(&mapped.octets());
                assert_eq!(network_event(id, &data), Some((123, 456, sent, true)));
                assert_eq!(network_event(id, &data[..39]), None);
            }
            assert_eq!(network_event(18, &data), None);
        }

        #[test]
        fn a_split_tells_events_by_their_time_not_their_arrival() {
            let split: Split<Vec<i64>> = Split::default();
            split.add(5, |v| v.push(5));
            assert_eq!(split.take(), [vec![], vec![5]], "never cut: all after");
            let mut before = 0;
            // SAFETY: writes the counter into `before`.
            let _ = unsafe { QueryPerformanceCounter(&mut before) };
            split.add(before, |v| v.push(1));
            assert_eq!(split.cut(), [vec![], vec![1]], "taken at the cut");
            // Arriving after the cut: one stamped before it, one after.
            split.add(before, |v| v.push(2));
            split.add(i64::MAX, |v| v.push(3));
            assert_eq!(split.take(), [vec![2], vec![3]]);
        }

        /// Needs administrator rights; without them it checks only that starting
        /// fails cleanly.
        #[test]
        fn reports_a_short_lived_process_start_and_exit() {
            let events = match ProcessEvents::start() {
                Ok(events) => events,
                Err(e) => {
                    assert!(
                        !crate::collectors::elevation::is_elevated(),
                        "elevated, yet the session failed: {e:#}"
                    );
                    eprintln!("not elevated, skipped: {e:#}");
                    return;
                }
            };
            let child = std::process::Command::new(r"C:\Windows\System32\whoami.exe")
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("spawn");
            let pid = child.id();
            let output = child.wait_with_output().expect("wait");
            assert!(output.status.success());
            let deadline = Instant::now() + Duration::from_secs(5);
            let (mut started, mut stopped) = (None, None);
            while (started.is_none() || stopped.is_none()) && Instant::now() < deadline {
                events.flush();
                std::thread::sleep(Duration::from_millis(50));
                for event in events.drain() {
                    match &event {
                        ProcessEvent::Started { pid: p, .. } if *p == pid => started = Some(event),
                        ProcessEvent::Stopped { pid: p, .. } if *p == pid => stopped = Some(event),
                        _ => {}
                    }
                }
            }
            let Some(ProcessEvent::Started {
                create_time,
                parent_pid,
                image,
                ..
            }) = started
            else {
                panic!("no start event for {pid}");
            };
            assert_eq!(parent_pid, std::process::id());
            assert!(image.to_lowercase().ends_with(r"\whoami.exe"), "{image}");
            let Some(ProcessEvent::Stopped {
                create_time: stop_create_time,
                exit_time,
                cycles,
                image,
                ..
            }) = stopped
            else {
                panic!("no stop event for {pid}");
            };
            assert_eq!(stop_create_time, create_time);
            assert!(exit_time > create_time);
            assert!(cycles > 0);
            assert!(image.to_lowercase().contains("whoami"), "{image}");
        }

        /// Sends a known amount over loopback TCP and UDP and finds it charged
        /// to this process, both ways. Needs administrator rights; without them
        /// it checks only that starting fails cleanly.
        #[test]
        fn counts_bytes_sent_and_received_by_this_process() {
            let events = match NetworkEvents::start() {
                Ok(events) => events,
                Err(e) => {
                    assert!(
                        !crate::collectors::elevation::is_elevated(),
                        "elevated, yet the session failed: {e:#}"
                    );
                    eprintln!("not elevated, skipped: {e:#}");
                    return;
                }
            };
            const BYTES: usize = 200_000;
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen");
            let address = listener.local_addr().expect("address");
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().expect("accept");
                let mut buf = vec![0u8; BYTES];
                stream.read_exact(&mut buf).expect("read");
            });
            let mut client = std::net::TcpStream::connect(address).expect("connect");
            client.write_all(&vec![7u8; BYTES]).expect("write");
            server.join().expect("server");
            let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("udp");
            let peer = std::net::UdpSocket::bind("127.0.0.1:0").expect("udp");
            udp.send_to(&[1u8; 1000], peer.local_addr().expect("address"))
                .expect("send");
            let mut buf = [0u8; 1000];
            peer.recv(&mut buf).expect("receive");

            let pid = std::process::id();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut own = Traffic::default();
            while (own.sent < (BYTES + 1000) as u64 || own.received < (BYTES + 1000) as u64)
                && Instant::now() < deadline
            {
                events.flush();
                std::thread::sleep(Duration::from_millis(100));
                let ([before, after], _) = events.take();
                assert!(before.is_empty(), "never cut");
                if let Some(t) = after.get(&pid) {
                    own.add(*t);
                }
            }
            assert!(own.sent >= (BYTES + 1000) as u64, "{own:?}");
            assert!(own.received >= (BYTES + 1000) as u64, "{own:?}");
        }

        /// Writes and reads a file without the cache, so the disk I/O is issued
        /// by this process, and finds it charged to this process both ways. Needs
        /// administrator rights; without them it checks only that starting fails
        /// cleanly.
        #[test]
        fn receives_windows_energy_estimates() {
            let events = match EnergyEvents::start() {
                Ok(events) => events,
                Err(e) => {
                    assert!(
                        !crate::collectors::elevation::is_elevated(),
                        "elevated, yet the session failed: {e:#}"
                    );
                    eprintln!("not elevated, skipped: {e:#}");
                    return;
                }
            };
            // E3 estimates about once a minute.
            let deadline = Instant::now() + Duration::from_secs(120);
            let cycle = loop {
                events.flush();
                let cycle = events.take().into_iter().find_map(|e| match e {
                    EnergyEvent::Cycle(cycle) => Some(cycle),
                    EnergyEvent::Unknown(_) => None,
                });
                if let Some(cycle) = cycle {
                    break cycle;
                }
                assert!(Instant::now() < deadline, "no estimate in 2 minutes");
                std::thread::sleep(Duration::from_secs(1));
            };
            assert!(cycle.duration_ms > 0);
            assert!(cycle.ended_at > cycle.duration_ms * 10_000);
            assert!(!cycle.applications().is_empty(), "{cycle:?}");
            // Plausible power for a PC: well under a kilowatt in every part.
            let c = cycle.components();
            for watts in [c.cpu, c.gpu, c.display, c.disk, c.network] {
                assert!((0. ..1000.).contains(&watts), "{c:?}");
            }
            for (rail, watts) in cycle.rails() {
                assert!((0. ..1000.).contains(&watts), "{rail}: {watts}");
            }
        }

        #[test]
        fn counts_disk_io_by_issuing_process() {
            let events = match DiskEvents::start() {
                Ok(events) => events,
                Err(e) => {
                    assert!(
                        !crate::collectors::elevation::is_elevated(),
                        "elevated, yet the session failed: {e:#}"
                    );
                    eprintln!("not elevated, skipped: {e:#}");
                    return;
                }
            };
            const BYTES: usize = 4 << 20;
            super::super::unbuffered_write_and_read(BYTES);

            let pid = std::process::id();
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut own = DiskBytes::default();
            while (own.read < BYTES as u64 || own.written < BYTES as u64)
                && Instant::now() < deadline
            {
                events.flush();
                std::thread::sleep(Duration::from_millis(100));
                let ([before, after], _) = events.take();
                assert!(before.is_empty(), "never cut");
                if let Some(b) = after.get(&pid) {
                    own.add(*b);
                }
            }
            assert!(own.written >= BYTES as u64, "{own:?}");
            assert!(own.read >= BYTES as u64, "{own:?}");
        }
    }
}
