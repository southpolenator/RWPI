//! Experiment (run elevated): what the graphics kernel's event provider
//! (`Microsoft-Windows-DxgKrnl`) reports about GPU memory, and whether its events
//! name each allocation and every process that uses it, so GPU memory could be
//! split between processes as RAM is.
//!
//! Starts a real-time session with the provider (all keywords, verbose), then
//! asks it for a capture state (a replay of what already exists), and lists every
//! kind of event seen with its task, opcode and property names, plus a few
//! decoded examples of the allocation-related ones.
//!
//! Run: `cargo run --release -p rwpi-collectors --example gpu_trace_probe`, as
//! administrator. Arguments: `[seconds before capture] [seconds after]`.

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    imp::run()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::mem::size_of;
    use std::sync::Mutex;
    use std::time::Duration;

    use anyhow::bail;
    use windows::core::{GUID, PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Diagnostics::Etw::{
        CloseTrace, ControlTraceW, EnableTraceEx2, OpenTraceW, ProcessTrace, StartTraceW,
        TdhGetEventInformation, TdhGetProperty, TdhGetPropertySize, CONTROLTRACE_HANDLE,
        EVENT_CONTROL_CODE_CAPTURE_STATE, EVENT_CONTROL_CODE_ENABLE_PROVIDER, EVENT_RECORD,
        EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES,
        EVENT_TRACE_REAL_TIME_MODE, PROCESSTRACE_HANDLE, PROCESS_TRACE_MODE_EVENT_RECORD,
        PROCESS_TRACE_MODE_REAL_TIME, PROPERTY_DATA_DESCRIPTOR, TRACE_EVENT_INFO,
        WNODE_FLAG_TRACED_GUID,
    };

    const DXGKRNL: GUID = GUID::from_u128(0x802ec45a_1e99_4b83_9920_87c98277ba9d);
    const NAME_LEN: usize = 260;
    /// Examples printed per kind of event.
    const EXAMPLES: usize = 3;

    #[repr(C)]
    struct Properties {
        header: EVENT_TRACE_PROPERTIES,
        name: [u16; NAME_LEN],
    }

    fn properties() -> Box<Properties> {
        let mut p = Box::new(Properties {
            header: EVENT_TRACE_PROPERTIES::default(),
            name: [0; NAME_LEN],
        });
        p.header.Wnode.BufferSize = size_of::<Properties>() as u32;
        p.header.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        p.header.Wnode.ClientContext = 1;
        p.header.LoggerNameOffset = std::mem::offset_of!(Properties, name) as u32;
        p.header.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
        p.header.BufferSize = 1024;
        p.header.MinimumBuffers = 16;
        p.header.MaximumBuffers = 512;
        p.header.FlushTimer = 1;
        p
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// What is known of one kind of event.
    #[derive(Default)]
    struct Kind {
        count: u64,
        /// Seen after the capture state was requested.
        after_capture: u64,
        task: String,
        opcode: String,
        properties: Vec<(String, u16)>,
        examples: Vec<String>,
    }

    struct Seen {
        kinds: BTreeMap<(u16, u8), Kind>,
        capture_requested: bool,
    }

    static SEEN: Mutex<Option<Seen>> = Mutex::new(None);

    /// An event's task and opcode names, and its properties' names and in-types.
    type Description = (String, String, Vec<(String, u16)>);

    /// Task, opcode and property names (with their in-types) of an event.
    fn describe(record: &EVENT_RECORD) -> Option<Description> {
        let mut size = 0u32;
        // SAFETY: the record is valid for the callback; asking the size first.
        unsafe { TdhGetEventInformation(record, None, None, &mut size) };
        if size == 0 {
            return None;
        }
        let mut buf = vec![0u64; (size as usize).div_ceil(8)];
        let info = buf.as_mut_ptr().cast::<TRACE_EVENT_INFO>();
        // SAFETY: `buf` holds `size` bytes, aligned for TRACE_EVENT_INFO.
        if unsafe { TdhGetEventInformation(record, None, Some(info), &mut size) } != 0 {
            return None;
        }
        let base = buf.as_ptr().cast::<u8>();
        let text = |offset: u32| -> String {
            if offset == 0 {
                return String::new();
            }
            // SAFETY: TDH offsets point to NUL-terminated UTF-16 strings in `buf`.
            unsafe {
                let p = base.add(offset as usize).cast::<u16>();
                let mut n = 0;
                while *p.add(n) != 0 {
                    n += 1;
                }
                String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
            }
        };
        // SAFETY: TDH filled the structure.
        let info = unsafe { &*info };
        let props = (0..info.TopLevelPropertyCount as usize)
            .map(|i| {
                // SAFETY: the array has PropertyCount entries.
                let p = unsafe { &*info.EventPropertyInfoArray.as_ptr().add(i) };
                // SAFETY: non-struct properties use the nonStructType arm.
                let in_type = unsafe { p.Anonymous1.nonStructType.InType };
                (text(p.NameOffset), in_type)
            })
            .collect();
        Some((
            text(info.TaskNameOffset),
            text(info.OpcodeNameOffset),
            props,
        ))
    }

    fn property_bytes(record: &EVENT_RECORD, name: &str) -> Option<Vec<u8>> {
        let name = wide(name);
        let descriptor = [PROPERTY_DATA_DESCRIPTOR {
            PropertyName: name.as_ptr() as u64,
            ArrayIndex: u32::MAX,
            Reserved: 0,
        }];
        let mut size = 0u32;
        // SAFETY: valid record and NUL-terminated name.
        if unsafe { TdhGetPropertySize(record, None, &descriptor, &mut size) } != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        // SAFETY: as above; `buf` holds the size TDH asked for.
        (unsafe { TdhGetProperty(record, None, &descriptor, &mut buf) } == 0).then_some(buf)
    }

    /// A property as a number (1–8 bytes), else as hex.
    fn format_property(record: &EVENT_RECORD, name: &str) -> String {
        match property_bytes(record, name) {
            Some(b) if b.len() <= 8 => {
                let mut v = [0u8; 8];
                v[..b.len()].copy_from_slice(&b);
                format!("{:#x}", u64::from_le_bytes(v))
            }
            Some(b) => format!("[{} bytes]", b.len()),
            None => "?".into(),
        }
    }

    unsafe extern "system" fn on_event(record: *mut EVENT_RECORD) {
        // SAFETY: ETW passes a valid record for the duration of the call.
        let record = unsafe { &*record };
        if record.EventHeader.ProviderId != DXGKRNL {
            return;
        }
        let d = record.EventHeader.EventDescriptor;
        let mut guard = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let Some(seen) = guard.as_mut() else { return };
        let after = seen.capture_requested;
        let kind = seen.kinds.entry((d.Id, d.Version)).or_default();
        if kind.count == 0 {
            if let Some((task, opcode, props)) = describe(record) {
                kind.task = task;
                kind.opcode = opcode;
                kind.properties = props;
            }
        }
        kind.count += 1;
        if after {
            kind.after_capture += 1;
        }
        let interesting = [
            "alloc",
            "resource",
            "process",
            "reference",
            "memory",
            "segment",
        ]
        .iter()
        .any(|w| {
            let t = kind.task.to_lowercase();
            t.contains(w)
        });
        if interesting && kind.examples.len() < EXAMPLES {
            let fields: Vec<String> = kind
                .properties
                .iter()
                .map(|(n, _)| format!("{n}={}", format_property(record, n)))
                .collect();
            kind.examples.push(format!(
                "pid {} · {}",
                record.EventHeader.ProcessId,
                fields.join(" ")
            ));
        }
    }

    pub fn run() -> anyhow::Result<()> {
        let args: Vec<u64> = std::env::args()
            .skip(1)
            .filter_map(|a| a.parse().ok())
            .collect();
        let before = Duration::from_secs(*args.first().unwrap_or(&1));
        let after = Duration::from_secs(*args.get(1).unwrap_or(&4));
        *SEEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(Seen {
            kinds: BTreeMap::new(),
            capture_requested: false,
        });

        let name = wide("RWPI-GpuTraceProbe");
        let mut session = CONTROLTRACE_HANDLE::default();
        // A leftover session from an earlier, interrupted run.
        let mut p = properties();
        // SAFETY: valid properties and name.
        let _ = unsafe {
            ControlTraceW(
                CONTROLTRACE_HANDLE::default(),
                PCWSTR(name.as_ptr()),
                &mut p.header,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        let mut p = properties();
        // SAFETY: valid properties with room for the name.
        let status = unsafe { StartTraceW(&mut session, PCWSTR(name.as_ptr()), &mut p.header) };
        if status != ERROR_SUCCESS {
            bail!("StartTraceW: {status:?} (run as administrator)");
        }
        let enable = |code: u32| {
            // SAFETY: the session is running; the GUID outlives the call.
            unsafe { EnableTraceEx2(session, &DXGKRNL, code, 5, u64::MAX, 0, 0, None) }
        };
        let status = enable(EVENT_CONTROL_CODE_ENABLE_PROVIDER.0);
        println!("enable: {status:?}");

        let mut logger = name.clone();
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: PWSTR(logger.as_mut_ptr()),
            ..Default::default()
        };
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(on_event);
        // SAFETY: valid logfile; its name outlives the call.
        let trace = unsafe { OpenTraceW(&mut logfile) };
        let trace_value = trace.Value;
        let consumer = std::thread::spawn(move || {
            let trace = PROCESSTRACE_HANDLE { Value: trace_value };
            // SAFETY: opened above; returns when the session stops.
            unsafe { ProcessTrace(&[trace], None, None) }
        });

        std::thread::sleep(before);
        if let Some(seen) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            seen.capture_requested = true;
        }
        let status = enable(EVENT_CONTROL_CODE_CAPTURE_STATE.0);
        println!("capture state: {status:?}");
        std::thread::sleep(after);

        let mut p = properties();
        // SAFETY: valid properties and name.
        let _ = unsafe {
            ControlTraceW(
                session,
                PCWSTR(name.as_ptr()),
                &mut p.header,
                EVENT_TRACE_CONTROL_STOP,
            )
        };
        // SAFETY: opened above.
        let _ = unsafe { CloseTrace(trace) };
        let _ = consumer.join();
        println!(
            "events lost: {}, buffers lost: {}",
            p.header.EventsLost, p.header.RealTimeBuffersLost
        );

        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(seen) = seen else { return Ok(()) };
        let mut kinds: Vec<_> = seen.kinds.into_iter().collect();
        kinds.sort_by_key(|(_, k)| std::cmp::Reverse(k.count));
        for ((id, version), k) in kinds {
            let props: Vec<String> = k
                .properties
                .iter()
                .map(|(n, t)| format!("{n}:{t}"))
                .collect();
            println!(
                "\n#{id} v{version} {} / {} — {} events ({} after capture)\n  {}",
                k.task,
                k.opcode,
                k.count,
                k.after_capture,
                props.join(", ")
            );
            for e in &k.examples {
                println!("    e.g. {e}");
            }
        }
        Ok(())
    }
}
