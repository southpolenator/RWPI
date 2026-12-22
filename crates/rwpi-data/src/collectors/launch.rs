//! Reuse a responsive RWPI window on this user's desktop before starting GPUI.

/// Localized choices for a different running version.
pub struct Prompt {
    pub heading: String,
    pub focus: String,
    pub alongside: String,
    pub replace: String,
    pub rtl: bool,
}

#[cfg(windows)]
pub use win::{start, Launch};

#[cfg(not(windows))]
pub struct Launch;

#[cfg(not(windows))]
pub fn start(_title: &str, _version: &str, _prompt: impl FnOnce(&str) -> Prompt) -> Option<Launch> {
    Some(Launch)
}

/// Take the first responsive match. Only offer another version if there is
/// no matching one, even when the other version is in front.
#[cfg(any(windows, test))]
fn preferred<T>(windows: impl Iterator<Item = (T, String)>, version: &str) -> Option<(T, String)> {
    let mut other = None;
    for candidate in windows {
        if candidate.1 == version {
            return Some(candidate);
        }
        other.get_or_insert(candidate);
    }
    other
}

#[cfg(windows)]
mod win {
    use super::{preferred, Prompt};
    use crate::collectors::{identity, pipe, token};
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows::core::{w, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, HANDLE, HWND, LPARAM, WAIT_ABANDONED, WAIT_OBJECT_0, WPARAM,
    };
    use windows::Win32::Security::TOKEN_QUERY;
    use windows::Win32::System::Threading::{
        CreateMutexW, OpenProcess, OpenProcessToken, QueryFullProcessImageNameW, ReleaseMutex,
        WaitForSingleObject, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::Controls::{
        TaskDialogIndirect, TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION,
        TDF_RTL_LAYOUT, TDF_USE_COMMAND_LINKS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, SendMessageTimeoutW,
        SetForegroundWindow, ShowWindowAsync, SMTO_ABORTIFHUNG, SMTO_BLOCK, SMTO_ERRORONEXIT,
        SW_RESTORE, WM_CLOSE, WM_NULL,
    };

    /// Held by the launching thread until the first window opens. A second
    /// shortcut during startup should find that window, even on a cold start.
    pub struct Launch(Option<HANDLE>);

    impl Launch {
        fn acquire(user: &str) -> Self {
            let name = HSTRING::from(format!(r"Local\RWPI.Launch.{user}"));
            // SAFETY: default security, NUL-terminated name, no initial ownership.
            let Ok(handle) = (unsafe { CreateMutexW(None, false, &name) }) else {
                return Self(None);
            };
            // SAFETY: a live mutex handle. A stalled startup must not lock
            // the user out of Task Manager.
            match unsafe { WaitForSingleObject(handle, 3000) } {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Self(Some(handle)),
                _ => {
                    // SAFETY: no ownership acquired and no other use of this handle.
                    let _ = unsafe { CloseHandle(handle) };
                    Self(None)
                }
            }
        }
    }

    impl Drop for Launch {
        fn drop(&mut self) {
            if let Some(handle) = self.0 {
                // SAFETY: this thread acquired the mutex in acquire, and this
                // non-Send guard owns the handle until here.
                unsafe {
                    let _ = ReleaseMutex(handle);
                    let _ = CloseHandle(handle);
                }
            }
        }
    }

    /// None means the launch was handled without opening another window.
    pub fn start(
        title: &str,
        version: &str,
        prompt: impl FnOnce(&str) -> Prompt,
    ) -> Option<Launch> {
        let Ok(user) = pipe::current_user() else {
            return Some(Launch(None));
        };
        let launch = Launch::acquire(&user);
        let caption = HSTRING::from(title);
        let mut previous = None;
        let windows = std::iter::from_fn(|| {
            // SAFETY: GPUI class and caption are NUL-terminated. The previous
            // top-level window, if any, came from this same enumeration.
            previous = unsafe { FindWindowExW(None, previous, w!("Zed::Window"), &caption) }.ok();
            previous
        })
        .filter_map(|hwnd| {
            // SAFETY: plain visibility query on a top-level window.
            if !unsafe { IsWindowVisible(hwnd).as_bool() } || !responds(hwnd) {
                return None;
            }
            let pid = owner(hwnd)?;
            Some(((hwnd, pid), app_version(pid, &user, title)?))
        });
        let Some(((hwnd, pid), running)) = preferred(windows, version) else {
            return Some(launch);
        };
        if running != version {
            let choice = ask(&caption, prompt(&running));
            // The user may have closed or replaced the window during the prompt.
            if choice == Choice::Cancel {
                return None;
            }
            if choice == Choice::Alongside || owner(hwnd) != Some(pid) || !responds(hwnd) {
                return Some(launch);
            }
            if choice == Choice::Replace {
                // SAFETY: WM_CLOSE carries no pointers. Request a normal close
                // so the old window saves its state. Never force termination.
                unsafe {
                    SendMessageTimeoutW(
                        hwnd,
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                        SMTO_ABORTIFHUNG | SMTO_BLOCK,
                        1500,
                        None,
                    );
                }
                return Some(launch);
            }
        }
        // SAFETY: restore asynchronously in case the UI stopped pumping messages
        // after the probe. Windows may deny foreground permission even for a
        // healthy window, which is no reason to start another copy.
        unsafe {
            if IsIconic(hwnd).as_bool() {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
            }
            let _ = SetForegroundWindow(hwnd);
        }
        None
    }

    fn owner(hwnd: HWND) -> Option<u32> {
        let mut pid = 0;
        // SAFETY: pid is a valid out-pointer. A stale handle leaves it zero.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        (pid != 0).then_some(pid)
    }

    // Read the executable's resources so the separate Task Manager copy and
    // versions predating window reuse also participate.
    fn app_version(pid: u32, user: &str, title: &str) -> Option<String> {
        // SAFETY: query-only access by PID, returning an owned handle.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
        // SAFETY: OpenProcess succeeded. Keep the process open for both queries.
        let _process = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let mut access = HANDLE::default();
        // SAFETY: a live query handle and writable token handle.
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut access) }.ok()?;
        // SAFETY: the successful call transferred ownership of the token.
        let access = unsafe { OwnedHandle::from_raw_handle(access.0) };
        if token::token_user(&access).ok()? != user {
            return None;
        }
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        // SAFETY: path is writable for len UTF-16 code units.
        unsafe {
            QueryFullProcessImageNameW(
                process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )
        }
        .ok()?;
        let path = String::from_utf16(&path[..len as usize]).ok()?;
        let [product, name, version] =
            identity::version_strings(&path, ["ProductName", "InternalName", "ProductVersion"]);
        if product? == title && name? == "rwpi" {
            version
        } else {
            None
        }
    }

    fn responds(hwnd: HWND) -> bool {
        // SAFETY: WM_NULL carries no data. Test delivery, not the message's
        // result (normally zero), and skip windows destroyed during the call.
        unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_NULL,
                WPARAM(0),
                LPARAM(0),
                SMTO_ABORTIFHUNG | SMTO_BLOCK | SMTO_ERRORONEXIT,
                1000,
                None,
            )
            .0 != 0
        }
    }

    #[cfg(test)]
    #[test]
    fn only_a_window_processing_messages_answers_the_probe() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, PeekMessageW, HWND_MESSAGE, MSG, PM_REMOVE,
        };

        // SAFETY: a message-only window of the built-in STATIC class, on this
        // thread. The class and window name are NUL-terminated.
        let window = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("STATIC"),
                w!("RWPI probe"),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }
        .unwrap();
        let probe = || {
            let handle = window.0 as isize;
            std::thread::spawn(move || responds(HWND(handle as *mut _)))
        };
        // Joining without pumping messages simulates a stuck UI.
        assert!(!probe().join().unwrap());
        let active = probe();
        while !active.is_finished() {
            // SAFETY: PeekMessage dispatches sent messages on the window's
            // own thread. The MSG buffer is writable.
            unsafe {
                let _ = PeekMessageW(&mut MSG::default(), Some(window), 0, 0, PM_REMOVE);
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(active.join().unwrap());
        // SAFETY: this thread created the window above and both probes ended.
        unsafe { DestroyWindow(window) }.unwrap();
    }

    #[derive(PartialEq)]
    enum Choice {
        Focus,
        Alongside,
        Replace,
        Cancel,
    }

    fn ask(caption: &HSTRING, prompt: Prompt) -> Choice {
        let heading = HSTRING::from(prompt.heading);
        let labels = [prompt.focus, prompt.alongside, prompt.replace].map(HSTRING::from);
        let buttons = [100, 101, 102].map(|id| TASKDIALOG_BUTTON {
            nButtonID: id,
            pszButtonText: PCWSTR(labels[(id - 100) as usize].as_ptr()),
        });
        let mut flags = TDF_ALLOW_DIALOG_CANCELLATION | TDF_USE_COMMAND_LINKS;
        if prompt.rtl {
            flags |= TDF_RTL_LAYOUT;
        }
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: flags,
            pszWindowTitle: PCWSTR(caption.as_ptr()),
            pszMainInstruction: PCWSTR(heading.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: 100,
            ..Default::default()
        };
        let mut button = 0;
        // SAFETY: strings and buttons outlive the modal call, button is writable.
        if let Err(e) = unsafe { TaskDialogIndirect(&config, Some(&mut button), None, None) } {
            tracing::warn!("cannot ask which version to open: {e}");
            return Choice::Alongside;
        }
        match button {
            100 => Choice::Focus,
            101 => Choice::Alongside,
            102 => Choice::Replace,
            _ => Choice::Cancel,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_the_first_matching_version_then_the_first_other_version() {
        let windows = [(1, "1.0".into()), (2, "2.0".into()), (3, "2.0".into())];
        assert_eq!(
            preferred(windows.clone().into_iter(), "2.0"),
            Some(windows[1].clone())
        );
        assert_eq!(
            preferred(windows.clone().into_iter(), "3.0"),
            Some(windows[0].clone())
        );
        assert_eq!(preferred::<u32>(std::iter::empty(), "2.0"), None);
    }
}
