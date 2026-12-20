//! Windows release experiments. See PROJECT.md for invocation and limits.
//! No changes to the service configuration, traces are held only by clients.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{ensure, Context};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicAndIoAccountingInformation,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
    JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

use super::exits::ExitTracker;
use super::identity::IdentityResolver;
use super::power::{filetime_now, run_at_full_speed};
use super::privileged::{Host, Privileged};
use super::process::ProcessLister;
use crate::model::app_cpu::{app_cpu, CpuReading, ProcessCounters, ProcessReading};
use crate::model::process_map::{ProcessId, ProcessMap};

const MIB: f64 = 1048576.;

fn cpu_ms() -> anyhow::Result<f64> {
    let (mut birth, mut end, mut kernel, mut user) = Default::default();
    // SAFETY: valid process pseudo-handle and four writable FILETIMEs.
    unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut birth,
            &mut end,
            &mut kernel,
            &mut user,
        )?
    };
    let ticks = |t: FILETIME| u64::from(t.dwLowDateTime) | (u64::from(t.dwHighDateTime) << 32);
    Ok((ticks(kernel) + ticks(user)) as f64 / 10_000.)
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Work {
    ticks: u64,
    read: u64,
    write: u64,
    private: u64,
}

impl Work {
    fn delta(now: ProcessCounters, old: ProcessCounters, private: u64) -> Self {
        Self {
            ticks: (now.user_time + now.kernel_time)
                .saturating_sub(old.user_time + old.kernel_time),
            read: now.read_bytes.saturating_sub(old.read_bytes),
            write: now.write_bytes.saturating_sub(old.write_bytes),
            private,
        }
    }

    fn add(&mut self, other: Self) {
        self.ticks += other.ticks;
        self.read += other.read;
        self.write += other.write;
        self.private += other.private;
    }

    fn report(self, label: &str) {
        println!(
            "{label:>24} CPU {:9.1} ms   R {:8.1} MiB   W {:8.1} MiB   peak {:7.1} MiB",
            self.ticks as f64 / 10000.,
            self.read as f64 / MIB,
            self.write as f64 / MIB,
            self.private as f64 / MIB
        );
    }
}

/// Launcher blocks until assignment so even the first compiler belongs to the job.
#[test]
#[ignore = "child of build_history, requires a start byte"]
fn build_child() -> anyhow::Result<()> {
    let Ok(dir) = std::env::var("RWPI_HISTORY_TARGET") else {
        return Ok(());
    };
    std::io::stdin().read_exact(&mut [0])?;
    let status = Command::new(env!("CARGO"))
        .args([
            "build",
            "--locked",
            "--offline",
            "-q",
            "-p",
            "rwpi-data",
            "--lib",
            "--target-dir",
            &dir,
        ])
        .status()?;
    ensure!(status.success(), "build failed: {status}");
    Ok(())
}

/// Accelerated end-to-end comparison. Each mode collects the same CPU and
/// memory records via a service client. The service's CPU includes other
/// clients and background work, so alternate the order between pairs.
#[test]
#[ignore = "requires a compatible elevated RWPI service"]
fn shared_disk_cost() -> anyhow::Result<()> {
    use super::pdh::{read_double, read_large, Query};
    use super::process_history::ProcessHistoryCollector;
    use crate::model::process_history::Window;
    use crate::service::history::ProcessHistory;
    use windows::core::w;

    run_at_full_speed()?;
    let service = crate::service::source::connect_installed(false)?.context("missing service")?;
    ensure!(service.elevated(), "requires elevated service");
    let query = Query::open()?;
    let cpu = query.add(w!(r"\Process(rwpi-service)\% Processor Time"))?;
    let pid = query.add(w!(r"\Process(rwpi-service)\ID Process"))?;
    query.collect()?;
    ensure!(
        read_large(pid)? == u64::from(service.pid()),
        "wrong service"
    );
    let mut collector = ProcessHistoryCollector::new(Box::new(service));
    let mut totals = [[0.; 3]; 2];
    let period = Duration::from_secs(1);
    const N: usize = 300;
    for on in [false, true, true, false, true, false, false, true] {
        collector.set_disk_enabled(on);
        let mut history = ProcessHistory::default();
        for _ in 0..10 {
            history.push(collector.sample(period)?, Window::Fifteen);
        }
        query.collect()?;
        let start = Instant::now();
        let before = cpu_ms()?;
        for _ in 0..N {
            let frame = collector.sample(period)?;
            ensure!(
                frame.disk_elapsed.is_some() == on,
                "unexpected disk availability"
            );
            history.push(frame, Window::Fifteen);
        }
        let local = cpu_ms()? - before;
        let wall = start.elapsed().as_secs_f64() * 1000.;
        query.collect()?;
        let remote = read_double(cpu).context("service CPU")? * wall / 100.;
        let costs = [local, remote, wall].map(|t| t / N as f64);
        println!(
            "disk {on} ms [client,service,wall] {costs:?}, {} frame bytes",
            history.bytes()
        );
        for (t, value) in totals[usize::from(on)].iter_mut().zip(costs) {
            *t += value / 4.;
        }
    }
    println!("ms per pass [client,service,wall] off/on {totals:?}");
    Ok(())
}

