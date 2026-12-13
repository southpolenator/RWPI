//! Experiment: how much a memory scan gains from the previous one, by the time
//! since it. The service keeps one scanner for every UI, so a UI started later
//! finds what the last scan classified; a background scan every few minutes
//! would keep that fresh while no UI runs. This measures whether it would be
//! worth its CPU: a cold scan, then scans after each of the given gaps.
//!
//! Runs as the service does (power throttling off, `Privileged::scan` in this
//! process).
//!
//! ```sh
//! cargo run --release -p rwpi-data --example scan_warmth -- 5 60 300 600
//! ```

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    use rwpi_data::collectors::power::run_at_full_speed;
    use rwpi_data::collectors::privileged::{Host, Privileged, ScanRequest};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let gaps: Vec<u64> = std::env::args()
        .skip(1)
        .map(|a| a.parse())
        .collect::<Result<_, _>>()?;
    run_at_full_speed()?;
    let cpu = || {
        let (mut created, mut exited) = (FILETIME::default(), FILETIME::default());
        let (mut k, mut u) = (FILETIME::default(), FILETIME::default());
        // SAFETY: a pseudo-handle and valid out-pointers.
        let _ = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut k,
                &mut u,
            )
        };
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Duration::from_nanos((ticks(k) + ticks(u)) * 100)
    };
    let host = Host::new();
    let mut p = host.client();
    let request = ScanRequest {
        processes: Vec::new(),
        recheck: None,
        match_contents: true,
        classify_private: true,
    };
    println!("elevated {}", p.elevated());
    let mut scan = |label: String| -> anyhow::Result<()> {
        let (wall, before) = (Instant::now(), cpu());
        let attribution = p.scan(&request)?;
        let (wall, used) = (wall.elapsed(), cpu() - before);
        println!(
            "{label:>14}: {:5.0} ms wall, {:5.0} ms CPU, {} processes",
            wall.as_secs_f64() * 1e3,
            used.as_secs_f64() * 1e3,
            attribution.processes.len()
        );
        Ok(())
    };
    scan("cold".into())?;
    for gap in gaps {
        std::thread::sleep(Duration::from_secs(gap));
        scan(format!("after {gap} s"))?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
