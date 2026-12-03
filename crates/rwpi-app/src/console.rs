//! Console handling for a GUI-subsystem executable.
//!
//! The binary is built with `windows_subsystem = "windows"`, so it never gets a
//! console of its own. When it is started from a terminal we attach to that
//! terminal's console so logs remain visible. When stdio is already redirected
//! (e.g. `cargo run`, an IDE task, or `rwpi 2> log.txt`) the inherited handles
//! are valid and are left untouched.

#[cfg(windows)]
pub fn attach_parent_console() {
    use windows::Win32::System::Console::{
        AttachConsole, GetStdHandle, ATTACH_PARENT_PROCESS, STD_ERROR_HANDLE,
    };

    // SAFETY: GetStdHandle has no preconditions; it only reads process state.
    let has_stderr = unsafe { GetStdHandle(STD_ERROR_HANDLE) }
        .map(|h| !h.is_invalid() && !h.0.is_null())
        .unwrap_or(false);
    if has_stderr {
        return;
    }

    // Fails harmlessly when the parent has no console (Explorer, Start menu, ...).
    // On success Windows sets the process's null std handles to the console,
    // and Rust's std looks the handles up on every write, so println!/eprintln!
    // and the tracing subscriber start working immediately.
    // SAFETY: AttachConsole has no memory-safety preconditions; failure is reported
    // via the return value, which we intentionally ignore.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(windows))]
pub fn attach_parent_console() {}
