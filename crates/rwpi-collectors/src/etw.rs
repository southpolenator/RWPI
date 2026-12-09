//! Event tracing (ETW). For now: process start and exit events from the
//! `Microsoft-Windows-Kernel-Process` provider in a real-time session, so
//! processes that start and exit between two readings of the process list are
//! not missed. Starting a session needs administrator rights.
//!
//! Real-time sessions hand events to their consumer in buffers, at least once a
//! second (`FlushTimer`) or when [`ProcessEvents::flush`] asks; the consumer runs
//! `ProcessTrace` on its own thread, which sleeps until events arrive, and
//! queues them for [`ProcessEvents::drain`].

/// A process start or exit, as the kernel reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ProcessEvent {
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
        read_operations: u64,
        write_operations: u64,
        hard_faults: u32,
        /// File name of the image.
        image: String,
    },
}

#[cfg(windows)]
pub(crate) use imp::ProcessEvents;

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex, PoisonError};
    use std::thread::JoinHandle;

    use anyhow::{bail, Context as _};
    use windows::core::{GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, FILETIME, HANDLE, WIN32_ERROR};
    use windows::Win32::System::Diagnostics::Etw::{
        CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, QueryAllTracesW,
        StartTraceW, TdhGetProperty, TdhGetPropertySize, CONTROLTRACE_HANDLE,
        EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD, EVENT_TRACE_CONTROL,
        EVENT_TRACE_CONTROL_FLUSH, EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW,
        EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
        PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME,
        PROPERTY_DATA_DESCRIPTOR, TRACE_LEVEL_INFORMATION, WNODE_FLAG_TRACED_GUID,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::ProcessEvent;

    /// Sessions are named `RWPI-Processes-<PID>-<process creation time>-<n>`: one
    /// per collector, so instances (and tests) do not share one, and a session
    /// whose process is gone (crashed, killed: sessions outlive their process) is
    /// recognised and stopped.
    const SESSION_PREFIX: &str = "RWPI-Processes-";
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
    /// Queued events kept while nobody drains them; older ones are dropped.
    const MAX_QUEUED: usize = 50_000;
    /// `INVALID_PROCESSTRACE_HANDLE`.
    const INVALID_TRACE: u64 = u64::MAX;

    type Queue = Mutex<VecDeque<ProcessEvent>>;

    /// A running session; stopped when dropped.
    pub(crate) struct ProcessEvents {
        /// NUL-terminated.
        name: Vec<u16>,
        session: CONTROLTRACE_HANDLE,
        trace: PROCESSTRACE_HANDLE,
        queue: Arc<Queue>,
        /// The `Arc` handed to the callback as its context; reclaimed on drop,
        /// after the consumer thread has ended.
        context: *const Queue,
        consumer: Option<JoinHandle<()>>,
    }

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

        /// For starting a session.
        fn for_session() -> Box<Self> {
            let mut p = Self::new();
            p.header.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
            // Query performance counter timestamps.
            p.header.Wnode.ClientContext = 1;
            p.header.LogFileMode =
                EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_NO_PER_PROCESSOR_BUFFERING;
            // KB; process events are rare and small.
            p.header.BufferSize = 8;
            p.header.MinimumBuffers = 2;
            p.header.MaximumBuffers = 16;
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

    /// Whether the process that named a session `<pid>-<creation time>-…` still
    /// runs.
    fn owner_runs(pid: u32, create_time: u64) -> bool {
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let runs = creation_time(process) == Some(create_time);
        // SAFETY: opened above, closed only here.
        let _ = unsafe { CloseHandle(process) };
        runs
    }

    /// A new session name for this process.
    fn session_name() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        // SAFETY: the pseudo handle of the current process needs no closing.
        let created = creation_time(unsafe { GetCurrentProcess() }).unwrap_or(0);
        format!(
            "{SESSION_PREFIX}{}-{created}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Stops sessions of ours whose process is gone.
    fn stop_leftovers() {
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
            let name = p.name();
            let Some(owner) = name.strip_prefix(SESSION_PREFIX) else {
                continue;
            };
            let mut parts = owner.split('-').map(str::parse::<u64>);
            let (Some(Ok(pid)), Some(Ok(created))) = (parts.next(), parts.next()) else {
                continue;
            };
            if !owner_runs(pid as u32, created) {
                tracing::info!("stopping trace session {name}, left behind by an ended process");
                let _ = control(
                    CONTROLTRACE_HANDLE::default(),
                    &wide(&name),
                    EVENT_TRACE_CONTROL_STOP,
                );
            }
        }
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

    impl ProcessEvents {
        /// Starts a session and its consumer thread. Fails without administrator
        /// rights.
        pub(crate) fn start() -> anyhow::Result<Self> {
            stop_leftovers();
            let name = wide(&session_name());
            let mut session = CONTROLTRACE_HANDLE::default();
            let mut properties = Properties::for_session();
            // SAFETY: `properties` is valid with room for the name; `name` is
            // NUL-terminated and `session` a valid out-pointer.
            let status =
                unsafe { StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut properties.header) };
            check(status, "StartTraceW")?;

            // From here on the session exists; stop it if anything else fails.
            let started = (|| {
                // SAFETY: `session` was just started; the GUID outlives the call.
                check(
                    unsafe {
                        EnableTraceEx2(
                            session,
                            &KERNEL_PROCESS,
                            EVENT_CONTROL_CODE_ENABLE_PROVIDER.0,
                            TRACE_LEVEL_INFORMATION as u8,
                            KEYWORD_PROCESS,
                            0,
                            0,
                            None,
                        )
                    },
                    "EnableTraceEx2",
                )?;
                let queue: Arc<Queue> = Arc::default();
                let context = Arc::into_raw(queue.clone());
                let mut logger_name = name.clone();
                let mut logfile = EVENT_TRACE_LOGFILEW {
                    LoggerName: PWSTR(logger_name.as_mut_ptr()),
                    Context: context.cast_mut().cast(),
                    ..Default::default()
                };
                logfile.Anonymous1.ProcessTraceMode =
                    PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
                logfile.Anonymous2.EventRecordCallback = Some(on_event);
                // SAFETY: `logfile` is valid and its name outlives the call.
                let trace = unsafe { OpenTraceW(&mut logfile) };
                if trace.Value == INVALID_TRACE {
                    // SAFETY: the context was made by Arc::into_raw above and was
                    // not handed to any consumer.
                    drop(unsafe { Arc::from_raw(context) });
                    bail!("OpenTraceW: {}", windows::core::Error::from_win32());
                }
                let trace_value = trace.Value;
                let consumer = std::thread::Builder::new()
                    .name("process-events".into())
                    .spawn(move || {
                        let trace = PROCESSTRACE_HANDLE { Value: trace_value };
                        // SAFETY: the handle was opened by OpenTraceW; the call
                        // returns when the session stops or the trace is closed.
                        let status = unsafe { ProcessTrace(&[trace], None, None) };
                        if status != ERROR_SUCCESS {
                            tracing::debug!("ProcessTrace ended: {status:?}");
                        }
                    })
                    .context("starting the event consumer thread")?;
                Ok(ProcessEvents {
                    name: name.clone(),
                    session,
                    trace,
                    queue,
                    context,
                    consumer: Some(consumer),
                })
            })();
            if started.is_err() {
                let _ = control(session, &name, EVENT_TRACE_CONTROL_STOP);
            }
            started
        }

        /// Hands everything buffered to the consumer now, instead of within a
        /// second.
        pub(crate) fn flush(&self) {
            let status = control(self.session, &self.name, EVENT_TRACE_CONTROL_FLUSH);
            if status != ERROR_SUCCESS {
                tracing::debug!("flushing the process events failed: {status:?}");
            }
        }

        /// The events received so far, oldest first.
        pub(crate) fn drain(&self) -> Vec<ProcessEvent> {
            self.queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .drain(..)
                .collect()
        }
    }

    impl Drop for ProcessEvents {
        fn drop(&mut self) {
            let _ = control(self.session, &self.name, EVENT_TRACE_CONTROL_STOP);
            // SAFETY: the handle came from OpenTraceW and is closed only here;
            // closing it ends ProcessTrace if stopping the session did not.
            let _ = unsafe { CloseTrace(self.trace) };
            if let Some(consumer) = self.consumer.take() {
                let _ = consumer.join();
            }
            // SAFETY: made by Arc::into_raw in `start`; the consumer thread, the
            // only other user, has ended.
            drop(unsafe { Arc::from_raw(self.context) });
        }
    }

    /// Called by `ProcessTrace` on the consumer thread for every event.
    unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
        // SAFETY: ETW passes a valid record for the duration of the call.
        let record = unsafe { &*record };
        if record.EventHeader.ProviderId != KERNEL_PROCESS {
            return;
        }
        let event = match record.EventHeader.EventDescriptor.Id {
            EVENT_STARTED => started(record),
            EVENT_STOPPED => stopped(record),
            _ => None,
        };
        let Some(event) = event else { return };
        // SAFETY: the context is the queue `start` handed over, alive until the
        // consumer thread (this one) has ended.
        let queue = unsafe { &*record.UserContext.cast::<Queue>() };
        let mut queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= MAX_QUEUED {
            queue.pop_front();
        }
        queue.push_back(event);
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
        use std::time::{Duration, Instant};

        /// Needs administrator rights; without them it checks only that starting
        /// fails cleanly.
        #[test]
        fn reports_a_short_lived_process_start_and_exit() {
            let events = match ProcessEvents::start() {
                Ok(events) => events,
                Err(e) => {
                    assert!(
                        !crate::elevation::is_elevated(),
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
    }
}