/// Read-only comparison of the recorder alone and with a first/second disk
/// subscriber. The second stands in for an open Applications page.
#[test]
#[ignore = "release disk trace benchmark, RWPI_HISTORY_ELEVATE=1 requests UAC"]
fn disk_history_cost() -> anyhow::Result<()> {
    use super::elevation;
    use super::privileged::Trace;
    use super::process_history::ProcessHistoryCollector;

    let pipe = std::env::args().find(|s| s.starts_with(r"\\.\pipe\rwpi-output-"));
    let _parent = pipe.as_deref().map(elevation::connect_output).transpose()?;
    if !elevation::is_elevated() && std::env::var_os("RWPI_HISTORY_ELEVATE").is_some() {
        ensure!(pipe.is_none(), "reader needs elevation");
        let pipe = elevation::OutputPipe::create()?;
        let name = pipe.name().to_owned();
        let relay = pipe.relay_to(std::io::stdout())?;
        let result = elevation::run_elevated(
            &std::env::current_exe()?,
            vec![
                "--ignored".into(),
                "--exact".into(),
                "collectors::history_cost::disk_history_cost".into(),
                "--nocapture".into(),
                "--skip".into(),
                name,
            ],
        );
        relay.abandon();
        ensure!(result? == Some(0), "reader cancelled or failed");
        return Ok(());
    }
    run_at_full_speed()?;
    let host = Host::new();
    ensure!(host.elevated(), "requires elevation");
    let mut collector = ProcessHistoryCollector::new(Box::new(host.client()));
    collector.set_disk_enabled(false);
    let mut disk = host.client();
    let mut other = host.client();
    let period = Duration::from_secs(1);
    let mut history = crate::service::history::ProcessHistory::default();
    for _ in 0..4 {
        history.push(
            collector.sample(period)?,
            crate::model::process_history::Window::Five,
        );
    }
    let mut totals = [(0., 0u64); 3];
    for mode in [0usize, 1, 2, 2, 1, 0] {
        let before = private_bytes()?;
        let init = Instant::now();
        if mode >= 1 {
            ensure!(
                disk.set_trace(Trace::Disk, true)?.counting(),
                "disk trace unavailable"
            );
        } else {
            disk.set_trace(Trace::Disk, false)?;
        }
        if mode == 2 {
            ensure!(
                other.set_trace(Trace::Disk, true)?.counting(),
                "second subscription unavailable"
            );
        } else {
            other.set_trace(Trace::Disk, false)?;
        }
        println!(
            "mode {mode} switch {:?}, private change {} B, handles {}",
            init.elapsed(),
            private_bytes()? - before,
            handles()?
        );
        std::thread::sleep(period);
        history.push(
            collector.sample(period)?,
            crate::model::process_history::Window::Five,
        );
        if mode >= 1 {
            disk.disk_io()?;
        }
        if mode == 2 {
            other.disk_io()?;
        }
        let start = Instant::now();
        let cpu = cpu_ms()?;
        let mut bytes = 0u64;
        let mut calls = Duration::ZERO;
        let mut active = 0;
        let mut shared = 0u64;
        const SAMPLES: u64 = 20;
        for i in 1..=SAMPLES {
            std::thread::sleep(Duration::from_secs(i).saturating_sub(start.elapsed()));
            let frame = collector.sample(period)?;
            if mode >= 1 {
                let a = Instant::now();
                let io = disk.disk_io()?;
                calls += a.elapsed();
                active += io.len();
                bytes += io.values().map(|d| d.total()).sum::<u64>();
            }
            if mode == 2 && i % 5 == 0 {
                shared += other.disk_io()?.values().map(|d| d.total()).sum::<u64>();
            }
            history.push(frame, crate::model::process_history::Window::Five);
        }
        let cost = cpu_ms()? - cpu;
        totals[mode].0 += cost;
        totals[mode].1 += SAMPLES;
        println!("mode {mode} {cost:.3} ms CPU over {SAMPLES}s, disk calls {calls:?}, {active} active PID samples, {bytes} bytes, shared {shared} bytes");
    }
    for (mode, (cpu, n)) in totals.into_iter().enumerate() {
        println!("mode {mode} {:.4} ms CPU/s over {n}s", cpu / n as f64);
    }
    Ok(())
}

