//! Whether RWPI runs elevated, and restarting it elevated.
//!
//! Elevation decides how much the working-set scan can read: unelevated, only the
//! user's own processes can be opened.

use std::time::Duration;

pub use imp::ElevatedProcess;

/// Result of asking Windows to start an elevated copy.
#[derive(Debug)]
pub enum Relaunch {
    /// The elevated copy was started. The caller should exit once its window shows
    /// ([`ElevatedProcess::wait_until_shown`]); exiting earlier hands the foreground
    /// to another application, and the new window then opens behind it.
    Started(ElevatedProcess),
    /// The user declined the UAC prompt.
    Cancelled,
}

/// What [`ElevatedProcess::wait_until_shown`] saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Startup {
    /// The elevated copy shows a window.
    Shown,
    /// The elevated copy exited without showing one.
    Exited,
    /// Neither happened in time; the copy is still starting.
    TimedOut,
}

/// Whether the current process runs with an elevated (administrator) token.
pub fn is_elevated() -> bool {
    imp::is_elevated()
}

/// Starts this executable again, elevated, with `args` and the same working
/// directory. Shows the UAC prompt, owned by this process's window, and blocks
/// until it is answered, so call it off the UI thread. While the caller is the
/// foreground application, the new process is allowed to take the foreground.
pub fn relaunch_elevated(args: Vec<String>) -> anyhow::Result<Relaunch> {
    imp::relaunch_elevated(args)
}

/// Brings this process's main window to the foreground. Windows only allows it if
/// this process may set the foreground (e.g. it was granted that by the instance
/// that started it); otherwise it does nothing.
pub fn bring_own_window_to_front() {
    imp::bring_own_window_to_front()
}

