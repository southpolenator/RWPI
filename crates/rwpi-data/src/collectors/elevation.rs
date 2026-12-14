//! Whether RWPI runs elevated, and restarting it elevated.
//!
//! Elevation decides how much the working-set scan can read: unelevated, only the
//! user's own processes can be opened.
//!
//! To whoever started RWPI (a terminal, an IDE task, a script), an elevated restart
//! should look like the same process carrying on. The old instance therefore stays,
//! without a window, while the elevated copy runs: it relays the copy's output to
//! its own stderr through an [`OutputPipe`], and exits with the copy's exit code
//! ([`ElevatedProcess::wait_for_exit`]). The copy in turn exits when the old
//! instance ends, e.g. on Ctrl+C ([`Restarter::exit_with_it`]).

use std::time::Duration;

pub use imp::{trim_memory, ElevatedProcess, OutputPipe, OutputRelay, Restarter};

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

/// The names of the privileges in this process's token, enabled or not
/// (the RWPI service logs them: Windows keeps only those it declares).
pub fn own_privileges() -> anyhow::Result<Vec<String>> {
    imp::own_privileges()
}

/// Starts this executable again, elevated, with `args` and the same working
/// directory. Shows the UAC prompt, owned by this process's window, and blocks
/// until it is answered, so call it off the UI thread. While the caller is the
/// foreground application, the new process is allowed to take the foreground.
pub fn relaunch_elevated(args: Vec<String>) -> anyhow::Result<Relaunch> {
    imp::relaunch_elevated(args)
}

/// Runs `program` with `args` as administrator, without a window: shows the UAC
/// prompt, owned by this process's window, and waits until the program has
/// ended. Returns its exit code, or `None` when the prompt was declined. Blocks,
/// so call it off the UI thread.
///
/// The elevated program takes the foreground from this process (Windows gives it
/// to the program the user approved), and when it ends without a window the
/// foreground goes to no window of ours. So this brings this process's window back
/// to the front afterwards; for Windows to allow that, the program should call
/// [`hand_foreground_to`] with this process's ID before it ends.
pub fn run_elevated(program: &std::path::Path, args: Vec<String>) -> anyhow::Result<Option<u32>> {
    imp::run_elevated(program, args)
}

/// Brings this process's main window to the foreground. Windows only allows it if
/// this process may set the foreground (e.g. it was granted that by the instance
/// that started it); otherwise it does nothing.
pub fn bring_own_window_to_front() {
    imp::bring_own_window_to_front()
}

/// Allows process `pid` to take the foreground, as this process may: an elevated
/// helper hands it back to the program that ran it ([`run_elevated`]). Failure
/// only costs the focus.
pub fn hand_foreground_to(pid: u32) {
    imp::hand_foreground_to(pid)
}

/// Connects this process, started by an elevated restart, to the output pipe of
/// the instance that restarted it: stdout and stderr go to the pipe from now on.
/// Call it before anything is written to them.
pub fn connect_output(pipe_name: &str) -> anyhow::Result<Restarter> {
    imp::connect_output(pipe_name)
}