fn reference(job: HANDLE) -> anyhow::Result<()> {
    let mut times = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
    let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: the caller holds the job open. Each output matches the information
    // class and covers the entire supplied size.
    unsafe {
        QueryInformationJobObject(
            Some(job),
            JobObjectBasicAndIoAccountingInformation,
            std::ptr::from_mut(&mut times).cast(),
            size_of_val(&times) as u32,
            None,
        )?;
        QueryInformationJobObject(
            Some(job),
            JobObjectExtendedLimitInformation,
            std::ptr::from_mut(&mut memory).cast(),
            size_of_val(&memory) as u32,
            None,
        )?;
    }
    ensure!(times.BasicInfo.ActiveProcesses == 0, "job still running");
    println!("job processes {}", times.BasicInfo.TotalProcesses);
    println!("peak process memory {}", memory.PeakProcessMemoryUsed);
    Work {
        ticks: (times.BasicInfo.TotalUserTime + times.BasicInfo.TotalKernelTime) as u64,
        read: times.IoInfo.ReadTransferCount,
        write: times.IoInfo.WriteTransferCount,
        private: memory.PeakJobMemoryUsed as u64,
    }
    .report("job");
    Ok(())
}

/// The sampler is the stand-in editor. Give it a distinct image and no
/// parent so the harness's terminal and other builds are never its members.
const EDITOR: &str = "history-editor.exe";

struct Observer {
    ms: u64,
    source: Box<dyn Privileged>,
    map: ProcessMap,
    tracker: ExitTracker,
    previous: CpuReading,
    sampled: Work,
    final_counts: Work,
    estimated: u64,
    seen: HashSet<ProcessId>,
    exact: HashSet<ProcessId>,
    estimates: HashSet<ProcessId>,
}

impl Observer {
    fn new(ms: u64, source: Box<dyn Privileged>) -> Self {
        Self {
            ms,
            source,
            map: ProcessMap::new(),
            tracker: ExitTracker::new(),
            previous: CpuReading::default(),
            sampled: Work::default(),
            final_counts: Work::default(),
            estimated: 0,
            seen: HashSet::new(),
            exact: HashSet::new(),
            estimates: HashSet::new(),
        }
    }

    fn record(
        &mut self,
        identity: &mut IdentityResolver,
        reading: &CpuReading,
        memory: &HashMap<ProcessId, u64>,
    ) {
        let now = filetime_now();
        let infos: Vec<_> = reading.processes.iter().map(|p| p.info.clone()).collect();
        self.map.update(&infos, now);
        let exits = self
            .tracker
            .update(&self.previous, reading, identity, &mut *self.source);
        self.map
            .add_exited_at(exits.iter().map(|e| (&e.info, e.exit.time)), now);
        // A one-second, one-core normalization converts CPU shares to CPU seconds
        // and transfer rates to bytes, independent of the actual sampling cadence.
        let cpu = app_cpu(
            &self.previous,
            reading,
            &exits,
            Duration::from_secs(1),
            1,
            self.map.apps(),
        );
        self.previous = reading.clone();
        let Some(app) = cpu.apps.iter().find(|app| app.image == EDITOR) else {
            return;
        };
        let mut private = 0;
        for &i in &app.processes {
            let process = &cpu.processes[i];
            if process.pid == std::process::id() {
                continue;
            }
            let id = ProcessId {
                pid: process.pid,
                create_time: process.create_time,
            };
            let u = process.usage;
            let work = Work {
                ticks: ((u.user + u.kernel) * 1e7).round() as u64,
                read: u.read_bytes as u64,
                write: u.write_bytes as u64,
                private: 0,
            };
            match process.exit {
                None => {
                    self.seen.insert(id);
                    private += memory[&id];
                    self.sampled.add(work);
                }
                Some(e) if e.estimated => {
                    self.estimates.insert(id);
                    self.estimated += (u.estimated * 1e7).round() as u64;
                }
                Some(_) => {
                    self.exact.insert(id);
                    self.final_counts.add(work);
                }
            }
        }
        self.sampled.private = self.sampled.private.max(private);
    }

