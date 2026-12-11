//! Experiment: how the memory scan's speed depends on the quality of service
//! Windows gives the process. On hybrid processors (performance and efficiency
//! cores) a process Windows considers background work (no window: a service)
//! gets a low or Eco QoS and runs on efficiency cores at lower clocks.
//!
//! Runs the service's scan (`Privileged::scan` in this process) with the
//! process's power throttling left to Windows, turned off (high QoS) or forced
//! on (Eco QoS), and reports wall and CPU time per scan.
//!
//! ```sh
//! cargo run --release -p rwpi-data --example scan_qos -- default|high|eco
//! ```

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use std::time::{Duration, Instant};

    use rwpi_data::collectors::privileged::{Host, Privileged, ScanRequest};
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };

    const SCANS: usize = 8;
    let mode = std::env::args().nth(1).unwrap_or_else(|| "default".into());
    let state = match mode.as_str() {
        "default" => None,
        // Control the execution speed: 0 = never throttle (high QoS), the flag
        // = always throttle (Eco QoS).
        "high" => Some(0),
        "eco" => Some(PROCESS_POWER_THROTTLING_EXECUTION_SPEED),
        other => anyhow::bail!("unknown mode {other}: default, high or eco"),
    };
    if let Some(state) = state {
        let throttling = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: state,
        };
        // SAFETY: a pseudo-handle and a valid structure of the size passed.
        unsafe {
            SetProcessInformation(
                GetCurrentProcess(),
                ProcessPowerThrottling,
                (&raw const throttling).cast(),
                size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
            )
        }?;
    }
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
    println!("mode {mode}, elevated {}", p.elevated());
    let (mut walls, mut cpus) = (Vec::new(), Vec::new());
    for i in 0..SCANS {
        let (wall, before) = (Instant::now(), cpu());
        let attribution = p.scan(&request)?;
        let (wall, used) = (wall.elapsed(), cpu() - before);
        println!(
            "scan {i}: {:4.0} ms wall, {:4.0} ms CPU, {} processes",
            wall.as_secs_f64() * 1e3,
            used.as_secs_f64() * 1e3,
            attribution.processes.len()
        );
        // The first scan reuses nothing; the service's are mostly reuses.
        if i > 0 {
            walls.push(wall);
            cpus.push(used);
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    walls.sort();
    cpus.sort();
    println!(
        "median of {}: {:.0} ms wall, {:.0} ms CPU",
        walls.len(),
        walls[walls.len() / 2].as_secs_f64() * 1e3,
        cpus[cpus.len() / 2].as_secs_f64() * 1e3
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() {}