/// How often [`ElevatedProcess::wait_until_shown`] looks for the window.
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Buffer of the output pipe; a writer blocks only while this much is unread.
const PIPE_BUFFER: u32 = 64 * 1024;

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
    use std::fs::File;
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use anyhow::Context;
    use windows::core::PWSTR;
    use windows::core::{w, BOOL, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_CANCELLED, ERROR_NO_DATA, ERROR_PIPE_CONNECTED, GENERIC_WRITE, HANDLE,
        HWND, LPARAM, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::{
        GetTokenInformation, LookupPrivilegeNameW, TokenElevation, TokenPrivileges,
        TOKEN_ELEVATION, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_SHARE_NONE,
        OPEN_EXISTING, PIPE_ACCESS_INBOUND,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Console::{SetStdHandle, STD_ERROR_HANDLE, STD_OUTPUT_HANDLE};
    use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
    use windows::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeServerProcessId,
        PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
    };
    use windows::Win32::System::ProcessStatus::EmptyWorkingSet;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, GetExitCodeProcess, GetProcessId, OpenProcess, OpenProcessToken,
        WaitForSingleObject, INFINITE, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, EnumWindows, GetWindow, GetWindowThreadProcessId,
        IsWindowVisible, SetForegroundWindow, GW_OWNER,
    };

    use super::{quote_args, Relaunch, Startup, PIPE_BUFFER, POLL_INTERVAL};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// Waits for `process` to exit and returns its exit code.
    fn wait_for_process(process: HANDLE) -> u32 {
        // SAFETY: `process` is a valid process handle with SYNCHRONIZE access.
        unsafe { WaitForSingleObject(process, INFINITE) };
        let mut code = 0;
        // SAFETY: as above, with query access; `code` is a valid out-pointer.
        if let Err(e) = unsafe { GetExitCodeProcess(process, &mut code) } {
            tracing::debug!("GetExitCodeProcess: {e}");
            return 1;
        }
        code
    }

    /// Server end of a pipe an elevated copy writes its stdout and stderr to.
    #[derive(Debug)]
    pub struct OutputPipe {
        name: String,
        handle: OwnedHandle,
    }

    impl OutputPipe {
        /// Creates a pipe with a fresh name. Only one client can connect.
        pub fn create() -> anyhow::Result<Self> {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let name = format!(r"\\.\pipe\rwpi-output-{}-{nonce:x}", std::process::id());
            let wide_name = wide(&name);
            // SAFETY: `wide_name` is NUL-terminated and outlives the call. The
            // default security descriptor grants the current user access, which
            // includes its elevated token.
            let handle = unsafe {
                CreateNamedPipeW(
                    PCWSTR(wide_name.as_ptr()),
                    PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                    PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                    1,
                    0,
                    PIPE_BUFFER,
                    0,
                    None,
                )
            };
            if handle.is_invalid() {
                return Err(windows::core::Error::from_win32()).context("CreateNamedPipeW failed");
            }
            // SAFETY: a new, valid handle that nothing else owns.
            let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
            Ok(Self { name, handle })
        }

        /// The name to pass to [`super::connect_output`] in the copy.
        pub fn name(&self) -> &str {
            &self.name
        }

        /// Starts a thread that waits for the copy to connect, then copies
        /// everything it writes to `out` (normally this process's stderr) until it
        /// closes the pipe.
        pub fn relay_to(
            self,
            mut out: impl Write + Send + 'static,
        ) -> std::io::Result<OutputRelay> {
            let name = self.name.clone();
            let thread = std::thread::Builder::new()
                .name("output-relay".into())
                .spawn(move || self.relay(&mut out))?;
            Ok(OutputRelay { name, thread })
        }

        fn relay(self, out: &mut impl Write) {
            let raw = HANDLE(std::os::windows::io::AsRawHandle::as_raw_handle(
                &self.handle,
            ));
            // SAFETY: `raw` is the pipe handle owned by `self`, alive for the call.
            match unsafe { ConnectNamedPipe(raw, None) } {
                Ok(()) => {}
                // The copy connected before this call, or even wrote and exited
                // already; what it wrote is still in the pipe.
                Err(e)
                    if e.code() == ERROR_PIPE_CONNECTED.to_hresult()
                        || e.code() == ERROR_NO_DATA.to_hresult() => {}
                Err(e) => {
                    tracing::warn!("output pipe: no connection: {e}");
                    return;
                }
            }
            let mut pipe = File::from(self.handle);
            // A closed pipe reads as the end of the stream.
            if let Err(e) = std::io::copy(&mut pipe, out) {
                tracing::debug!("output relay ended: {e}");
            }
        }
    }

    /// The thread started by [`OutputPipe::relay_to`].
    #[derive(Debug)]
    pub struct OutputRelay {
        name: String,
        thread: JoinHandle<()>,
    }

    impl OutputRelay {
        /// Waits until the copy has closed the pipe, i.e. exited, and everything it
        /// wrote has been relayed.
        pub fn finish(self) {
            let _ = self.thread.join();
        }

        /// Ends the relay of a copy that exited, even if it never connected (the
        /// thread would wait for it forever).
        pub fn abandon(self) {
            let name = wide(&self.name);
            // Connecting ourselves releases the waiting thread, which then sees the
            // pipe close. Fails harmlessly if the copy connected already.
            // SAFETY: `name` is NUL-terminated and outlives the call.
            let client = unsafe {
                CreateFileW(
                    PCWSTR(name.as_ptr()),
                    GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            };
            if let Ok(client) = client {
                // SAFETY: opened above and not used afterwards.
                let _ = unsafe { CloseHandle(client) };
            }
            let _ = self.thread.join();
        }
    }

    pub fn connect_output(pipe_name: &str) -> anyhow::Result<Restarter> {
        let name = wide(pipe_name);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let pipe = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .context("cannot open the output pipe")?;
        let mut server = 0;
        // SAFETY: `pipe` is a valid pipe handle; `server` is a valid out-pointer.
        unsafe { GetNamedPipeServerProcessId(pipe, &mut server) }
            .context("cannot identify the restarting instance")?;
        // Opened now, while that instance waits for us, so the PID cannot have been
        // reused by another process.
        // SAFETY: plain open of a process by ID.
        let process = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                server,
            )
        }
        .context("cannot open the restarting instance")?;
        // The pipe stays this process's stdout and stderr until it exits, so its
        // handle is never closed. Rust's std looks the handles up on every write.
        // SAFETY: `pipe` is a valid handle that stays open.
        unsafe {
            SetStdHandle(STD_ERROR_HANDLE, pipe).context("SetStdHandle(stderr)")?;
            SetStdHandle(STD_OUTPUT_HANDLE, pipe).context("SetStdHandle(stdout)")?;
        }
        Ok(Restarter { process })
    }

    /// The instance that restarted this process elevated.
    #[derive(Debug)]
    pub struct Restarter {
        process: HANDLE,
    }

    // SAFETY: the process handle is owned by this value alone and process handles
    // may be used from any thread.
    unsafe impl Send for Restarter {}

    impl Restarter {
        /// Starts a thread that ends this process, with the same exit code, when the
        /// restarting instance ends (closed console, Ctrl+C, killed, …), as if both
        /// were one process.
        pub fn exit_with_it(self) -> std::io::Result<()> {
            std::thread::Builder::new()
                .name("restarter-watch".into())
                .spawn(move || {
                    // Moves the whole `Restarter` (which is `Send`), not just its handle.
                    let restarter = self;
                    let code = wait_for_process(restarter.process);
                    // Not logged: stdout and stderr went to that instance and are
                    // gone with it.
                    std::process::exit(code as i32);
                })
                .map(drop)
        }
    }

    impl Drop for Restarter {
        fn drop(&mut self) {
            // SAFETY: opened in `connect_output` and closed only here.
            let _ = unsafe { CloseHandle(self.process) };
        }
    }

    /// Gives back freed heap memory and removes this process's pages from RAM. For
    /// an instance that only waits from now on: whatever it touches again is paged
    /// back in.
    pub fn trim_memory() {
        // SAFETY: GetProcessHeap has no preconditions; compacting the process heap
        // is safe at any time.
        match unsafe { GetProcessHeap() } {
            Ok(heap) => {
                // SAFETY: `heap` is this process's default heap.
                unsafe { HeapCompact(heap, HEAP_FLAGS(0)) };
            }
            Err(e) => tracing::debug!("GetProcessHeap: {e}"),
        }
        // SAFETY: pseudo-handle of this process.
        if let Err(e) = unsafe { EmptyWorkingSet(GetCurrentProcess()) } {
            tracing::debug!("EmptyWorkingSet: {e}");
        }
    }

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

        /// Blocks until the process exits and returns its exit code.
        pub fn wait_for_exit(&self) -> u32 {
            wait_for_process(self.handle)
        }
    }

    impl Drop for ElevatedProcess {
        fn drop(&mut self) {
            // SAFETY: the handle was handed to us by ShellExecuteExW and is closed
            // only here.
            let _ = unsafe { CloseHandle(self.handle) };
        }
    }

    pub fn hand_foreground_to(pid: u32) {
        // SAFETY: no preconditions; a process that may not set the foreground
        // gets an error.
        if let Err(e) = unsafe { AllowSetForegroundWindow(pid) } {
            tracing::debug!("AllowSetForegroundWindow({pid}): {e}");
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
    /// `SW_HIDE`: a console program run elevated opens no console window.
    const HIDE: i32 = 0;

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

    pub fn own_privileges() -> anyhow::Result<Vec<String>> {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid
        // out-pointer.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }
            .context("OpenProcessToken")?;
        let mut len = 0;
        // SAFETY: asks only for the size.
        let _ = unsafe { GetTokenInformation(token, TokenPrivileges, None, 0, &mut len) };
        // u64 for TOKEN_PRIVILEGES' alignment.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `token` is open with TOKEN_QUERY; `buf` is writable for `len`
        // bytes.
        let queried = unsafe {
            GetTokenInformation(
                token,
                TokenPrivileges,
                Some(buf.as_mut_ptr().cast()),
                len,
                &mut len,
            )
        };
        // SAFETY: `token` was opened above and is not used after this.
        let _ = unsafe { CloseHandle(token) };
        queried.context("GetTokenInformation(TokenPrivileges)")?;
        // SAFETY: the call filled `buf` with a TOKEN_PRIVILEGES whose
        // PrivilegeCount entries follow in the buffer.
        let entries = unsafe {
            let privileges = &*buf.as_ptr().cast::<TOKEN_PRIVILEGES>();
            std::slice::from_raw_parts(
                privileges.Privileges.as_ptr(),
                privileges.PrivilegeCount as usize,
            )
        };
        let mut names = Vec::with_capacity(entries.len());
        for entry in entries {
            let mut name = [0u16; 64];
            let mut size = name.len() as u32;
            // SAFETY: `name` is writable for `size` characters.
            unsafe {
                LookupPrivilegeNameW(
                    PCWSTR::null(),
                    &entry.Luid,
                    Some(PWSTR(name.as_mut_ptr())),
                    &mut size,
                )
            }
            .context("LookupPrivilegeNameW")?;
            names.push(String::from_utf16_lossy(&name[..size as usize]));
        }
        Ok(names)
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
            .spawn(move || shell_execute_runas(&exe, &params, &dir, owner, SHOW_NORMAL))
            .context("cannot start the elevation thread")?
            .join()
            .map_err(|_| anyhow::anyhow!("the elevation thread panicked"))?
    }

    pub fn run_elevated(
        program: &std::path::Path,
        args: Vec<String>,
    ) -> anyhow::Result<Option<u32>> {
        let dir = program
            .parent()
            .context("the program has no folder")?
            .as_os_str()
            .to_owned();
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let exe = wide(program.as_os_str());
        let dir = wide(&dir);
        let params = wide(quote_args(args).as_ref());
        let owner = main_window(std::process::id()).map(|hwnd| hwnd.0 as isize);
        let launched = std::thread::Builder::new()
            .name("elevate".into())
            .spawn(move || shell_execute_runas(&exe, &params, &dir, owner, HIDE))
            .context("cannot start the elevation thread")?
            .join()
            .map_err(|_| anyhow::anyhow!("the elevation thread panicked"))??;
        Ok(match launched {
            Relaunch::Started(process) => {
                let code = process.wait_for_exit();
                bring_own_window_to_front();
                Some(code)
            }
            Relaunch::Cancelled => None,
        })
    }

    fn shell_execute_runas(
        exe: &[u16],
        params: &[u16],
        dir: &[u16],
        owner: Option<isize>,
        show: i32,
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
            nShow: show,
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

        pub fn wait_for_exit(&self) -> u32 {
            0
        }
    }

    #[derive(Debug)]
    pub struct OutputPipe;

    impl OutputPipe {
        pub fn create() -> anyhow::Result<Self> {
            anyhow::bail!("output pipes are only supported on Windows")
        }

        pub fn name(&self) -> &str {
            ""
        }

        pub fn relay_to(
            self,
            _out: impl std::io::Write + Send + 'static,
        ) -> std::io::Result<OutputRelay> {
            Ok(OutputRelay)
        }
    }

    #[derive(Debug)]
    pub struct OutputRelay;

    impl OutputRelay {
        pub fn finish(self) {}

        pub fn abandon(self) {}
    }

    #[derive(Debug)]
    pub struct Restarter;

    impl Restarter {
        pub fn exit_with_it(self) -> std::io::Result<()> {
            Ok(())
        }
    }

    pub fn connect_output(_pipe_name: &str) -> anyhow::Result<Restarter> {
        anyhow::bail!("output pipes are only supported on Windows")
    }

    pub fn trim_memory() {}

    pub fn is_elevated() -> bool {
        false
    }

    pub fn own_privileges() -> anyhow::Result<Vec<String>> {
        Ok(Vec::new())
    }

    pub fn relaunch_elevated(_args: Vec<String>) -> anyhow::Result<Relaunch> {
        anyhow::bail!("elevation is only supported on Windows")
    }

    pub fn run_elevated(
        _program: &std::path::Path,
        _args: Vec<String>,
    ) -> anyhow::Result<Option<u32>> {
        anyhow::bail!("elevation is only supported on Windows")
    }

    pub fn bring_own_window_to_front() {}

    pub fn hand_foreground_to(_pid: u32) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every token holds SeChangeNotifyPrivilege, elevated or not.
    #[cfg(windows)]
    #[test]
    fn reads_this_process_s_privileges() {
        let privileges = own_privileges().expect("privileges");
        assert!(
            privileges.iter().any(|p| p == "SeChangeNotifyPrivilege"),
            "{privileges:?}"
        );
    }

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

    #[cfg(windows)]
    mod output_pipe {
        use std::io::Write;
        use std::sync::{Arc, Mutex};

        use super::super::OutputPipe;

        /// Collects what the relay writes.
        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);

        impl Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().expect("sink lock").extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        #[test]
        fn relays_until_the_writer_closes() {
            let pipe = OutputPipe::create().expect("create pipe");
            let name = pipe.name().to_string();
            let sink = Sink::default();
            let relay = pipe.relay_to(sink.clone()).expect("start relay");
            let mut client = std::fs::OpenOptions::new()
                .write(true)
                .open(&name)
                .expect("connect");
            client.write_all(b"first\n").expect("write");
            client.write_all(b"second\n").expect("write");
            drop(client);
            relay.finish();
            assert_eq!(*sink.0.lock().expect("sink lock"), b"first\nsecond\n");
        }

        #[test]
        fn abandon_ends_a_relay_nobody_connected_to() {
            let pipe = OutputPipe::create().expect("create pipe");
            let sink = Sink::default();
            let relay = pipe.relay_to(sink.clone()).expect("start relay");
            relay.abandon();
            assert!(sink.0.lock().expect("sink lock").is_empty());
        }

        #[test]
        fn a_second_writer_is_refused() {
            let pipe = OutputPipe::create().expect("create pipe");
            let name = pipe.name().to_string();
            let relay = pipe.relay_to(Sink::default()).expect("start relay");
            let first = std::fs::OpenOptions::new().write(true).open(&name);
            let second = std::fs::OpenOptions::new().write(true).open(&name);
            assert!(first.is_ok());
            assert!(second.is_err());
            drop(first);
            relay.finish();
        }
    }
}
