//! Whether RWPI runs elevated, and restarting it elevated.
//!
//! Elevation decides how much the working-set scan can read: unelevated, only the
//! user's own processes can be opened.

/// Result of asking Windows to start an elevated copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relaunch {
    /// The elevated copy was started; the caller should exit.
    Started,
    /// The user declined the UAC prompt.
    Cancelled,
}

/// Whether the current process runs with an elevated (administrator) token.
pub fn is_elevated() -> bool {
    imp::is_elevated()
}

/// Starts this executable again, elevated, with the same arguments and working
/// directory. Shows the UAC prompt and blocks until it is answered, so call it off
/// the UI thread.
pub fn relaunch_elevated() -> anyhow::Result<Relaunch> {
    imp::relaunch_elevated()
}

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

    use anyhow::Context;
    use windows::core::{w, HRESULT, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    };

    use super::{quote_args, Relaunch};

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

    pub fn relaunch_elevated() -> anyhow::Result<Relaunch> {
        let exe = std::env::current_exe().context("cannot locate the executable")?;
        let dir = std::env::current_dir().context("cannot read the working directory")?;
        let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
        let exe = wide(exe.as_os_str());
        let dir = wide(dir.as_os_str());
        let params = wide(quote_args(std::env::args().skip(1)).as_ref());

        // ShellExecuteEx may use shell extensions and wants COM initialized on the
        // calling thread; a dedicated thread keeps that out of the caller's thread.
        std::thread::Builder::new()
            .name("elevate".into())
            .spawn(move || shell_execute_runas(&exe, &params, &dir))
            .context("cannot start the elevation thread")?
            .join()
            .map_err(|_| anyhow::anyhow!("the elevation thread panicked"))?
    }

    fn shell_execute_runas(exe: &[u16], params: &[u16], dir: &[u16]) -> anyhow::Result<Relaunch> {
        // SAFETY: called once on this fresh thread, balanced by CoUninitialize below
        // when it succeeds.
        let com =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_NOCLOSEPROCESS,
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
                // SAFETY: SEE_MASK_NOCLOSEPROCESS hands the process handle to us; it
                // is not used after this.
                let _ = unsafe { CloseHandle(info.hProcess) };
                Ok(Relaunch::Started)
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
    use super::Relaunch;

    pub fn is_elevated() -> bool {
        false
    }

    pub fn relaunch_elevated() -> anyhow::Result<Relaunch> {
        anyhow::bail!("elevation is only supported on Windows")
    }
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
