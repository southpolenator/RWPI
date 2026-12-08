// Build as a GUI-subsystem executable so Windows does not allocate a console
// window when the app is launched from Explorer / Start menu.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod assets;
mod components;
mod console;
mod restore;
mod sampler;
mod settings;
mod theme;
mod views;

fn main() {
    console::attach_parent_console();
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    app::run();
}