/// How often [`ElevatedProcess::wait_until_shown`] looks for the window.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Joins arguments into a command line that `CommandLineToArgvW` splits back into
/// the same arguments.
fn quote_args<I: IntoIterator<Item = String>>(args: I) -> String {
    args.into_iter()
        .map(|arg| quote_arg(&arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are escapes: double them, then escape it.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    // Backslashes before the closing quote must be doubled too.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use anyhow::Context;
    use windows::core::{w, BOOL, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetProcessId, OpenProcessToken, WaitForSingleObject,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GetWindow, GetWindowThreadProcessId,
        IsWindowVisible, SetForegroundWindow, GW_OWNER,
    };

    use super::{quote_args, Relaunch, Startup, POLL_INTERVAL};

    /// An elevated copy started by [`relaunch_elevated`].
    #[derive(Debug)]
    pub struct ElevatedProcess {
        handle: HANDLE,
        pid: u32,
    }

    // SAFETY: the process handle is owned by this value alone and process handles
    // may be used from any thread.
    unsafe impl Send for ElevatedProcess {}

    impl ElevatedProcess {
        /// Blocks until the process shows a window, exits, or `timeout` passes.
        pub fn wait_until_shown(&self, timeout: Duration) -> Startup {
            let start = Instant::now();
            loop {
                if main_window(self.pid).is_some() {
                    return Startup::Shown;
                }
                let wait = POLL_INTERVAL.as_millis() as u32;
                // SAFETY: `handle` is a valid process handle owned by `self`.
                if unsafe { WaitForSingleObject(self.handle, wait) } == WAIT_OBJECT_0 {
                    return Startup::Exited;
                }
                if start.elapsed() >= timeout {
                    return Startup::TimedOut;
                }
            }
        }
    }

    impl Drop for ElevatedProcess {
        fn drop(&mut self) {
            // SAFETY: the handle was handed to us by ShellExecuteExW and is closed
            // only here.
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }

    pub fn bring_own_window_to_front() {
        if let Some(hwnd) = main_window(std::process::id()) {
            // SAFETY: `hwnd` is a window handle; a stale one only makes this fail.
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
    }

    /// A visible, unowned top-level window of process `pid`.
    fn main_window(pid: u32) -> Option<HWND> {
        struct Search {
            pid: u32,
            found: Option<HWND>,
        }
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` is the `Search` passed to EnumWindows below, which
            // outlives the enumeration.
            let search = unsafe { &mut *(lparam.0 as *mut Search) };
            let mut pid = 0;
            // SAFETY: `hwnd` comes from EnumWindows; `pid` is a valid out-pointer.
            unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
            // SAFETY: plain queries on a window handle from EnumWindows.
            let main =
                unsafe { IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).is_err() };
            if pid == search.pid && main {
                search.found = Some(hwnd);
                return false.into();
            }
            true.into()
        }
        let mut search = Search { pid, found: None };
        // SAFETY: the callback only uses `search`, which lives until EnumWindows
        // returns. Stopping early is reported as an error, which is expected.
        let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut search as isize)) };
        search.found
    }

    /// `SW_SHOWNORMAL`; avoids enabling the window-messaging feature for one constant.
    const SHOW_NORMAL: i32 = 1;

    pub fn is_elevated() -> bool {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid
        // out-pointer.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        // SAFETY: `token` is open with TOKEN_QUERY; the buffer is a TOKEN_ELEVATION of
        // the size passed.
        let queried = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        // SAFETY: `token` was opened above and is not used after this.
        let _ = unsafe { CloseHandle(token) };
        queried.is_ok() && elevation.TokenIsElevated != 0
    }

    pub fn relaunch_elevated(args: Vec<String>) -> anyhow::Result<Relaunch> {
        let exe = std::env::current_exe().context("cannot locate the executable")?;
        let dir = std::env::current_dir().context("cannot read the working directory")?;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let exe = wide(exe.as_os_str());
        let dir = wide(dir.as_os_str());
        let params = wide(quote_args(args).as_ref());
        // Without an owner window the UAC prompt may only flash in the taskbar.
        let owner = main_window(std::process::id()).map(|hwnd| hwnd.0 as isize);

        // ShellExecuteEx may use shell extensions and wants COM initialized on the
        // calling thread; a dedicated thread keeps that out of the caller's thread.
        std::thread::Builder::new()
            .name("elevate".into())
            .spawn(move || shell_execute_runas(&exe, &params, &dir, owner))
            .context("cannot start the elevation thread")?
            .join()
            .map_err(|_| anyhow::anyhow!("the elevation thread panicked"))?
    }

    fn shell_execute_runas(
        exe: &[u16],
        params: &[u16],
        dir: &[u16],
        owner: Option<isize>,
    ) -> anyhow::Result<Relaunch> {
        // SAFETY: called once on this fresh thread, balanced by CoUninitialize below
        // when it succeeds.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
            hwnd: HWND(owner.unwrap_or(0) as *mut _),
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            lpDirectory: PCWSTR(dir.as_ptr()),
            nShow: SHOW_NORMAL,
            ..Default::default()
        };
        // SAFETY: `info` is fully initialized with cbSize set; the strings it points
        // to are NUL-terminated and outlive the call.
        let result = unsafe { ShellExecuteExW(&mut info) };
        if com.is_ok() {
            // SAFETY: balances the successful CoInitializeEx above.
            unsafe { CoUninitialize() };
        }
        match result {
            // Count it as started only if a process really was created, so a declined
            // prompt can never close the running instance.
            Ok(()) if !info.hProcess.is_invalid() => {
                // SEE_MASK_NOCLOSEPROCESS hands the process handle to us; the
                // ElevatedProcess owns it from here on.
                let process = ElevatedProcess {
                    handle: info.hProcess,
                    // SAFETY: a valid process handle.
                    pid: unsafe { GetProcessId(info.hProcess) },
                };
                // The new process was started by the UAC service, not by us, so it
                // may not take the foreground on its own. As the foreground
                // application, we can allow it. Failure only costs the focus.
                // SAFETY: no preconditions.
                if let Err(e) = unsafe { AllowSetForegroundWindow(process.pid) } {
                    tracing::debug!("AllowSetForegroundWindow: {e}");
                }
                Ok(Relaunch::Started(process))
            }
            Ok(()) => {
                anyhow::bail!("ShellExecuteExW(runas) reported success but started no process")
            }
            Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => Ok(Relaunch::Cancelled),
            Err(e) => Err(e).context("ShellExecuteExW(runas) failed"),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::time::Duration;

    use super::{Relaunch, Startup};

    #[derive(Debug)]
    pub struct ElevatedProcess;

    impl ElevatedProcess {
        pub fn wait_until_shown(&self, _timeout: Duration) -> Startup {
            Startup::Exited
        }
    }

    pub fn is_elevated() -> bool {
        false
    }

    pub fn relaunch_elevated(_args: Vec<String>) -> anyhow::Result<Relaunch> {
        anyhow::bail!("elevation is only supported on Windows")
    }

    pub fn bring_own_window_to_front() {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_only_when_needed() {
        assert_eq!(quote_args(["a".into(), "b c".into()]), r#"a "b c""#);
        assert_eq!(quote_args(["".into()]), r#""""#);
    }

    #[test]
    fn escapes_quotes_and_trailing_backslashes() {
        assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
        assert_eq!(quote_arg(r"C:\My Dir\"), r#""C:\My Dir\\""#);
        assert_eq!(quote_arg(r"a\b"), r"a\b");
    }
}
