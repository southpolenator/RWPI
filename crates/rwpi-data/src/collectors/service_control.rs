//! The RWPI service as Windows knows it: its state, installing, starting,
//! stopping and removing it (service control manager), and running this
//! process as the service.
//!
//! Installing copies the service program to `%ProgramFiles%\RWPI`, where only
//! administrators can change it (it runs as LocalSystem: from a folder the user
//! can write to, any program of the user's could replace it and run as SYSTEM),
//! registers it to start with Windows (delayed), lets the installing user start
//! and stop it, and records that user in `HKLM\SOFTWARE\RWPI` (writable by
//! administrators only) as one the service serves.

use std::path::PathBuf;

/// The service's name.
pub const SERVICE_NAME: &str = "RWPI";
/// What the Services console shows.
pub const DISPLAY_NAME: &str = "RWPI performance data";
const DESCRIPTION: &str = "Collects the per-application data that needs administrator rights \
     (memory of every process, network and disk use per process) for RWPI - Rust Windows \
     Performance Insights, so it runs without asking for them.";
/// The service program's name.
pub const PROGRAM: &str = "rwpi-service.exe";
/// `rwpi-service install`'s exit code when it is another build than the UI that
/// ran it (built from other code, `protocol::BUILD`), so nothing was installed.
pub const EXIT_OTHER_BUILD: u8 = 3;

/// The state of the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    Stopped,
    /// Starting or stopping.
    Changing,
    Running {
        pid: u32,
    },
}

/// Where the installed service program lives.
pub fn install_dir() -> PathBuf {
    let program_files =
        std::env::var_os("ProgramFiles").unwrap_or_else(|| r"C:\Program Files".into());
    PathBuf::from(program_files).join("RWPI")
}

pub use imp::{
    allowed_users, install, run_as_service, set_setting, setting, start, status, stop, uninstall,
};

#[cfg(windows)]
mod imp {
    use std::path::Path;
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        LocalFree, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, ERROR_FILE_NOT_FOUND,
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, HLOCAL, NO_ERROR,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY,
        HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
        RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::Services::{
        ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService,
        CreateServiceW, DeleteService, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
        RegisterServiceCtrlHandlerExW, SetServiceObjectSecurity, SetServiceStatus,
        StartServiceCtrlDispatcherW, StartServiceW, SC_ACTION, SC_ACTION_RESTART, SC_HANDLE,
        SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE, SC_STATUS_PROCESS_INFO,
        SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
        SERVICE_CONFIG_DELAYED_AUTO_START_INFO, SERVICE_CONFIG_DESCRIPTION,
        SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
        SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
        SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
        SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_STATUS, SERVICE_REQUIRED_PRIVILEGES_INFOW,
        SERVICE_RUNNING, SERVICE_START, SERVICE_START_PENDING, SERVICE_STATUS,
        SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED,
        SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
    };

    use super::{install_dir, Status, DESCRIPTION, DISPLAY_NAME, PROGRAM, SERVICE_NAME};

