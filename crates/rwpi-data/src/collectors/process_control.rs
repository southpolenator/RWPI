//! Process owners for the applications worker and actions by the interactive
//! user. A cached owner is a display hint only. Check the actual target handle
//! before terminating, even if the row did not show a shield.
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use super::privileged::Privileged;
use crate::model::process_map::{ProcessId, ProcessMap};

/// Facts about an instance, independent of the user running the collector.
#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct ProcessAccount {
    pub sid: Option<String>,
    pub elevated: Option<bool>,
    pub critical: bool,
}

pub(crate) fn inspect(id: ProcessId) -> ProcessAccount {
    #[cfg(windows)]
    return win::inspect(id).unwrap_or_default();
    #[cfg(not(windows))]
    {
        let _ = id;
        ProcessAccount::default()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Account {
    pub name: Option<String>,
    pub can_end_unelevated: bool,
    pub critical: bool,
}

pub type Accounts = HashMap<ProcessId, Account>;

#[derive(Default)]
pub(crate) struct AccountCache {
    accounts: Arc<Accounts>,
    generation: u64,
    names: HashMap<String, String>,
}

impl AccountCache {
    pub(crate) fn sample(
        &mut self,
        map: &ProcessMap,
        source: &mut dyn Privileged,
    ) -> Arc<Accounts> {
        // A newly connected service can read processes that previously denied access.
        let changed = self.generation != source.generation();
        let pending: Vec<_> = map
            .running()
            .filter(|id| changed || !self.accounts.contains_key(id))
            .collect();
        if pending.is_empty() && self.accounts.keys().all(|&id| map.contains(id)) {
            return self.accounts.clone();
        }
        let accounts = Arc::make_mut(&mut self.accounts);
        accounts.retain(|id, _| map.contains(*id));
        if !pending.is_empty() {
            let current = super::pipe::current_user().ok();
            let data = source.process_accounts(&pending).unwrap_or_else(|e| {
                tracing::debug!("process accounts: {e:#}");
                pending.iter().copied().map(inspect).collect()
            });
            for (id, info) in pending.into_iter().zip(data) {
                accounts.insert(id, info.for_user(current.as_deref(), &mut self.names));
            }
        }
        self.generation = source.generation();
        self.accounts.clone()
    }
}

impl ProcessAccount {
    fn for_user(self, current: Option<&str>, names: &mut HashMap<String, String>) -> Account {
        let can_end_unelevated = can_end(current, self.sid.as_deref(), self.elevated);
        let name = self.sid.map(|id| {
            names
                .entry(id.clone())
                .or_insert_with(|| {
                    #[cfg(windows)]
                    if let Some(name) = super::token::account_name(&id) {
                        return name;
                    }
                    id
                })
                .clone()
        });
        Account {
            name,
            critical: self.critical,
            can_end_unelevated,
        }
    }
}

fn can_end(current: Option<&str>, user: Option<&str>, elevated: Option<bool>) -> bool {
    current.is_some() && current == user && elevated == Some(false)
}

#[derive(Clone, Copy)]
pub enum FileAction {
    OpenLocation,
    Properties,
}

impl FileAction {
    /// Shell extensions need an STA, and the properties dialog can stay open
    /// until dismissed. Call from a background task.
    pub fn run(self, path: String) -> io::Result<()> {
        #[cfg(windows)]
        return std::thread::Builder::new()
            .name("file-action".into())
            .spawn(move || win::file_action(self, &path))?
            .join()
            .map_err(|_| io::Error::other("file action thread panicked"))?;
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// The UI and the elevated helper both exclude themselves and system pseudo-processes.
pub fn eligible(id: ProcessId) -> bool {
    id.pid > 4 && id.pid != std::process::id() && id.create_time != 0
}

#[derive(Debug)]
pub struct TerminationError {
    pub pid: u32,
    pub operation: &'static str,
    pub error: io::Error,
}

impl std::fmt::Display for TerminationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PID {} ({}): {}", self.pid, self.operation, self.error)
    }
}

impl std::error::Error for TerminationError {}

fn failure(pid: u32, operation: &'static str, error: impl Into<io::Error>) -> TerminationError {
    TerminationError {
        pid,
        operation,
        error: error.into(),
    }
}

/// Preflight the entire set before requesting termination. Processes that have
/// already gone away need no action. Never follow a reused PID.
pub fn terminate(ids: &[ProcessId]) -> Result<(), TerminationError> {
    if ids.is_empty() {
        return Err(failure(0, "End task", io::ErrorKind::InvalidInput));
    }
    if let Some(id) = ids.iter().find(|&&id| !eligible(id)) {
        return Err(failure(id.pid, "End task", io::ErrorKind::InvalidInput));
    }
    #[cfg(windows)]
    return win::terminate(ids);
    #[cfg(not(windows))]
    Err(failure(ids[0].pid, "End task", io::ErrorKind::Unsupported))
}

#[cfg(windows)]
pub(crate) use win::open as open_instance;

#[cfg(windows)]
mod win {
    use super::*;
    use crate::collectors::{elevation, pipe, token};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::core::BOOL;
    use windows::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_INVALID_PARAMETER, FILETIME, HANDLE, WAIT_OBJECT_0,
    };
    use windows::Win32::Security::{
        ImpersonateSelf, RevertToSelf, SecurityImpersonation, TOKEN_ADJUST_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
        COINIT_DISABLE_OLE1DDE,
    };
    use windows::Win32::System::Threading::{
        GetCurrentThread, GetProcessTimes, IsProcessCritical, OpenProcess, OpenProcessToken,
        OpenThreadToken, TerminateProcess, WaitForSingleObject, PROCESS_ACCESS_RIGHTS,
        PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };

    pub(super) fn file_action(action: FileAction, path: &str) -> io::Result<()> {
        use windows::core::{HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::{
            SHObjectProperties, SHOpenFolderAndSelectItems, SHParseDisplayName, SHOP_FILEPATH,
        };

        let file = std::path::Path::new(path);
        if !file.is_absolute() || !file.metadata()?.is_file() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = HSTRING::from(path);
        // SAFETY: this fresh thread balances a successful initialization below.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE).ok()? };
        // SAFETY: the NUL-terminated path lives through both calls. The absolute
        // item list from the shell is freed once, after the selection request.
        let result = unsafe {
            match action {
                FileAction::OpenLocation => {
                    let mut item = std::ptr::null_mut();
                    SHParseDisplayName(&path, None, &mut item, 0, None).and_then(|()| {
                        // With no child array the item itself is selected in its parent.
                        let result = SHOpenFolderAndSelectItems(item, None, 0);
                        CoTaskMemFree(Some(item.cast()));
                        result
                    })
                }
                FileAction::Properties => {
                    SHObjectProperties(None, SHOP_FILEPATH, &path, PCWSTR::null()).ok()
                }
            }
        };
        // SAFETY: balances CoInitializeEx on this thread, including on shell errors.
        unsafe { CoUninitialize() };
        result.map_err(Into::into)
    }

    fn raw(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    fn open_handle(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> io::Result<Option<OwnedHandle>> {
        // SAFETY: OpenProcess takes only values and returns an owned handle on success.
        let handle = match unsafe { OpenProcess(access, false, pid) } {
            Ok(handle) => handle,
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(None),
            Err(e) if e.code() == ERROR_ACCESS_DENIED.to_hresult() => {
                return Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED.0 as i32));
            }
            Err(_) => return Err(io::Error::last_os_error()),
        };
        // SAFETY: OpenProcess transferred ownership above.
        Ok(Some(unsafe { OwnedHandle::from_raw_handle(handle.0) }))
    }

    pub(super) fn retry_open(
        pid: u32,
        access: PROCESS_ACCESS_RIGHTS,
    ) -> io::Result<Option<OwnedHandle>> {
        // A fresh thread has no prior impersonation to overwrite. Its token
        // disappears even if the thread unwinds or cannot revert.
        std::thread::Builder::new()
            .name("end-task".into())
            .spawn(move || {
                // SAFETY: impersonate only our own process on this fresh thread.
                unsafe { ImpersonateSelf(SecurityImpersonation) }?;
                let mut handle = HANDLE::default();
                // SAFETY: a current-thread pseudo-handle and writable out-pointer.
                unsafe {
                    OpenThreadToken(
                        GetCurrentThread(),
                        TOKEN_ADJUST_PRIVILEGES,
                        true,
                        &mut handle,
                    )
                }?;
                // SAFETY: OpenThreadToken transferred ownership above.
                let token = unsafe { OwnedHandle::from_raw_handle(handle.0) };
                let result = if token::enable_debug_privilege(token) {
                    open_handle(pid, access)
                } else {
                    Err(io::Error::from_raw_os_error(ERROR_ACCESS_DENIED.0 as i32))
                };
                // SAFETY: this thread impersonated itself above and exits here.
                unsafe { RevertToSelf() }?;
                result
            })?
            .join()
            .map_err(|_| io::Error::other("end task thread panicked"))?
    }

    pub(crate) fn open(
        id: ProcessId,
        access: PROCESS_ACCESS_RIGHTS,
        admin_retry: bool,
    ) -> Result<Option<OwnedHandle>, TerminationError> {
        let opened = open_handle(id.pid, access);
        let opened = match opened {
            Err(e) if admin_retry && e.kind() == io::ErrorKind::PermissionDenied => {
                retry_open(id.pid, access)
            }
            other => other,
        };
        let Some(handle) = opened.map_err(|e| failure(id.pid, "OpenProcess", e))? else {
            return Ok(None);
        };
        let (mut start, mut exit, mut kernel, mut user) = Default::default();
        // SAFETY: the handle is open for queries and all four FILETIMEs are writable.
        unsafe { GetProcessTimes(raw(&handle), &mut start, &mut exit, &mut kernel, &mut user) }
            .map_err(|_| failure(id.pid, "GetProcessTimes", io::Error::last_os_error()))?;
        Ok((ticks(start) == id.create_time && ticks(exit) == 0).then_some(handle))
    }

    fn ticks(time: FILETIME) -> u64 {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    }

    fn critical(process: &OwnedHandle) -> io::Result<bool> {
        let mut value = BOOL::default();
        // SAFETY: a live query handle and a writable BOOL.
        unsafe { IsProcessCritical(raw(process), &mut value) }
            .map_err(|_| io::Error::last_os_error())?;
        Ok(value.as_bool())
    }

    fn token(process: &OwnedHandle) -> io::Result<OwnedHandle> {
        let mut handle = HANDLE::default();
        // SAFETY: process is open for queries and handle is a writable out-pointer.
        unsafe { OpenProcessToken(raw(process), TOKEN_QUERY, &mut handle) }
            .map_err(|_| io::Error::last_os_error())?;
        // SAFETY: the successful call returned an owned token.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle.0) })
    }

    pub(super) fn inspect(id: ProcessId) -> Option<ProcessAccount> {
        let process = open(id, PROCESS_QUERY_LIMITED_INFORMATION, false).ok()??;
        let token = token(&process).ok();
        Some(ProcessAccount {
            critical: critical(&process).unwrap_or(false),
            sid: token.as_ref().and_then(|t| token::token_user(t).ok()),
            elevated: token.as_ref().and_then(|t| token::token_elevated(t).ok()),
        })
    }

    pub(super) fn terminate(ids: &[ProcessId]) -> Result<(), TerminationError> {
        let admin = elevation::is_elevated();
        let current = pipe::current_user().ok();
        let mut handles = Vec::new();
        for &id in ids {
            let Some(process) = open(
                id,
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE,
                admin,
            )?
            else {
                continue;
            };
            if critical(&process).map_err(|e| failure(id.pid, "IsProcessCritical", e))? {
                return Err(failure(
                    id.pid,
                    "IsProcessCritical",
                    io::ErrorKind::PermissionDenied,
                ));
            }
            if !admin {
                let token = token(&process).map_err(|e| failure(id.pid, "OpenProcessToken", e))?;
                if !can_end(
                    current.as_deref(),
                    token::token_user(&token).ok().as_deref(),
                    token::token_elevated(&token).ok(),
                ) {
                    return Err(failure(
                        id.pid,
                        "GetTokenInformation",
                        io::ErrorKind::PermissionDenied,
                    ));
                }
            }
            handles.push((id.pid, process));
        }
        let mut result = Ok(());
        for &(pid, ref handle) in &handles {
            // SAFETY: this exact process handle passed preflight with PROCESS_TERMINATE.
            if unsafe { TerminateProcess(raw(handle), 1) }.is_err() {
                let error = io::Error::last_os_error();
                // A sibling may have shut down along with its parent.
                // SAFETY: handle was opened with PROCESS_SYNCHRONIZE.
                if unsafe { WaitForSingleObject(raw(handle), 0) } != WAIT_OBJECT_0 {
                    result = Err(failure(pid, "TerminateProcess", error));
                }
            }
        }
        // Termination is asynchronous. Give the group a single bounded wait
        // before the UI refreshes, especially on a manual schedule.
        let start = std::time::Instant::now();
        for (_, handle) in handles {
            let remaining = 1000u128.saturating_sub(start.elapsed().as_millis());
            if remaining == 0 {
                break;
            }
            // SAFETY: handle was opened with PROCESS_SYNCHRONIZE.
            unsafe { WaitForSingleObject(raw(&handle), remaining as u32) };
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_known_matching_sid_and_non_elevated_token_qualify() {
        for current in [Some("one"), None] {
            for user in [Some("one"), Some("two"), None] {
                for elevated in [Some(true), Some(false), None] {
                    assert_eq!(
                        can_end(current, user, elevated),
                        (current, user, elevated) == (Some("one"), Some("one"), Some(false))
                    );
                }
            }
        }
    }

    #[test]
    fn the_interactive_user_determines_access_even_when_a_service_reads_the_token() {
        let mut names = HashMap::from([("S-1-5-18".to_owned(), "SYSTEM".to_owned())]);
        let info = ProcessAccount {
            sid: Some("S-1-5-18".to_owned()),
            elevated: Some(false),
            critical: false,
        };
        let account = info.for_user(Some("S-1-5-21-1"), &mut names);
        assert_eq!(account.name.as_deref(), Some("SYSTEM"));
        assert!(!account.can_end_unelevated);
        let unknown = ProcessAccount::default().for_user(Some("S-1-5-21-1"), &mut names);
        assert!(unknown.name.is_none());
        assert!(!unknown.can_end_unelevated);
    }

    #[test]
    fn reject_system_self_and_unknown_creation_times() {
        for pid in [0, 4, std::process::id()] {
            assert!(!eligible(ProcessId {
                pid,
                create_time: 1
            }));
        }
        assert!(!eligible(ProcessId {
            pid: 1234,
            create_time: 0
        }));
    }

    #[cfg(windows)]
    #[test]
    fn file_actions_reject_relative_names_and_missing_files() {
        let missing = std::env::current_exe()
            .expect("test executable")
            .join("missing.exe");
        for action in [FileAction::OpenLocation, FileAction::Properties] {
            assert_eq!(
                action.run("helper.exe".into()).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            assert!(action.run(missing.to_string_lossy().into_owned()).is_err());
        }
    }

    #[cfg(windows)]
    fn reader() -> (std::process::Child, ProcessId) {
        use crate::collectors::process::ProcessLister;
        use std::process::{Command, Stdio};

        // The child waits on our pipe and exits at EOF even if an assertion fails.
        let child = Command::new("more.com")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .expect("start reader");
        let entry = ProcessLister::default()
            .entries()
            .expect("process list")
            .into_iter()
            .find(|p| p.memory.pid == child.id())
            .expect("child");
        let id = ProcessId {
            pid: child.id(),
            create_time: entry.create_time,
        };
        (child, id)
    }

    #[cfg(windows)]
    #[test]
    fn restricted_child_requires_debug_privilege_and_group_preflight() {
        use crate::collectors::elevation;
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Security::Authorization::{SetSecurityInfo, SE_KERNEL_OBJECT};
        use windows::Win32::Security::{
            InitializeAcl, ACL, ACL_REVISION, DACL_SECURITY_INFORMATION,
        };
        use windows::Win32::System::Threading::PROCESS_TERMINATE;

        let (mut first, first_id) = reader();
        let (mut restricted, id) = reader();
        let mut acl = ACL::default();
        // SAFETY: the empty ACL fits in its header. The child handle is live
        // and keeps its original rights even after the new DACL is installed.
        unsafe {
            InitializeAcl(&mut acl, size_of::<ACL>() as u32, ACL_REVISION).expect("empty ACL");
            SetSecurityInfo(
                HANDLE(restricted.as_raw_handle()),
                SE_KERNEL_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&acl),
                None,
            )
            .ok()
            .expect("restrict only the test child");
        }
        let has_debug = elevation::own_privileges()
            .expect("privileges")
            .iter()
            .any(|p| p == "SeDebugPrivilege");
        let retry = win::retry_open(id.pid, PROCESS_TERMINATE);
        if has_debug {
            assert!(retry.expect("privileged open").is_some());
        } else {
            assert_eq!(retry.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
        let result = terminate(&[first_id, id]);
        if elevation::is_elevated() && has_debug {
            result.expect("end both children");
            assert_eq!(first.wait().unwrap().code(), Some(1));
            assert_eq!(restricted.wait().unwrap().code(), Some(1));
        } else {
            let err = result.unwrap_err();
            assert_eq!((err.pid, err.operation), (id.pid, "OpenProcess"));
            assert_eq!(err.error.kind(), io::ErrorKind::PermissionDenied);
            assert!(first.try_wait().unwrap().is_none());
            assert!(restricted.try_wait().unwrap().is_none());
        }
    }

    #[cfg(windows)]
    #[test]
    fn verifies_child_instance_before_ending_it() {
        use crate::collectors::{elevation, pipe};
        let (mut child, id) = reader();
        let current = pipe::current_user().expect("current user");
        let account = inspect(id).for_user(Some(&current), &mut HashMap::new());
        assert!(account.name.is_some());
        assert_eq!(account.can_end_unelevated, !elevation::is_elevated());
        assert!(!account.critical);
        terminate(&[ProcessId {
            create_time: id.create_time + 1,
            ..id
        }])
        .expect("skip stale id");
        assert!(child.try_wait().expect("still running").is_none());
        terminate(&[id]).expect("end child");
        assert_eq!(child.wait().expect("exit status").code(), Some(1));
    }
}
