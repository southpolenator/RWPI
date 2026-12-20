//! Accelerated release benchmark. Run without other builds or profilers:
//! cargo run --release -p rwpi-data --example process_history_cost
//! Append -- --service to compare the service worker at its real 1 s cadence.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    use rwpi_data::collectors::power::run_at_full_speed;
    use rwpi_data::collectors::process_history::{processors, ProcessHistoryCollector};
    use rwpi_data::model::process_history::Window;
    use rwpi_data::service::history::{Background, BackgroundSpeed, HistoryKeeper, ProcessHistory};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn cpu() -> anyhow::Result<f64> {
        let (mut start, mut end, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: valid output pointers and the current process pseudo-handle.
        unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut start,
                &mut end,
                &mut kernel,
                &mut user,
            )?
        };
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Ok((ticks(kernel) + ticks(user)) as f64 / 10_000.)
    }

    fn private() -> anyhow::Result<usize> {
        let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
        // SAFETY: the extended structure begins with the base structure and
        // the supplied size covers the entire writable allocation.
        unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                std::ptr::from_mut(&mut memory).cast(),
                size_of_val(&memory) as u32,
            )?;
        }
        Ok(memory.PrivateUsage)
    }

    run_at_full_speed()?;
    if std::env::args().any(|arg| arg == "--service") {
        // No registry writes or installation. Compare the same worker and
        // collectors after startup, alternating the order to reduce drift.
        let keeper = HistoryKeeper::new();
        let high = Background {
            plugged: BackgroundSpeed::High,
            battery: BackgroundSpeed::High,
            process_battery: BackgroundSpeed::High,
            process_window: Window::Hour,
            ..Background::OFF
        };
        keeper.set(high)?;
        std::thread::sleep(Duration::from_secs(4));
        for enabled in [false, true, true, false] {
            keeper.set(Background {
                processes: enabled,
                ..high
            })?;
            let start = keeper.history().cpu.len();
            let before = cpu()?;
            std::thread::sleep(Duration::from_secs(30));
            let used = cpu()? - before;
            let n = keeper.history().cpu.len() - start;
            anyhow::ensure!(n > 0, "no chart readings");
            println!(
                "processes {enabled}: {n} passes, {used:.3} ms CPU, {:.3} ms/pass",
                used / n as f64
            );
        }
        return Ok(());
    }
    let interval = Duration::from_secs(1);
    let first = Instant::now();
    let before = cpu()?;
    let mut collector = ProcessHistoryCollector::default();
    let initial = collector.sample(interval)?;
    println!(
        "first sample: {:.3} ms CPU, {:.3} ms wall",
        cpu()? - before,
        first.elapsed().as_secs_f64() * 1000.
    );
    let ids: Vec<_> = initial
        .instances()
        .filter(|id| id.pid == std::process::id())
        .collect();
    let cores = processors();
    println!(
        "{cores} logical processors, {} processes, {} bytes/frame",
        initial.instances().count(),
        initial.bytes()
    );
    anyhow::ensure!(ids.len() == 1, "benchmark process missing");
    let mut kept = ProcessHistory::default();
    let base = private()?;
    let mut total = 0;
    let mut count = 0;
    for end in [180, 240, 720, 900, 3600] {
        let started = Instant::now();
        let before = cpu()?;
        for _ in count..end {
            let frame = collector.sample(interval)?;
            total += frame.instances().count();
            kept.push(frame, Window::Hour);
        }
        let samples = (end - count) as f64;
        println!("all, {end} frames: {:.3} ms CPU, {:.3} ms wall per sample this block; {} process samples, {} bytes retained, {} private byte growth",
            (cpu()? - before) / samples, started.elapsed().as_secs_f64() * 1000. / samples, total, kept.bytes(), private()? as i64 - base as i64);
        let started = Instant::now();
        let points = kept.points(&ids, true, None);
        println!(
            "application series: {} points, {:?} wall",
            points.len(),
            started.elapsed()
        );
        count = end;
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
