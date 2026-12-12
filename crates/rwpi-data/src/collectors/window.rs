//! The smallest size the user can give the app's main window.
//!
//! GPUI takes a minimum window size only when it creates the window, but RWPI's
//! depends on the toolbar's look and the views, which the user changes while it
//! runs. The window is therefore subclassed: after GPUI's own handling of
//! `WM_GETMINMAXINFO`, the subclass sets the minimum tracking size from the
//! latest [`set_min_client_size`].
//!
//! Its title bar is Windows' own, which GPUI draws dark or light as Windows' app
//! mode is; [`set_dark_title_bar`] makes it follow the app's theme instead.

pub use imp::{set_dark_title_bar, set_min_client_size};

#[cfg(windows)]
mod imp {
    use std::cell::Cell;

    use anyhow::Context;
    use windows::core::BOOL;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumThreadWindows, GetClassNameW, GetClientRect, GetWindowRect, IsIconic, IsZoomed,
        SetWindowPos, MINMAXINFO, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOZORDER, WM_GETMINMAXINFO,
        WM_NCDESTROY,
    };

    /// GPUI's window class on Windows (`gpui_windows`' `WINDOW_CLASS_NAME`).
    const GPUI_WINDOW_CLASS: &str = "Zed::Window";
    /// Identifies our subclass among others of the window.
    const SUBCLASS_ID: usize = 1;

    thread_local! {
        /// The subclassed window; windows and their subclasses belong to the
        /// thread that created them, GPUI's UI thread.
        static WINDOW: Cell<Option<isize>> = const { Cell::new(None) };
        /// Smallest client area, in physical pixels.
        static MIN_CLIENT: Cell<(i32, i32)> = const { Cell::new((0, 0)) };
    }

    /// Sets the smallest client area of the app's main window (GPUI's window
    /// created on this thread), in physical pixels, and enlarges the window if
    /// it is smaller (unless maximized or minimized).
    ///
    /// Call it on the UI thread, outside GPUI's handling of an event or frame:
    /// enlarging the window has Windows call GPUI's window procedure at once.
    pub fn set_min_client_size(width: u32, height: u32) -> anyhow::Result<()> {
        let min = (
            i32::try_from(width).unwrap_or(i32::MAX),
            i32::try_from(height).unwrap_or(i32::MAX),
        );
        MIN_CLIENT.set(min);
        let hwnd = match WINDOW.get() {
            Some(hwnd) => HWND(hwnd as *mut _),
            None => {
                let hwnd = gpui_window().context("the main window was not found")?;
                // SAFETY: `hwnd` is a window of this thread (found by
                // EnumThreadWindows on it), as SetWindowSubclass requires;
                // `subclass` matches SUBCLASSPROC and uses no reference data.
                unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) }
                    .ok()
                    .context("SetWindowSubclass")?;
                WINDOW.set(Some(hwnd.0 as isize));
                hwnd
            }
        };
        grow_to_minimum(hwnd, min)
    }

    /// Draws the main window's (GPUI's window created on this thread) title bar
    /// dark or light.
    ///
    /// GPUI sets it from Windows' app mode when the window opens and when that
    /// mode changes, after notifying the app: call this on the UI thread, later
    /// than that notification (from a spawned task), to have the last word.
    pub fn set_dark_title_bar(dark: bool) -> anyhow::Result<()> {
        let hwnd = match WINDOW.get() {
            Some(hwnd) => HWND(hwnd as *mut _),
            None => gpui_window().context("the main window was not found")?,
        };
        let value = BOOL::from(dark);
        // SAFETY: `hwnd` is a live window of this thread; the attribute takes a
        // BOOL, passed by pointer with its size, which outlives the call.
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const value).cast(),
                size_of::<BOOL>() as u32,
            )
        }
        .context("DwmSetWindowAttribute(DWMWA_USE_IMMERSIVE_DARK_MODE)")
    }

    /// Enlarges `hwnd` to a client area of at least `min`, keeping its position.
    fn grow_to_minimum(hwnd: HWND, min: (i32, i32)) -> anyhow::Result<()> {
        // SAFETY: plain queries on a live window of this thread.
        if unsafe { IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() } {
            return Ok(());
        }
        let Some((window, client)) = rects(hwnd) else {
            return Ok(());
        };
        let (client_w, client_h) = (client.right - client.left, client.bottom - client.top);
        if client_w >= min.0 && client_h >= min.1 {
            return Ok(());
        }
        let frame_w = (window.right - window.left) - client_w;
        let frame_h = (window.bottom - window.top) - client_h;
        // SAFETY: `hwnd` is a live window of this thread; the caller is not
        // inside GPUI's window procedure, which this call re-enters.
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                client_w.max(min.0) + frame_w,
                client_h.max(min.1) + frame_h,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .context("SetWindowPos")
    }

    /// The window's and its client area's rectangles.
    fn rects(hwnd: HWND) -> Option<(RECT, RECT)> {
        let (mut window, mut client) = (RECT::default(), RECT::default());
        // SAFETY: `hwnd` is a window handle; the rectangles are valid out-pointers.
        unsafe { GetWindowRect(hwnd, &mut window).ok()? };
        // SAFETY: as above.
        unsafe { GetClientRect(hwnd, &mut client).ok()? };
        Some((window, client))
    }

    /// GPUI's window among this thread's top-level windows.
    fn gpui_window() -> Option<HWND> {
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` is the `Option<HWND>` passed to EnumThreadWindows
            // below, which outlives the enumeration.
            let found = unsafe { &mut *(lparam.0 as *mut Option<HWND>) };
            let mut class = [0u16; 64];
            // SAFETY: `hwnd` comes from EnumThreadWindows; the buffer is writable.
            let len = unsafe { GetClassNameW(hwnd, &mut class) };
            let len = usize::try_from(len).unwrap_or(0);
            if String::from_utf16_lossy(&class[..len]) == GPUI_WINDOW_CLASS {
                *found = Some(hwnd);
                return false.into();
            }
            true.into()
        }
        let mut found: Option<HWND> = None;
        // SAFETY: the callback only uses `found`, which lives until
        // EnumThreadWindows returns. Stopping early makes it return FALSE,
        // which is expected.
        let _ = unsafe {
            EnumThreadWindows(
                GetCurrentThreadId(),
                Some(visit),
                LPARAM(&raw mut found as isize),
            )
        };
        found
    }

    /// Raises the minimum tracking size GPUI (or Windows) set to `MIN_CLIENT`
    /// plus the window's frame.
    unsafe extern "system" fn subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        // SAFETY: passes the message on unchanged to the next window procedure.
        let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
        match msg {
            // A minimized window's client area is empty: its frame is unknown.
            // SAFETY: plain query on the window being called.
            WM_GETMINMAXINFO if unsafe { !IsIconic(hwnd).as_bool() } => {
                if let Some((window, client)) = rects(hwnd) {
                    let frame_w = (window.right - window.left) - (client.right - client.left);
                    let frame_h = (window.bottom - window.top) - (client.bottom - client.top);
                    let (min_w, min_h) = MIN_CLIENT.get();
                    // SAFETY: for WM_GETMINMAXINFO, `lparam` points to a MINMAXINFO
                    // Windows owns for the duration of the call.
                    let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                    info.ptMinTrackSize.x = info.ptMinTrackSize.x.max(min_w + frame_w);
                    info.ptMinTrackSize.y = info.ptMinTrackSize.y.max(min_h + frame_h);
                }
                LRESULT(0)
            }
            WM_NCDESTROY => {
                // SAFETY: removes this subclass from the window being destroyed,
                // on its thread.
                let _ = unsafe { RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) };
                WINDOW.set(None);
                result
            }
            _ => result,
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn set_min_client_size(_width: u32, _height: u32) -> anyhow::Result<()> {
        Ok(())
    }

    pub fn set_dark_title_bar(_dark: bool) -> anyhow::Result<()> {
        Ok(())
    }
}