    fn report(&mut self) {
        println!("{} ms, events {}, seen live {}, exact exits {}, estimated exits {}, estimated CPU {:.1} ms",
            self.ms,self.tracker.has_events(),self.seen.len(),self.exact.len(),self.estimates.len(),self.estimated as f64/1e4);
        self.sampled.report("membership only");
        let mut all = self.sampled;
        all.add(self.final_counts);
        all.report("with final counters");
        self.tracker.stop_events(&mut *self.source);
    }
}

#[test]
#[ignore = "builds rwpi-data offline in a fresh target folder"]
fn build_history() -> anyhow::Result<()> {
    run_at_full_speed()?;
    let host = Host::new();
    let mut observers: Vec<_> = [200, 1000, 5000, 15000]
        .into_iter()
        .map(|ms| Observer::new(ms, Box::new(host.client())))
        .collect();
    if std::env::var_os("RWPI_TEST_THROUGH_SERVICE").is_some() {
        let slower = if std::env::var_os("RWPI_HISTORY_LOW").is_some() {
            15000
        } else {
            5000
        };
        for ms in [1000, slower] {
            let service =
                crate::service::source::connect_installed(false)?.context("service not running")?;
            ensure!(service.elevated(), "the service must be elevated");
            observers.push(Observer::new(ms, Box::new(service)));
        }
    }
    let mut list = ProcessLister::default();
    let mut identity = IdentityResolver::new();
    // Start the optional reader before opening any tracking sessions. It
    // and its console belong to the measuring apparatus, outside the job.
    let raw = std::env::var_os("RWPI_HISTORY_RAW")
        .map(|_| Raw::start())
        .transpose()?;
    let mut existing = HashSet::new();
    let mut recorder =
        super::process_history::ProcessHistoryCollector::new(Box::new(host.client()));
    let mut history = crate::service::history::ProcessHistory::default();
    let mut editor = None;
    let mut sample = |ms: u64, drain: bool| -> anyhow::Result<()> {
        let due = |o: &Observer| drain || ms.is_multiple_of(o.ms);
        for o in observers.iter_mut().filter(|o| due(o)) {
            o.tracker.flush(&mut *o.source);
        }
        let entries = list.entries()?;
        let infos = identity.identify(&entries, None);
        let mut memory = HashMap::new();
        let mut reading = CpuReading::default();
        for (entry, mut info) in entries.into_iter().zip(infos) {
            if info.pid == std::process::id() {
                info.parent_pid = 0;
                info.name = EDITOR.to_string();
            } else if info.parent_pid == std::process::id() {
                let id = ProcessId::of(&info);
                if ms == 0 {
                    existing.insert(id);
                }
                if existing.contains(&id) {
                    info.parent_pid = 0;
                }
            }
            memory.insert(ProcessId::of(&info), entry.memory.private_commit);
            reading.processes.push(ProcessReading {
                info,
                counters: entry.cpu,
                threads: Vec::new(),
            });
        }
        for o in observers.iter_mut().filter(|o| due(o)) {
            o.record(&mut identity, &reading, &memory);
        }
        if drain || ms.is_multiple_of(1000) {
            let frame = recorder.sample_with(Duration::from_secs(1), |infos| {
                for info in infos {
                    if info.pid == std::process::id() {
                        info.parent_pid = 0;
                        info.name = EDITOR.to_string();
                        editor = Some(ProcessId::of(info));
                    } else if existing.contains(&ProcessId::of(info)) {
                        info.parent_pid = 0;
                    }
                }
            })?;
            history.push(frame, crate::model::process_history::Window::Five);
        }
        Ok(())
    };
    sample(0, false)?;
    let target = format!(
        "{}/../../target/history-build-{}-{}",
        env!("CARGO_MANIFEST_DIR"),
        std::process::id(),
        filetime_now()
    );
    println!("workload target {target}");
    // SAFETY: no security descriptor or name, returns a fresh handle.
    let job = unsafe { CreateJobObjectW(None, None)? };
    // SAFETY: take sole ownership until the end of this test.
    let _guard = unsafe { OwnedHandle::from_raw_handle(job.0) };
    let mut child = Command::new(std::env::current_exe()?)
        .args([
            "--ignored",
            "--exact",
            "collectors::history_cost::build_child",
        ])
        .env("RWPI_HISTORY_TARGET", target)
        .stdin(Stdio::piped())
        .spawn()?;
    // SAFETY: the child and job handles are open and owned for this call.
    unsafe { AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))? };
    let start = Instant::now();
    child
        .stdin
        .take()
        .context("missing child stdin")?
        .write_all(&[1])?;
    let mut ms = 0;
    loop {
        ms += 200;
        std::thread::sleep(Duration::from_millis(ms).saturating_sub(start.elapsed()));
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "launcher failed: {status}");
            break;
        }
        sample(ms, false)?;
    }
    println!("build elapsed {:?}", start.elapsed());
    reference(job)?;
    // No new live build processes after completion. Drain late event buffers
    // and held handles for every cadence without adding intermediate samples.
    for _ in 0..3 {
        std::thread::sleep(Duration::from_secs(1));
        sample(ms, true)?;
    }
    if let Some(raw) = raw {
        raw.finish(&observers)?;
    }
    for o in &mut observers {
        o.report();
    }
    let ids = [editor.context("missing editor")?];
    let app = history.points(&ids, true, None);
    let process = history.points(&ids, false, None);
    let mut recovered = Work::default();
    for (pair, own) in app.windows(2).zip(process.iter().skip(1)) {
        let seconds = pair[1].at.duration_since(pair[0].at).as_secs_f64();
        let (Some(total), Some(own)) = (pair[1].usage, own.usage) else {
            continue;
        };
        recovered.private = recovered
            .private
            .max(total.private.saturating_sub(own.private));
        let (Some(a), Some(p)) = (total.rates, own.rates) else {
            continue;
        };
        if let (Some(a), Some(p)) = (a.cpu, p.cpu) {
            recovered.ticks +=
                ((a - p) * 100_000. * f64::from(super::process_history::processors()) * seconds)
                    .round() as u64;
        }
    }
    // The Windows job reports logical transfers. Physical disk counters are
    // verified against unbuffered I/O separately.
    println!(
        "history after build CPU {:.3} s, sampled peak {:.1} MiB",
        recovered.ticks as f64 / 1e7,
        recovered.private as f64 / MIB
    );
    ensure!(
        recovered.ticks > 0 && recovered.private > 0,
        "lost build history"
    );
    host.shutdown();
    Ok(())
}

