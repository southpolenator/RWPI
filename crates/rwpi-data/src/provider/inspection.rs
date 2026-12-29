//! One recording on a separate connection so normal application updates continue.
use super::channel::{channel, Receiver};
use crate::collectors::privileged::Host;
use crate::model::{inspection::Report, process_map::ProcessId};
use std::sync::mpsc;

pub enum Update {
    Progress(u64),
    Finished(anyhow::Result<Box<Report>>),
}

/// Sending a stop returns the report early. Dropping the sender cancels it.
pub fn start(
    host: Host,
    id: ProcessId,
    seconds: u64,
) -> anyhow::Result<(mpsc::Sender<()>, Receiver<Update>)> {
    anyhow::ensure!((1..=60).contains(&seconds), "invalid inspection duration");
    let (send, receive) = channel();
    let (stop, commands) = mpsc::channel();
    std::thread::Builder::new()
        .name("inspect-cpu".into())
        .spawn(move || {
            let result = record(host, id, seconds, commands, &send);
            let _ = send.send(Update::Finished(result.map(Box::new)));
        })?;
    Ok((stop, receive))
}

#[cfg(windows)]
fn record(
    host: Host,
    id: ProcessId,
    seconds: u64,
    commands: mpsc::Receiver<()>,
    send: &super::channel::Sender<Update>,
) -> anyhow::Result<Report> {
    use crate::collectors::{privileged::Privileged, process::ProcessLister};
    use crate::model::inspection::Recording;
    use crate::service::source::{Source, SourceHandle};
    use std::time::{Duration, Instant};

    let mut source = Source::join(host.client(), &SourceHandle::new());
    let tracing = source.elevated()
        && match source.begin_profile(id) {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!("CPU stack recording unavailable: {error:#}");
                false
            }
        };
    let mut lister = ProcessLister::default();
    let mut read = || {
        lister.entries_with_threads().map(|entries| {
            entries
                .into_iter()
                .find(|p| p.memory.pid == id.pid && p.create_time == id.create_time)
        })
    };
    let Some(mut previous) = read()? else {
        return Ok(Report {
            exited: true,
            ..Default::default()
        });
    };
    let first = previous.cpu;
    let mut recording = Recording::default();
    let start = Instant::now();
    for second in 1..=seconds {
        let delay = Duration::from_secs(second).saturating_sub(start.elapsed());
        let finish = match commands.recv_timeout(delay) {
            Ok(()) => true,
            Err(mpsc::RecvTimeoutError::Timeout) => second == seconds,
            Err(mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("inspection cancelled"),
        };
        let Some(current) = read()? else {
            recording.report.exited = true;
            break;
        };
        recording.update(
            &first,
            &current.cpu,
            &previous.threads,
            &current.threads,
            start.elapsed().as_secs_f64(),
        );
        previous = current;
        if finish || send.send(Update::Progress(second)).is_err() {
            break;
        }
    }
    let mut report = recording.finish();
    if tracing && !report.exited {
        match source.end_profile() {
            Ok(profile) => report.profile = Some(profile),
            Err(error) => tracing::warn!("CPU profile lost: {error:#}"),
        }
    }
    Ok(report)
}

#[cfg(not(windows))]
fn record(
    _: Host,
    _: ProcessId,
    _: u64,
    _: mpsc::Receiver<()>,
    _: &super::channel::Sender<Update>,
) -> anyhow::Result<Report> {
    anyhow::bail!("CPU inspection requires Windows")
}

#[cfg(all(windows, test))]
mod tests {
    use super::*;
    use crate::collectors::process::ProcessLister;

    #[test]
    fn captures_this_process_and_rejects_recycled_pid() {
        let p = ProcessLister::default()
            .entries()
            .unwrap()
            .into_iter()
            .find(|p| p.memory.pid == std::process::id())
            .unwrap();
        let mut id = ProcessId {
            pid: p.memory.pid,
            create_time: p.create_time,
        };
        let (stop, updates) = start(Host::new(), id, 2).unwrap();
        loop {
            let batch = updates.recv_blocking().unwrap();
            if let Some(Update::Finished(report)) = batch.into_iter().last() {
                let report = report.unwrap();
                assert!(report.seconds >= 1. && report.user > 0 && !report.exited);
                break;
            }
            let busy = std::time::Instant::now();
            while busy.elapsed().as_millis() < 200 {
                std::hint::spin_loop();
            }
            let _ = stop.send(());
        }
        id.create_time += 1;
        let (_stop, updates) = start(Host::new(), id, 1).unwrap();
        assert!(
            matches!(updates.recv_blocking().unwrap().pop(),Some(Update::Finished(Ok(r))) if r.exited && r.seconds == 0.)
        );
    }
}
