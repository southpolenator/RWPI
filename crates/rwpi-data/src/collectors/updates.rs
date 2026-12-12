//! Windows Update through its COM API (Windows Update Agent): the latest
//! installed update from its history, and the updates it knows of and has not
//! installed. Each call initializes COM on the calling thread for its own
//! duration, so call them from a thread of their own: a search blocks for
//! seconds.

use crate::model::system::InstalledUpdate;

/// The most recently installed update in Windows Update's history (local,
/// tens of milliseconds).
pub fn last_installed() -> anyhow::Result<Option<InstalledUpdate>> {
    imp::last_installed()
}

/// Titles of software updates Windows Update knows of and has not installed
/// or hidden. Searched against what its last scan found, not online, so it
/// contacts no server, but still takes seconds (measured ~10 s).
pub fn pending() -> anyhow::Result<Vec<String>> {
    imp::pending()
}

#[cfg(windows)]
mod imp {
    use windows::core::BSTR;
    use windows::Win32::Foundation::VARIANT_FALSE;
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER,
        COINIT_MULTITHREADED,
    };
    use windows::Win32::System::UpdateAgent::{
        orcSucceeded, orcSucceededWithErrors, uoInstallation, IUpdateSearcher, IUpdateSession,
        UpdateSession,
    };

    use crate::model::system::{filetime_of_ole_date, InstalledUpdate};

    /// History entries looked at for the latest installation: uninstalls and
    /// failed attempts come between installations.
    const HISTORY_ENTRIES: i32 = 50;

    /// COM for the calling thread while held.
    struct Com {
        initialized: bool,
        /// Not Send: COM is uninitialized on the thread that initialized it.
        _thread: std::marker::PhantomData<*const ()>,
    }

    impl Com {
        fn init() -> Self {
            // SAFETY: balanced by CoUninitialize in `drop` when it succeeds; a
            // thread already in another apartment keeps it (the call fails with
            // RPC_E_CHANGED_MODE) and COM works there as it is.
            let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            Self {
                initialized: result.is_ok(),
                _thread: std::marker::PhantomData,
            }
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            if self.initialized {
                // SAFETY: balances the successful CoInitializeEx in `init`, on
                // the same thread (`Com` is not Send).
                unsafe { CoUninitialize() };
            }
        }
    }

    fn searcher() -> anyhow::Result<IUpdateSearcher> {
        // SAFETY: COM is initialized on this thread by the caller's `Com`.
        let session: IUpdateSession =
            unsafe { CoCreateInstance(&UpdateSession, None, CLSCTX_INPROC_SERVER)? };
        // SAFETY: `session` is a valid interface.
        Ok(unsafe { session.CreateUpdateSearcher()? })
    }

    pub fn last_installed() -> anyhow::Result<Option<InstalledUpdate>> {
        let _com = Com::init();
        let searcher = searcher()?;
        // SAFETY: `searcher` and the interfaces it returns are valid; indices
        // are within the collection's count.
        unsafe {
            let total = searcher.GetTotalHistoryCount()?;
            if total == 0 {
                return Ok(None);
            }
            let history = searcher.QueryHistory(0, total.min(HISTORY_ENTRIES))?;
            for i in 0..history.Count()? {
                let entry = history.get_Item(i)?;
                let succeeded = matches!(
                    entry.ResultCode()?,
                    code if code == orcSucceeded || code == orcSucceededWithErrors
                );
                if entry.Operation()? != uoInstallation || !succeeded {
                    continue;
                }
                return Ok(Some(InstalledUpdate {
                    title: entry.Title()?.to_string(),
                    installed: entry.Date().ok().and_then(filetime_of_ole_date),
                }));
            }
        }
        Ok(None)
    }

    pub fn pending() -> anyhow::Result<Vec<String>> {
        let _com = Com::init();
        let searcher = searcher()?;
        // SAFETY: `searcher` and the interfaces it returns are valid; indices
        // are within the collection's count.
        unsafe {
            searcher.SetOnline(VARIANT_FALSE)?;
            let result = searcher.Search(&BSTR::from(
                "IsInstalled=0 and IsHidden=0 and Type='Software'",
            ))?;
            let updates = result.Updates()?;
            (0..updates.Count()?)
                .map(|i| Ok(updates.get_Item(i)?.Title()?.to_string()))
                .collect()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Every Windows keeps an update history; a machine never updated has
        /// none, so only the call's success is required.
        #[test]
        fn reads_the_update_history() {
            let last = last_installed().expect("the history is readable");
            if let Some(update) = last {
                assert!(!update.title.is_empty());
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::model::system::InstalledUpdate;

    pub fn last_installed() -> anyhow::Result<Option<InstalledUpdate>> {
        anyhow::bail!("not running on Windows")
    }

    pub fn pending() -> anyhow::Result<Vec<String>> {
        anyhow::bail!("not running on Windows")
    }
}