/// Relay only the raw helper's result lines through RWPI's local output pipe.
struct Relay(std::sync::mpsc::Sender<String>, Vec<u8>);

impl Write for Relay {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        for &b in bytes {
            if b == b'\n' {
                let _ = self
                    .0
                    .send(String::from_utf8_lossy(&self.1).trim().to_owned());
                self.1.clear();
            } else {
                self.1.push(b);
            }
        }
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Raw {
    lines: std::sync::mpsc::Receiver<String>,
    reader: std::thread::JoinHandle<anyhow::Result<()>>,
}

impl Raw {
    fn start() -> anyhow::Result<Self> {
        use super::elevation::{run_elevated, OutputPipe};
        let pipe = OutputPipe::create()?;
        let name = pipe.name().to_owned();
        let exe = std::env::current_exe()?;
        let (tx, lines) = std::sync::mpsc::channel();
        let relay = pipe.relay_to(Relay(tx, Vec::new()))?;
        let reader = std::thread::spawn(move || {
            let status = run_elevated(
                &exe,
                vec![
                    "--ignored".into(),
                    "--exact".into(),
                    "collectors::etw::imp::history::raw_exit_counters".into(),
                    "--nocapture".into(),
                    "--skip".into(),
                    name,
                ],
            );
            relay.abandon();
            ensure!(status? == Some(0), "raw counter helper cancelled or failed");
            Ok(())
        });
        loop {
            let line = lines
                .recv_timeout(Duration::from_secs(150))
                .context("no response from raw helper")?;
            if line.contains("HISTORY_READY") {
                break;
            }
            println!("{line}");
        }
        Ok(Self { lines, reader })
    }

