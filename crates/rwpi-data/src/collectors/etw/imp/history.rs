//! Optional raw ETW check for history_cost::build_history. Only the reader
//! runs elevated. No process names, paths or command lines leave the reader.
use super::*;
use crate::collectors::elevation;
use crate::model::process_map::ProcessId;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Events {
    starts: Vec<(ProcessId, u32)>,
    stops: HashMap<ProcessId, Stop>,
}

struct Stop {
    exit: u64,
    read: Option<u32>,
    write: Option<u32>,
    peak: Option<u64>,
}

impl Consumer for Mutex<Events> {
    fn on_event(&self, record: &EVENT_RECORD) {
        if record.EventHeader.ProviderId != KERNEL_PROCESS {
            return;
        }
        let (Some(pid), Some(create_time)) = (
            property(record, "ProcessID"),
            property(record, "CreateTime"),
        ) else {
            return;
        };
        let id = ProcessId { pid, create_time };
        let mut events = self.lock().unwrap_or_else(PoisonError::into_inner);
        match record.EventHeader.EventDescriptor.Id {
            EVENT_STARTED => {
                if let Some(parent) = property(record, "ParentProcessID") {
                    events.starts.push((id, parent));
                }
            }
            EVENT_STOPPED => {
                events.stops.insert(
                    id,
                    Stop {
                        exit: property(record, "ExitTime").unwrap_or(0),
                        read: property(record, "ReadTransferKiloBytes"),
                        write: property(record, "WriteTransferKiloBytes"),
                        peak: property(record, "CommitPeak"),
                    },
                );
            }
            _ => {}
        }
    }
}

#[test]
#[ignore = "read-only child of build_history with RWPI_HISTORY_RAW"]
fn raw_exit_counters() -> anyhow::Result<()> {
    // The test runner accepts the relay name as an unmatched --skip filter.
    let Some(pipe) = std::env::args().find(|s| s.starts_with(r"\\.\pipe\rwpi-output-")) else {
        return Ok(());
    };
    let owner: u32 = pipe
        .trim_start_matches(r"\\.\pipe\rwpi-output-")
        .split('-')
        .next()
        .context("missing PID")?
        .parse()?;
    let _parent = elevation::connect_output(&pipe)?;
    let providers = [Provider {
        guid: KERNEL_PROCESS,
        keywords: KEYWORD_PROCESS,
        level: TRACE_LEVEL_INFORMATION as u8,
    }];
    let session = Session::start_configured(
        "Processes",
        &providers,
        Properties::for_session(8, 16),
        Mutex::new(Events::default()),
        |_| Ok(()),
    )?;
    let started = Instant::now();
    println!("HISTORY_READY");
    let root = loop {
        anyhow::ensure!(
            started.elapsed() < Duration::from_secs(180),
            "timed out waiting for build"
        );
        std::thread::sleep(Duration::from_millis(250));
        let events = session
            .consumer
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(&(root, _)) = events
            .starts
            .iter()
            .find(|(id, parent)| *parent == owner && events.stops.contains_key(id))
        {
            break root;
        }
    };
    let consumer = session.consumer.clone();
    drop(session);
    let mut events = consumer.lock().unwrap_or_else(PoisonError::into_inner);
    events.starts.sort_unstable_by_key(|(id, _)| id.create_time);
    let mut members = HashMap::new();
    for &(id, parent) in &events.starts {
        if id != root
            && !members
                .get(&parent)
                .is_some_and(|&end| end >= id.create_time)
        {
            continue;
        }
        if let Some(stop) = events.stops.get(&id) {
            members.insert(id.pid, stop.exit);
            if let (Some(r), Some(w)) = (stop.read, stop.write) {
                println!(
                    "HISTORY_IO {} {} {r} {w} {}",
                    id.pid,
                    id.create_time,
                    stop.peak.unwrap_or(0)
                );
            }
        }
    }
    Ok(())
}
