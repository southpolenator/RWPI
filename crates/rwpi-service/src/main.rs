//! The RWPI service: makes the calls that need administrator rights (memory of
//! every process, network and disk use per process, process start and exit
//! events, GPU allocations, other users' thread names and command lines) for
//! RWPI's UI, which then runs without them.
//!
//! ```text
//! rwpi-service --service              run under the service control manager (as installed)
//! rwpi-service [--console]            serve from a console (as administrator; development)
//! rwpi-service install [--build BUILD] install or update the service (administrator);
//!                                     refused if BUILD is not this build (`protocol::BUILD`)
//! rwpi-service stop                   stop the service (administrator)
//! rwpi-service command-lines on|off  let clients that are not elevated have other
//!                                     users' command lines, or not (administrator)
//! rwpi-service background AC BAT ENABLED WINDOW PROCESS_AC PROCESS_BAT
//!                                     change recording (seconds, ENABLED 0|1, administrator)
//! rwpi-service uninstall              remove the service (administrator)
//! ```
//!
//! The service serves administrators only (elevated or not). Each command
//! also takes `--return-focus PID`: the process to hand the foreground back to
//! when it ends (the UI that ran it through UAC).

use std::process::ExitCode;

use anyhow::Context;
use rwpi_data::collectors::elevation;
use rwpi_data::collectors::pipe::{Listener, PIPE_NAME};
use rwpi_data::collectors::power;
use rwpi_data::collectors::privileged::Host;
use rwpi_data::collectors::service_control;
use rwpi_data::service::history::{Background, HistoryKeeper};
use rwpi_data::service::protocol;
use rwpi_data::service::server::{serve, Access};
use std::sync::Arc;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // Run elevated from the UI (Settings › Service), this program took the
    // foreground; it hands it back so the UI's window can return to the front.
    let return_focus = match args.iter().position(|a| a == "--return-focus") {
        Some(at) if at + 1 < args.len() => {
            let pid = args[at + 1].parse::<u32>().ok();
            args.drain(at..at + 2);
            pid
        }
        _ => None,
    };
    let result = run(&args);
    if let Some(pid) = return_focus {
        elevation::hand_foreground_to(pid);
    }
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) if e.is::<OtherBuild>() => ExitCode::from(service_control::EXIT_OTHER_BUILD),
        Err(e) => {
            tracing::error!("{e:#}");
            eprintln!("rwpi-service: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        Some("--service") => run_service(),
        None | Some("--console") => run_console(),
        Some("install") => install(&args[1..]),
        Some("stop") => {
            log_to_stderr();
            require_elevation().and_then(|()| service_control::stop())
        }
        Some("background") => {
            log_to_stderr();
            require_elevation()?;
            let background = Background::from_command_args(&args[1..])?;
            let service_control::Status::Running { pid } = service_control::status()? else {
                anyhow::bail!("the RWPI service is not running");
            };
            rwpi_data::service::client::ServiceClient::connect(PIPE_NAME, Some(pid))?
                .context("the RWPI service did not answer")?
                .set_background(background)
        }
        Some("command-lines") => {
            log_to_stderr();
            require_elevation().and_then(|()| command_lines(args.get(1).map(String::as_str)))
        }
        Some("uninstall") => {
            log_to_stderr();
            require_elevation().and_then(|()| service_control::uninstall())
        }
        Some(other) => Err(anyhow::anyhow!(
            "unknown argument {other:?}; see the program's documentation"
        )),
    }
}

/// Sets whether clients that are not elevated get other users' command lines
/// ([`service_control::COMMAND_LINES_UNELEVATED`]); the service reads it at
/// each request.
fn command_lines(value: Option<&str>) -> anyhow::Result<()> {
    let on = match value {
        Some("on") => 1,
        Some("off") => 0,
        _ => anyhow::bail!("command-lines takes on or off"),
    };
    service_control::set_setting(service_control::COMMAND_LINES_UNELEVATED, on)
}

/// `install` was asked for by a UI of another build.
#[derive(Debug)]
struct OtherBuild;

impl std::fmt::Display for OtherBuild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the UI is another build")
    }
}

impl std::error::Error for OtherBuild {}

fn log_to_stderr() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
}

fn require_elevation() -> anyhow::Result<()> {
    anyhow::ensure!(
        elevation::is_elevated(),
        "needs administrator rights (run it from an administrator terminal)"
    );
    Ok(())
}