    fn finish(self, observers: &[Observer]) -> anyhow::Result<()> {
        self.reader
            .join()
            .map_err(|_| anyhow::anyhow!("reader thread panicked"))??;
        let mut transfers = HashMap::new();
        let mut total = Work::default();
        let mut max_peak = 0;
        for line in self.lines {
            let Some(fields) = line.strip_prefix("HISTORY_IO ") else {
                println!("{line}");
                continue;
            };
            let values = fields
                .split_whitespace()
                .map(str::parse::<u64>)
                .collect::<Result<Vec<_>, _>>()?;
            let [pid, create_time, r, w, peak] = values[..] else {
                anyhow::bail!("invalid counter record")
            };
            let id = ProcessId {
                pid: pid.try_into()?,
                create_time,
            };
            let work = Work {
                read: r * 1024,
                write: w * 1024,
                ..Default::default()
            };
            max_peak = max_peak.max(peak);
            transfers.insert(id, work);
            total.add(work);
        }
        println!(
            "ETW transfers {} processes, max raw CommitPeak {max_peak}",
            transfers.len()
        );
        total.report("ETW transfers");
        for o in observers {
            let mut combined = o.sampled;
            combined.add(o.final_counts);
            combined.ticks += o.estimated;
            let mut count = 0;
            for id in o.estimates.difference(&o.seen) {
                if let Some(work) = transfers.get(id) {
                    combined.add(*work);
                    count += 1;
                }
            }
            if count > 0 {
                println!("{} ms, ETW fills {count} otherwise unseen workers", o.ms);
                combined.report("with ETW fallback");
            }
        }
        ensure!(!transfers.is_empty(), "no transfer fields received");
        Ok(())
    }
}

// Keep the PID next to the app ID, using the four bytes otherwise lost
// to alignment in ProcessId. Work contains deltas and the current gauge.
#[derive(Clone, Copy)]
struct Tagged {
    created: u64,
    pid: u32,
    app: u32,
    work: Work,
}

impl Tagged {
    fn id(&self) -> ProcessId {
        ProcessId {
            pid: self.pid,
            create_time: self.created,
        }
    }
}

type Total = (u32, Work);

fn aggregate(rows: &[Tagged]) -> Box<[Total]> {
    let mut totals = HashMap::<u32, Work>::with_capacity(rows.len());
    for row in rows {
        totals.entry(row.app).or_default().add(row.work);
    }
    let mut result: Vec<_> = totals.into_iter().collect();
    result.sort_unstable_by_key(|p| p.0);
    result.into_boxed_slice()
}

fn scan(rows: &[Tagged], app: u32) -> Option<Work> {
    let mut work = None;
    for row in rows.iter().filter(|r| r.app == app) {
        work.get_or_insert_with(Work::default).add(row.work);
    }
    work
}

fn lookup(totals: &[Total], app: u32) -> Option<Work> {
    totals
        .binary_search_by_key(&app, |t| t.0)
        .ok()
        .map(|i| totals[i].1)
}

#[test]
fn stored_membership_and_totals_agree_after_exit_and_pid_reuse() {
    let row = |created, pid, app, ticks, private| Tagged {
        created,
        pid,
        app,
        work: Work {
            ticks,
            private,
            ..Default::default()
        },
    };
    let frames = [
        vec![row(1, 1, 0, 8, 100), row(2, 2, 0, 5, 120)],
        vec![
            row(1, 1, 0, 4, 95),
            row(2, 2, 0, 2, 0),
            row(3, 2, 1, 20, 300),
        ],
        vec![row(1, 1, 0, 3, 90)],
    ];
    for frame in &frames {
        let totals = aggregate(frame);
        for app in [0, 1] {
            assert_eq!(scan(frame, app), lookup(&totals, app));
        }
    }
    assert_eq!(scan(&frames[0], 0).unwrap().private, 220);
    assert_eq!(scan(&frames[1], 0).unwrap().ticks, 6);
    assert_eq!(scan(&frames[1], 0).unwrap().private, 95);
    assert_eq!(scan(&frames[2], 1), None);
}

fn measure(
    name: &str,
    n: usize,
    mut run: impl FnMut() -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    run()?;
    let start = Instant::now();
    let cpu = cpu_ms()?;
    for _ in 0..n {
        run()?;
    }
    println!(
        "{name:>24}: {:.4} ms CPU, {:.4} ms wall, n={n}",
        (cpu_ms()? - cpu) / n as f64,
        start.elapsed().as_secs_f64() * 1000. / n as f64
    );
    Ok(())
}

fn handles() -> anyhow::Result<u32> {
    let mut count = 0;
    // SAFETY: current process pseudo-handle and writable output.
    unsafe {
        windows::Win32::System::Threading::GetProcessHandleCount(GetCurrentProcess(), &mut count)?;
    }
    Ok(count)
}

fn private_bytes() -> anyhow::Result<i64> {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    let mut mem = PROCESS_MEMORY_COUNTERS_EX::default();
    // SAFETY: the extended structure starts with the base structure and the
    // supplied size is the actual writable size of the entire structure.
    unsafe {
        GetProcessMemoryInfo(
            GetCurrentProcess(),
            std::ptr::from_mut(&mut mem).cast(),
            size_of_val(&mem) as u32,
        )?;
    }
    Ok(mem.PrivateUsage as i64)
}

fn compare_grouping(infos: &[crate::model::apps::ProcessInfo]) {
    use crate::model::apps::{group_processes, ProcessInfo};
    let ui = group_processes(infos);
    let mut no_windows = infos.to_vec();
    for p in &mut no_windows {
        p.has_window = false;
    }
    let basic: Vec<_> = infos
        .iter()
        .map(|p| ProcessInfo {
            name: p.name.clone(),
            pid: p.pid,
            parent_pid: p.parent_pid,
            create_time: p.create_time,
            ..Default::default()
        })
        .collect();
    for (name, input) in [
        ("no visible windows", no_windows),
        ("process list only", basic),
    ] {
        let g = group_processes(&input);
        let changed = (0..infos.len())
            .filter(|&i| ui.groups[ui.group_of[i]].key != g.groups[g.group_of[i]].key)
            .count();
        println!(
            "{name}: {} groups vs {} in UI, {changed}/{} processes change group",
            g.groups.len(),
            ui.groups.len(),
            infos.len()
        );
    }
}

#[test]
#[ignore = "release cost of historical membership, rollups and queries"]
fn application_history_cost() -> anyhow::Result<()> {
    use std::hint::black_box;
    run_at_full_speed()?;
    let host = Host::new();
    let mut source = host.client();
    let mut list = ProcessLister::default();
    let mut identity = IdentityResolver::new();
    let mut map = ProcessMap::new();
    let entries = list.entries()?;
    let infos = identity.identify(&entries, None);
    compare_grouping(&infos);
    measure("list", 400, || {
        black_box(list.entries()?);
        Ok(())
    })?;
    measure("identity", 500, || {
        black_box(identity.identify(&entries, None));
        Ok(())
    })?;
    measure("map update", 1500, || {
        map.update(&infos, filetime_now());
        Ok(())
    })?;
    let reading = CpuReading {
        processes: entries
            .iter()
            .zip(&infos)
            .map(|(p, info)| ProcessReading {
                info: info.clone(),
                counters: p.cpu,
                threads: Vec::new(),
            })
            .collect(),
        ..Default::default()
    };
    let mut tracker = ExitTracker::new();
    let before = handles()?;
    tracker.flush(&mut source);
    tracker.update(&reading, &reading, &mut identity, &mut source);
    println!(
        "{} handles added, events {}",
        handles()? as i64 - before as i64,
        tracker.has_events()
    );
    measure("exit tracking, no churn", 5000, || {
        tracker.flush(&mut source);
        black_box(tracker.update(&reading, &reading, &mut identity, &mut source));
        Ok(())
    })?;

    let mut by_key = HashMap::<String, u32>::new();
    let mut previous = reading;
    let mut counters = HashMap::new();
    let mut collect = || -> anyhow::Result<Box<[Tagged]>> {
        tracker.flush(&mut source);
        let entries = list.entries()?;
        let infos = identity.identify(&entries, None);
        let now = filetime_now();
        map.update(&infos, now);
        let current = CpuReading {
            processes: entries
                .iter()
                .zip(infos)
                .map(|(p, info)| ProcessReading {
                    info,
                    counters: p.cpu,
                    threads: Vec::new(),
                })
                .collect(),
            ..Default::default()
        };
        let exits = tracker.update(&previous, &current, &mut identity, &mut source);
        map.add_exited_at(exits.iter().map(|e| (&e.info, e.exit.time)), now);
        let apps = map.apps();
        let index: Vec<_> = apps
            .groups()
            .iter()
            .map(|g| {
                if let Some(&id) = by_key.get(&g.key) {
                    return id;
                }
                let id = by_key.len() as u32;
                by_key.insert(g.key.clone(), id);
                id
            })
            .collect();
        let tag = |id: ProcessId, work| Tagged {
            created: id.create_time,
            pid: id.pid,
            app: index[apps.group_of(id).unwrap()],
            work,
        };
        counters.clear();
        counters.extend(
            previous
                .processes
                .iter()
                .map(|p| (ProcessId::of(&p.info), p.counters)),
        );
        let mut rows: Vec<_> = current
            .processes
            .iter()
            .zip(entries)
            .map(|(p, entry)| {
                let id = ProcessId::of(&p.info);
                let last = counters.get(&id).copied().unwrap_or_default();
                tag(
                    id,
                    Work::delta(p.counters, last, entry.memory.private_commit),
                )
            })
            .collect();
        rows.extend(
            exits
                .iter()
                .filter(|e| e.last != e.counted && !e.exit.estimated)
                .map(|e| tag(ProcessId::of(&e.info), Work::delta(e.last, e.counted, 0))),
        );
        rows.sort_unstable_by_key(Tagged::id);
        previous = current;
        Ok(rows.into_boxed_slice())
    };
    let first = collect()?;
    let mut counts = HashMap::<u32, usize>::new();
    for row in &first {
        *counts.entry(row.app).or_default() += 1;
    }
    let (&app, n) = counts
        .iter()
        .max_by_key(|(_, n)| **n)
        .context("no groups")?;
    println!(
        "{} processes, {} groups, query {} members, row {} B, total {} B",
        first.len(),
        counts.len(),
        n,
        size_of::<Tagged>(),
        size_of::<Total>()
    );
    let mut history = Vec::new();
    let mut totals = Vec::new();
    let base = private_bytes()?;
    let start = cpu_ms()?;
    for end in [240, 720, 3600] {
        while history.len() < end {
            history.push(collect()?);
        }
        let retained = history
            .iter()
            .map(|rows| size_of_val(&**rows))
            .sum::<usize>();
        println!(
            "{end} readings: CPU {:.3} ms/pass, rows {retained} B, private growth {} B",
            (cpu_ms()? - start) / end as f64,
            private_bytes()? - base
        );
    }
    let before = private_bytes()?;
    for frame in &history {
        totals.push(aggregate(frame));
    }
    println!(
        "totals extra payload {} B, private growth {} B, {} keys",
        totals
            .iter()
            .map(|rows| size_of_val(&**rows))
            .sum::<usize>(),
        private_bytes()? - before,
        by_key.len()
    );
    measure("aggregate per frame", 30000, || {
        black_box(aggregate(&first));
        Ok(())
    })?;
    for end in [240, 720, 3600] {
        let scanned = || {
            history[..end]
                .iter()
                .map(|frame| scan(frame, black_box(app)))
                .collect::<Vec<_>>()
        };
        let indexed = || {
            totals[..end]
                .iter()
                .map(|frame| lookup(frame, black_box(app)))
                .collect::<Vec<_>>()
        };
        assert_eq!(scanned(), indexed());
        let count = 360000 / end;
        measure(&format!("scan {end}"), count, || {
            black_box(scanned());
            Ok(())
        })?;
        measure(&format!("lookup {end}"), count * 10, || {
            black_box(indexed());
            Ok(())
        })?;
    }
    tracker.stop_events(&mut source);
    host.shutdown();
    Ok(())
}

/// Compare a connected but idle client to an active ExitTracker. PDH reads
/// just the installed service's CPU, excluding client-side work.
#[test]
#[ignore = "requires a running, compatible elevated RWPI service"]
fn history_trace_cost() -> anyhow::Result<()> {
    use super::pdh::{read_double, read_large, Query};
    use windows::core::w;
    let mut service =
        crate::service::source::connect_installed(false)?.context("service not running")?;
    ensure!(service.elevated(), "service must be elevated");
    let query = Query::open()?;
    let cpu = query.add(w!(r"\Process(rwpi-service)\% Processor Time"))?;
    let count = query.add(w!(r"\Process(rwpi-service)\Handle Count"))?;
    let private = query.add(w!(r"\Process(rwpi-service)\Private Bytes"))?;
    let pid = query.add(w!(r"\Process(rwpi-service)\ID Process"))?;
    let mut tracker = ExitTracker::new();
    let mut list = ProcessLister::default();
    let mut identity = IdentityResolver::new();
    let mut previous = CpuReading::default();
    let mut sample = |on: bool| -> anyhow::Result<()> {
        if on {
            tracker.flush(&mut service);
            ensure!(tracker.has_events(), "no process events");
        } else {
            tracker.stop_events(&mut service);
        }
        let entries = list.entries()?;
        let infos = identity.identify(&entries, None);
        let current = CpuReading {
            processes: entries
                .into_iter()
                .zip(infos)
                .map(|(p, info)| ProcessReading {
                    info,
                    counters: p.cpu,
                    threads: Vec::new(),
                })
                .collect(),
            ..Default::default()
        };
        if on {
            tracker.update(&previous, &current, &mut identity, &mut service);
        }
        previous = current;
        Ok(())
    };
    query.collect()?;
    println!(
        "service handles before {} private {}",
        read_large(count)?,
        read_large(private)?
    );
    for on in [false, true, true, false] {
        sample(on)?;
        std::thread::sleep(Duration::from_secs(2));
        query.collect()?;
        let start = Instant::now();
        for i in 1..=25 {
            sample(on)?;
            std::thread::sleep(Duration::from_secs(i).saturating_sub(start.elapsed()));
        }
        query.collect()?;
        println!(
            "trace {on}, service CPU {:.3} ms/s, handles {}, private {}",
            read_double(cpu).context("missing CPU counter")? * 10.,
            read_large(count)?,
            read_large(private)?
        );
    }
    ensure!(
        read_large(pid)? == u64::from(service.pid()),
        "wrong service process"
    );
    Ok(())
}