    /// Registry key (under HKLM) with the service's settings.
    const KEY: &str = r"SOFTWARE\RWPI";
    /// Value: the users (SIDs, `;`-separated) the service serves.
    const USERS: &str = "ServiceUsers";
    /// How long starting or stopping may take.
    const CHANGE_TIMEOUT: Duration = Duration::from_secs(15);

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// A service control manager handle, closed when dropped.
    struct Handle(SC_HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: opened by this module, closed only here.
            let _ = unsafe { CloseServiceHandle(self.0) };
        }
    }

    fn manager(access: u32) -> anyhow::Result<Handle> {
        // SAFETY: no machine or database name: the local default.
        let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
            .context("cannot open the service control manager")?;
        Ok(Handle(scm))
    }

    /// The service with `access`; `None` when it is not installed.
    fn service(access: u32) -> anyhow::Result<Option<Handle>> {
        let scm = manager(SC_MANAGER_CONNECT)?;
        let name = wide(SERVICE_NAME);
        // SAFETY: `name` is NUL-terminated and outlives the call.
        match unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), access) } {
            Ok(service) => Ok(Some(Handle(service))),
            Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
            Err(e) => Err(e).context("cannot open the RWPI service"),
        }
    }

    fn query(service: &Handle) -> anyhow::Result<SERVICE_STATUS_PROCESS> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0;
        // SAFETY: the buffer is a SERVICE_STATUS_PROCESS, the size the info level
        // asks for; `needed` is a valid out-pointer.
        unsafe {
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                Some(std::slice::from_raw_parts_mut(
                    (&raw mut status).cast::<u8>(),
                    size_of::<SERVICE_STATUS_PROCESS>(),
                )),
                &mut needed,
            )
        }
        .context("cannot query the RWPI service")?;
        Ok(status)
    }

    fn to_status(status: &SERVICE_STATUS_PROCESS) -> Status {
        match status.dwCurrentState {
            SERVICE_RUNNING => Status::Running {
                pid: status.dwProcessId,
            },
            SERVICE_STOPPED => Status::Stopped,
            _ => Status::Changing,
        }
    }

    /// The service's state; needs no administrator rights.
    pub fn status() -> anyhow::Result<Status> {
        match service(SERVICE_QUERY_STATUS)? {
            None => Ok(Status::NotInstalled),
            Some(service) => Ok(to_status(&query(&service)?)),
        }
    }

    /// Waits until the service is in a settled state that is `done`.
    fn wait_until(service: &Handle, done: impl Fn(Status) -> bool) -> anyhow::Result<Status> {
        let deadline = Instant::now() + CHANGE_TIMEOUT;
        loop {
            let status = to_status(&query(service)?);
            if status != Status::Changing && done(status) {
                return Ok(status);
            }
            if Instant::now() > deadline {
                bail!("the RWPI service did not finish starting or stopping");
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Starts the service and waits until it runs; returns its process ID.
    /// The installing user may do this without administrator rights.
    pub fn start() -> anyhow::Result<u32> {
        let service = service(SERVICE_START | SERVICE_QUERY_STATUS)?
            .context("the RWPI service is not installed")?;
        if let Status::Running { pid } = to_status(&query(&service)?) {
            return Ok(pid);
        }
        // SAFETY: a valid service handle; no arguments.
        unsafe { StartServiceW(service.0, None) }.context("cannot start the RWPI service")?;
        match wait_until(&service, |s| s != Status::Stopped)? {
            Status::Running { pid } => Ok(pid),
            other => bail!("the RWPI service did not start ({other:?})"),
        }
    }

    /// Stops the service and waits until it has.
    pub fn stop() -> anyhow::Result<()> {
        let Some(service) = service(SERVICE_STOP | SERVICE_QUERY_STATUS)? else {
            return Ok(());
        };
        stop_service(&service)
    }

    fn stop_service(service: &Handle) -> anyhow::Result<()> {
        let mut status = SERVICE_STATUS::default();
        // SAFETY: a valid service handle; `status` is a valid out-pointer.
        match unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => return Ok(()),
            Err(e) => return Err(e).context("cannot stop the RWPI service"),
        }
        wait_until(service, |s| s == Status::Stopped).map(drop)
    }

    /// Installs (or updates) the service from `program` (this build's
    /// `rwpi-service.exe`) to serve `user` (a SID string), and starts it.
    /// Needs administrator rights.
    pub fn install(program: &Path, user: &str) -> anyhow::Result<()> {
        let scm = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
        let name = wide(SERVICE_NAME);
        // An installed service runs the program to be replaced: stop it first.
        // SAFETY: `name` is NUL-terminated and outlives the call.
        let existing =
            match unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), SERVICE_ALL_ACCESS) } {
                Ok(service) => Some(Handle(service)),
                Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => None,
                Err(e) => return Err(e).context("cannot open the RWPI service"),
            };
        if let Some(service) = &existing {
            stop_service(service)?;
        }

        let dir = install_dir();
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let target = dir.join(PROGRAM);
        let same = std::fs::canonicalize(program).ok() == std::fs::canonicalize(&target).ok();
        if !same {
            std::fs::copy(program, &target).with_context(|| {
                format!("cannot copy {} to {}", program.display(), target.display())
            })?;
        }
        let command = wide(&format!("\"{}\" --service", target.display()));
        let display = wide(DISPLAY_NAME);

        let service = match existing {
            Some(service) => {
                // SAFETY: a valid handle; the strings are NUL-terminated and
                // outlive the call; null pointers leave those settings alone.
                unsafe {
                    ChangeServiceConfigW(
                        service.0,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(command.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR(display.as_ptr()),
                    )
                }
                .context("cannot update the RWPI service")?;
                service
            }
            None => {
                // SAFETY: as above; no account name: LocalSystem.
                let service = unsafe {
                    CreateServiceW(
                        scm.0,
                        PCWSTR(name.as_ptr()),
                        PCWSTR(display.as_ptr()),
                        SERVICE_ALL_ACCESS,
                        SERVICE_WIN32_OWN_PROCESS,
                        SERVICE_AUTO_START,
                        SERVICE_ERROR_NORMAL,
                        PCWSTR(command.as_ptr()),
                        PCWSTR::null(),
                        None,
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                    )
                }
                .context("cannot create the RWPI service")?;
                Handle(service)
            }
        };
        configure(&service)?;
        let mut users = read_users().unwrap_or_default();
        if !users.iter().any(|u| u == user) {
            users.push(user.to_string());
        }
        allow(&service, &users)?;
        record_users(&users)?;
        // SAFETY: a valid service handle; no arguments.
        unsafe { StartServiceW(service.0, None) }.context("cannot start the RWPI service")?;
        match wait_until(&service, |s| s != Status::Stopped)? {
            Status::Running { .. } => Ok(()),
            other => bail!("the RWPI service did not start ({other:?})"),
        }
    }

    /// Description, delayed start and restart on failure.
    fn configure(service: &Handle) -> anyhow::Result<()> {
        let mut description = wide(DESCRIPTION);
        let info = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(description.as_mut_ptr()),
        };
        // SAFETY: a valid handle; `info` and the string it points to outlive the
        // call.
        unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&raw const info).cast()),
            )
        }
        .context("cannot describe the RWPI service")?;
        // Started after the services Windows needs at boot.
        let delayed = SERVICE_DELAYED_AUTO_START_INFO {
            fDelayedAutostart: true.into(),
        };
        // SAFETY: as above.
        unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
                Some((&raw const delayed).cast()),
            )
        }
        .context("cannot delay the RWPI service's start")?;
        let mut actions = [
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 5000,
            },
            SC_ACTION {
                Type: SC_ACTION_RESTART,
                Delay: 60_000,
            },
        ];
        let failure = SERVICE_FAILURE_ACTIONSW {
            dwResetPeriod: 24 * 3600,
            lpRebootMsg: PWSTR::null(),
            lpCommand: PWSTR::null(),
            cActions: actions.len() as u32,
            lpsaActions: actions.as_mut_ptr(),
        };
        // SAFETY: as above; `actions` outlives the call.
        unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_FAILURE_ACTIONS,
                Some((&raw const failure).cast()),
            )
        }
        .context("cannot set the RWPI service's failure actions")?;
        // Windows removes every other privilege from the service's token.
        let mut privileges: Vec<u16> = REQUIRED_PRIVILEGES
            .iter()
            .flat_map(|p| p.encode_utf16().chain([0]))
            .chain([0])
            .collect();
        let required = SERVICE_REQUIRED_PRIVILEGES_INFOW {
            pmszRequiredPrivileges: PWSTR(privileges.as_mut_ptr()),
        };
        // SAFETY: as above; `privileges`, a double-NUL-terminated list,
        // outlives the call.
        unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO,
                Some((&raw const required).cast()),
            )
        }
        .context("cannot limit the RWPI service's privileges")?;
        Ok(())
    }

    /// The privileges the service keeps of LocalSystem's (`configure`):
    /// - `SeDebugPrivilege`: opening every process (scans, command lines,
    ///   threads, exits) and the kernel's addresses (drivers, threads);
    /// - `SeProfileSingleProcessPrivilege`: the physical page database
    ///   (`SystemSuperfetchInformation`);
    /// - `SeChangeNotifyPrivilege`: Windows requires it in every list.
    ///
    /// Trace sessions need membership of Administrators, which LocalSystem's
    /// token keeps, not a privilege; client identity is read at
    /// identification level, which needs no `SeImpersonatePrivilege`.
    const REQUIRED_PRIVILEGES: &[&str] = &[
        "SeDebugPrivilege",
        "SeProfileSingleProcessPrivilege",
        "SeChangeNotifyPrivilege",
    ];

    /// The service's permissions: every recorded user may start, stop and
    /// query it; the rest is Windows' default for services (SYSTEM and
    /// administrators manage it, interactive and service users may query it).
    /// All users, not the latest installer only: an unelevated
    /// administrator's token has Administrators as deny-only, so a user left
    /// out could no longer start or stop it from the UI.
    pub(crate) fn service_sddl(users: &[String]) -> anyhow::Result<String> {
        let mut sddl = String::from(
            "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)(A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)\
             (A;;CCLCSWLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)",
        );
        for user in users {
            anyhow::ensure!(
                user.starts_with("S-1-")
                    && user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
                "not a SID: {user}"
            );
            sddl.push_str(&format!("(A;;CCLCSWRPWPLORC;;;{user})"));
        }
        Ok(sddl)
    }

    fn allow(service: &Handle, users: &[String]) -> anyhow::Result<()> {
        let sddl = wide(&service_sddl(users)?);
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is NUL-terminated; `descriptor` receives a LocalAlloc'ed
        // descriptor, freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut descriptor,
                None,
            )
        }
        .context("invalid service security descriptor")?;
        // SAFETY: a valid handle and descriptor.
        let set =
            unsafe { SetServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, descriptor) };
        // SAFETY: allocated by the conversion above, not used after this.
        unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        set.context("cannot set the RWPI service's permissions")
    }

    /// Stops and removes the service, its program and its settings. Needs
    /// administrator rights.
    pub fn uninstall() -> anyhow::Result<()> {
        if let Some(service) = service(SERVICE_ALL_ACCESS)? {
            stop_service(&service)?;
            // SAFETY: a valid service handle opened with DELETE (in ALL_ACCESS).
            unsafe { DeleteService(service.0) }.context("cannot remove the RWPI service")?;
        }
        let dir = install_dir();
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(|| format!("cannot remove {}", dir.display())),
        }
        let key = wide(KEY);
        // SAFETY: `key` is NUL-terminated and outlives the call.
        let deleted = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr())) };
        if deleted != NO_ERROR && deleted != ERROR_FILE_NOT_FOUND {
            bail!("cannot remove the RWPI service's settings ({deleted:?})");
        }
        Ok(())
    }

    /// The users (SID strings) the service serves, as installs recorded them.
    pub fn allowed_users() -> Vec<String> {
        read_users().unwrap_or_default()
    }

    fn read_users() -> Option<Vec<String>> {
        let (key, value) = (wide(KEY), wide(USERS));
        let mut buf = vec![0u16; 4096];
        let mut bytes = (buf.len() * 2) as u32;
        // SAFETY: the names are NUL-terminated; `buf` is writable for `bytes`.
        let read = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if read != NO_ERROR {
            return None;
        }
        let len = (bytes as usize / 2).saturating_sub(1).min(buf.len());
        let text = String::from_utf16_lossy(&buf[..len]);
        Some(
            text.split(';')
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
        )
    }

    /// One of the service's own settings (a DWORD under its key), `None`
    /// while never set.
    pub fn setting(name: &str) -> Option<u32> {
        let (key, value) = (wide(KEY), wide(name));
        let mut data = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        // SAFETY: the names are NUL-terminated; `data` is writable for `bytes`.
        let read = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
                RRF_RT_REG_DWORD,
                None,
                Some((&raw mut data).cast()),
                Some(&mut bytes),
            )
        };
        (read == NO_ERROR).then_some(data)
    }

    /// Records one of the service's own settings; needs administrator rights
    /// (the service has them).
    pub fn set_setting(name: &str, value: u32) -> anyhow::Result<()> {
        let key = open_key()?;
        let data = value.to_le_bytes();
        let value = wide(name);
        // SAFETY: `key` is open for writing; the name is NUL-terminated.
        let set =
            unsafe { RegSetValueExW(key.0, PCWSTR(value.as_ptr()), None, REG_DWORD, Some(&data)) };
        if set != NO_ERROR {
            bail!("cannot record the setting {name} ({set:?})");
        }
        Ok(())
    }

    /// The service's key, created if missing, closed when dropped.
    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: opened by `open_key`, closed only here.
            let _ = unsafe { RegCloseKey(self.0) };
        }
    }

    fn open_key() -> anyhow::Result<Key> {
        let name = wide(KEY);
        let mut key = HKEY::default();
        // SAFETY: `name` is NUL-terminated; `key` is a valid out-pointer.
        let created = unsafe {
            RegCreateKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(name.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            )
        };
        if created != NO_ERROR {
            bail!("cannot open HKLM\\{KEY} ({created:?})");
        }
        Ok(Key(key))
    }

    /// Records the users the service serves.
    fn record_users(users: &[String]) -> anyhow::Result<()> {
        let key = open_key()?;
        let value = wide(USERS);
        let data: Vec<u8> = wide(&users.join(";"))
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        // SAFETY: `key` is open for writing; the name is NUL-terminated and the
        // data a NUL-terminated UTF-16 string.
        let set =
            unsafe { RegSetValueExW(key.0, PCWSTR(value.as_ptr()), None, REG_SZ, Some(&data)) };
        if set != NO_ERROR {
            bail!("cannot record the RWPI service's users ({set:?})");
        }
        Ok(())
    }

    /// What runs the service: `serve` on its own thread, and `stop` when the
    /// service control manager asks the service to stop.
    struct Service {
        serve: Option<Box<dyn FnOnce() + Send>>,
        stop: Box<dyn Fn() + Send + Sync>,
        status: Option<SERVICE_STATUS_HANDLE>,
        /// Signalled by the control handler.
        stopping: bool,
    }

    // SAFETY: the status handle is an opaque value the service control manager
    // accepts from any thread.
    unsafe impl Send for Service {}

    static SERVICE: OnceLock<(Mutex<Service>, std::sync::Condvar)> = OnceLock::new();

    fn report(
        status: SERVICE_STATUS_HANDLE,
        state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
    ) {
        let accepted = if state == SERVICE_RUNNING {
            SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
        } else {
            0
        };
        let info = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: accepted,
            dwWin32ExitCode: 0,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: if state == SERVICE_RUNNING { 0 } else { 10_000 },
        };
        // SAFETY: a status handle from RegisterServiceCtrlHandlerExW and a valid
        // status.
        if let Err(e) = unsafe { SetServiceStatus(status, &info) } {
            tracing::warn!("cannot report the service's state: {e}");
        }
    }

    unsafe extern "system" fn handler(
        control: u32,
        _event_type: u32,
        _event_data: *mut core::ffi::c_void,
        _context: *mut core::ffi::c_void,
    ) -> u32 {
        let Some((service, changed)) = SERVICE.get() else {
            return NO_ERROR.0;
        };
        match control {
            SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
                let mut service = service.lock().unwrap_or_else(PoisonError::into_inner);
                if let Some(status) = service.status {
                    report(status, SERVICE_STOP_PENDING);
                }
                service.stopping = true;
                changed.notify_all();
                NO_ERROR.0
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR.0,
            _ => windows::Win32::Foundation::ERROR_CALL_NOT_IMPLEMENTED.0,
        }
    }

    unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
        let Some((service, changed)) = SERVICE.get() else {
            return;
        };
        let name = wide(SERVICE_NAME);
        // SAFETY: `name` is NUL-terminated; the handler is a valid callback and
        // needs no context.
        let status = match unsafe {
            RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None)
        } {
            Ok(status) => status,
            Err(e) => {
                tracing::error!("cannot register the service control handler: {e}");
                return;
            }
        };
        report(status, SERVICE_START_PENDING);
        let mut guard = service.lock().unwrap_or_else(PoisonError::into_inner);
        guard.status = Some(status);
        if let Some(serve) = guard.serve.take() {
            if let Err(e) = std::thread::Builder::new()
                .name("serve".into())
                .spawn(serve)
            {
                tracing::error!("cannot start serving: {e}");
                drop(guard);
                report(status, SERVICE_STOPPED);
                return;
            }
        }
        report(status, SERVICE_RUNNING);
        while !guard.stopping {
            guard = changed.wait(guard).unwrap_or_else(PoisonError::into_inner);
        }
        (guard.stop)();
        report(status, SERVICE_STOPPED);
    }

    /// Runs this process as the service, when the service control manager
    /// started it: `serve` on its own thread until the manager asks the
    /// service to stop, then `stop`. Returns `false` when the process was not
    /// started as a service (run from a console).
    pub fn run_as_service(
        serve: impl FnOnce() + Send + 'static,
        stop: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<bool> {
        let fresh = SERVICE
            .set((
                Mutex::new(Service {
                    serve: Some(Box::new(serve)),
                    stop: Box::new(stop),
                    status: None,
                    stopping: false,
                }),
                std::sync::Condvar::new(),
            ))
            .is_ok();
        anyhow::ensure!(fresh, "the service runs already");
        let mut name = wide(SERVICE_NAME);
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: PWSTR(name.as_mut_ptr()),
                lpServiceProc: Some(service_main),
            },
            SERVICE_TABLE_ENTRYW::default(),
        ];
        // SAFETY: a table ending with an empty entry; `name` outlives the call,
        // which returns once the service has stopped.
        match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
            Ok(()) => Ok(true),
            Err(e) if e.code() == ERROR_FAILED_SERVICE_CONTROLLER_CONNECT.to_hresult() => Ok(false),
            Err(e) => Err(e).context("cannot connect to the service control manager"),
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::Path;

    use super::Status;

    pub fn status() -> anyhow::Result<Status> {
        Ok(Status::NotInstalled)
    }

    pub fn start() -> anyhow::Result<u32> {
        anyhow::bail!("not supported on this platform")
    }

    pub fn stop() -> anyhow::Result<()> {
        Ok(())
    }

    pub fn install(_program: &Path, _user: &str) -> anyhow::Result<()> {
        anyhow::bail!("not supported on this platform")
    }

    pub fn uninstall() -> anyhow::Result<()> {
        Ok(())
    }

    pub fn allowed_users() -> Vec<String> {
        Vec::new()
    }

    pub fn setting(_name: &str) -> Option<u32> {
        None
    }

    pub fn set_setting(_name: &str, _value: u32) -> anyhow::Result<()> {
        anyhow::bail!("not supported on this platform")
    }

    pub fn run_as_service(
        _serve: impl FnOnce() + Send + 'static,
        _stop: impl Fn() + Send + Sync + 'static,
    ) -> anyhow::Result<bool> {
        Ok(false)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn status_is_read_without_administrator_rights() {
        // Installed or not, reading the state works for any user.
        let status = status().expect("status");
        eprintln!("RWPI service: {status:?}");
    }

    /// Every recorded user keeps Start and Stop, not only the latest one to
    /// install; anything but a SID is refused.
    #[test]
    fn every_recorded_user_may_start_and_stop_the_service() {
        let users = [
            "S-1-12-1-1-2-3-4".to_string(),
            "S-1-5-21-5-6-7-1001".to_string(),
        ];
        let sddl = imp::service_sddl(&users).expect("valid SIDs");
        for user in &users {
            assert!(
                sddl.contains(&format!("(A;;CCLCSWRPWPLORC;;;{user})")),
                "{sddl}"
            );
        }
        assert!(imp::service_sddl(&["S-1-5-21)(A;;GA;;;WD".to_string()]).is_err());
        assert!(imp::service_sddl(&["BU".to_string()]).is_err());
    }
}