fn install(args: &[String]) -> anyhow::Result<()> {
    log_to_stderr();
    let mut build = None;
    let mut rest = args.iter();
    while let Some(flag) = rest.next() {
        match (flag.as_str(), rest.next()) {
            ("--build", Some(id)) => build = Some(id.clone()),
            _ => anyhow::bail!("usage: rwpi-service install [--build BUILD]"),
        }
    }
    // The UI passes its build: Update copies the rwpi-service.exe next to it,
    // which may be another build (rebuilt rwpi.exe alone), and installing that
    // would leave a service the UI cannot use, or one without its changes.
    if let Some(build) = build {
        if build != protocol::BUILD {
            eprintln!(
                "rwpi-service: this is build {}, the UI {build}; build both",
                protocol::BUILD
            );
            return Err(OtherBuild.into());
        }
    }
    require_elevation()?;
    let program = std::env::current_exe().context("cannot locate this program")?;
    service_control::install(&program)?;
    tracing::info!(
        "installed the RWPI service in {}",
        service_control::install_dir().display()
    );
    Ok(())
}

fn run_console() -> anyhow::Result<()> {
    log_to_stderr();
    full_speed();
    if !elevation::is_elevated() {
        tracing::warn!("not running as administrator: clients get what they could read themselves");
    }
    let listener = Listener::create(PIPE_NAME)?;
    let access = Access::Administrators;
    tracing::info!("serving administrators on {PIPE_NAME}");
    let host = Host::new();
    let history = history_keeper(&host);
    prepare(&host, &history);
    serve(listener, access, host, history)
}

fn run_service() -> anyhow::Result<()> {
    log_to_file();
    full_speed();
    let listener = Listener::create(PIPE_NAME)?;
    let access = Access::Administrators;
    tracing::info!("serving administrators on {PIPE_NAME}");
    match rwpi_data::collectors::elevation::own_privileges() {
        Ok(privileges) => tracing::info!("privileges: {}", privileges.join(", ")),
        Err(e) => tracing::warn!("cannot read the privileges: {e:#}"),
    }
    let host = Host::new();
    let history = history_keeper(&host);
    prepare(&host, &history);
    let serving = host.clone();
    let started = service_control::run_as_service(
        move || {
            if let Err(e) = serve(listener, access, serving, history) {
                tracing::error!("serving failed: {e:#}");
            }
        },
        move || {
            tracing::info!("stopping");
            host.shutdown();
        },
    )?;
    anyhow::ensure!(
        started,
        "--service is for the service control manager; run without it from a console"
    );
    Ok(())
}

/// Keeps the charts' history at the background speeds the user set
/// (Settings › Service), and Windows' energy estimates coming meanwhile.
fn history_keeper(host: &Host) -> Arc<HistoryKeeper> {
    Arc::new(HistoryKeeper::recorded(host))
}

/// Prepares, once, what makes a UI's first readings faster, while background
/// work is on for the current power source (the user's choice, Settings ›
/// Service): the tag search in driver files behind RAM › Pools and Drivers,
/// ~1 s of CPU once (~0 ms per second over a day).
fn prepare(host: &Host, history: &HistoryKeeper) {
    if history.interval().is_none() {
        return;
    }
    let host = host.clone();
    let spawned = std::thread::Builder::new()
        .name("prepare".into())
        .spawn(move || {
            let start = std::time::Instant::now();
            match host.prepare_kernel() {
                Ok(()) => tracing::info!("driver files searched in {:?}", start.elapsed()),
                Err(e) => tracing::warn!("cannot search the driver files: {e:#}"),
            }
        });
    if let Err(e) = spawned {
        tracing::warn!("cannot start preparing: {e}");
    }
}

/// Works at full speed: without a window, Windows would give the service Eco
/// QoS, which doubled the time and CPU time of a memory scan (see
/// `power::run_at_full_speed`). Idle, the service waits and uses no CPU.
fn full_speed() {
    if let Err(e) = power::run_at_full_speed() {
        tracing::warn!("cannot opt out of power throttling: {e:#}");
    }
}

/// Logs to `ProgramData\RWPI\service.log`: a service has no console. Only in
/// the folder the installer made for administrators (`service_control::open_log`);
/// without it, the service runs without a log rather than write as SYSTEM
/// where a user could have put a link.
fn log_to_file() {
    match service_control::open_log() {
        Ok(file) => tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(std::sync::Mutex::new(file))
            .init(),
        Err(e) => eprintln!("rwpi-service: not logging: {e:#}"),
    }
}
