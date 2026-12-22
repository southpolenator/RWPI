// Build as a GUI-subsystem executable so Windows does not allocate a console
// window when the app is launched from Explorer / Start menu.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod assets;
mod components;
mod console;
mod i18n;
mod provider;
mod restore;
mod saved_window;
mod settings;
mod task_manager;
mod terminate;
mod theme;
mod views;
mod window_size;

use rwpi_data::collectors::elevation;

fn main() {
    let args = task_manager::app_args();
    task_manager::run_helper(&args);
    terminate::run_helper(&args);
    let new_window = args.iter().any(|arg| arg == "--new-window");
    let restore = restore::Restore::parse(args);
    // A restarted copy must not attach to a console: its parent is the old
    // instance, whose console (e.g. an IDE task's terminal) may close when that
    // instance exits, and Windows ends every process attached to a closing
    // console. Its output goes through the old instance instead.
    let restarter = match &restore.output_pipe {
        Some(pipe) => Some(elevation::connect_output(pipe)),
        None => {
            if !restore.is_restart() {
                console::attach_parent_console();
            }
            None
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        // A failed write would be reported with `eprintln!`, which panics when
        // stderr is broken, e.g. the output pipe of a restart whose old instance
        // has just ended.
        .log_internal_errors(false)
        .init();
    match restarter {
        Some(Ok(restarter)) => {
            if let Err(e) = restarter.exit_with_it() {
                tracing::warn!("cannot watch the restarting instance: {e}");
            }
        }
        Some(Err(e)) => tracing::warn!("cannot relay output to the restarting instance: {e:#}"),
        None => {}
    }

    if let Some(handoff) = app::run(restore, new_window) {
        std::process::exit(handoff.finish());
    }
}
