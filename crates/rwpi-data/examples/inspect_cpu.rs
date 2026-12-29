//! Exercise the UI's inspector without a window: inspect_cpu <pid> [seconds].
use anyhow::Context;
use rwpi_data::collectors::{app_cpu::AppCpuCollector, privileged::Host};
use rwpi_data::model::process_map::{ProcessId, ProcessMap};
use rwpi_data::provider::inspection::{start, Update};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let pid: u32 = args.next().context("expected a PID")?.parse()?;
    let seconds = args.next().map(|s| s.parse()).transpose()?.unwrap_or(15);
    let cpu =
        AppCpuCollector::new()?.sample(None, &mut ProcessMap::new(), &mut Host::new().client())?;
    let p = cpu
        .processes
        .iter()
        .find(|p| p.pid == pid && p.exit.is_none())
        .context("process not running")?;
    let id = ProcessId {
        pid,
        create_time: p.create_time,
    };
    println!("{} (PID {pid})", p.name);
    let (_stop, updates) = start(Host::new(), id, seconds)?;
    while let Some(batch) = updates.recv_blocking() {
        for update in batch {
            if let Update::Finished(report) = update {
                let report = report?;
                println!("{report:#?}");
                if report.seconds > 0. {
                    println!(
                        "Kernel {:.2} ms/s, user {:.2} ms/s, {:.0} switches/s",
                        report.kernel as f64 / 10_000. / report.seconds,
                        report.user as f64 / 10_000. / report.seconds,
                        report.switches as f64 / report.seconds
                    );
                }
                return Ok(());
            }
        }
    }
    anyhow::bail!("inspection ended without a report")
}
