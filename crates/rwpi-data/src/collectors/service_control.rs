//! The RWPI service as Windows knows it: its state, installing, starting,
//! stopping and removing it (service control manager), and running this
//! process as the service.
//!
//! Installing copies the service program to `Program Files\RWPI`, where only
//! administrators can change it (it runs as LocalSystem: from a folder the user
//! can write to, any program of the user's could replace it and run as SYSTEM),
//! registers it to start with Windows (delayed) and makes its data folder
//! (`ProgramData\RWPI`, the log), which only administrators can read or change.
//! The service serves administrators only; any interactive user may start it,
//! only administrators stop it.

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
/// The service's log, in [`data_dir`].
pub const LOG: &str = "service.log";
/// The log is started afresh when it has grown past this.
const MAX_LOG: u64 = 1 << 20;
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

/// Where the installed service program lives. From Windows' known folders,
/// not the environment: the installer runs elevated with the user's
/// environment, and `ProgramFiles` set to a folder the user can write to
/// would install a program running as SYSTEM there.
pub fn install_dir() -> PathBuf {
    imp::program_files().join("RWPI")
}

/// The service's data folder (its log), made by the installer for
/// administrators only.
pub fn data_dir() -> PathBuf {
    imp::program_data().join("RWPI")
}

pub use imp::{
    install, open_log, run_as_service, set_setting, setting, start, status, stop, uninstall,
};

/// The setting ([`setting`]) that lets the service hand other users'
/// command lines to clients that are not elevated; 1 on, absent or else off.
/// Command lines can hold passwords and tokens, and any program running as
/// an administrator, unelevated, can connect to the service. Only
/// administrators can write the service's key, so turning it on asks for
/// UAC (`rwpi-service command-lines on`).
pub const COMMAND_LINES_UNELEVATED: &str = "CommandLinesUnelevated";

/// Whether [`COMMAND_LINES_UNELEVATED`] is on.
pub fn command_lines_unelevated() -> bool {
    setting(COMMAND_LINES_UNELEVATED) == Some(1)
}

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::{Path, PathBuf};
    use std::sync::{Mutex, OnceLock, PoisonError};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context};
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::{
        LocalFree, ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, ERROR_FILE_NOT_FOUND,
        ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE, HLOCAL, NO_ERROR,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT,
    };
    use windows::Win32::Security::{
        GetSecurityDescriptorControl, IsWellKnownSid, WinBuiltinAdministratorsSid,
        WinLocalSystemSid, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES, SE_DACL_PROTECTED,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_OPEN_REPARSE_POINT,
    };
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW,
        RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
        RRF_RT_REG_DWORD,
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
    use windows::Win32::UI::Shell::{
        FOLDERID_ProgramData, FOLDERID_ProgramFiles, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
    };

    use super::{
        data_dir, install_dir, Status, DESCRIPTION, DISPLAY_NAME, LOG, MAX_LOG, PROGRAM,
        SERVICE_NAME,
    };

    /// Registry key (under HKLM) with the service's settings.
    const KEY: &str = r"SOFTWARE\RWPI";
    /// Value: the users earlier builds served besides administrators; removed
    /// when installing.
    const OLD_USERS: &str = "ServiceUsers";
    /// The data folder: SYSTEM and administrators only, inherited by the log.
    const DATA_DIR_SDDL: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";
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
    /// Any interactive user may do this without administrator rights.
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

    /// Stops the service and waits until it has. Needs administrator rights.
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
    /// `rwpi-service.exe`), makes its data folder and starts it. Needs
    /// administrator rights.
    pub fn install(program: &Path) -> anyhow::Result<()> {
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
        allow(&service)?;
        forget_old_users()?;
        secure_data_dir()?;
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

    /// The service's permissions: Windows' default for services (SYSTEM and
    /// administrators manage it, interactive and service users may query
    /// it), and interactive users may also start it, so an unelevated UI
    /// starts a stopped service without UAC (an unelevated administrator's
    /// token has Administrators as deny-only). Starting it gives nobody
    /// anything: it serves administrators only. Stopping it takes an
    /// administrator.
    pub(crate) const SERVICE_SDDL: &str = "D:(A;;CCLCSWRPWPDTLOCRRC;;;SY)\
         (A;;CCDCLCSWRPWPDTLOCRSDRCWDWO;;;BA)(A;;CCLCSWRPLOCRRC;;;IU)(A;;CCLCSWLOCRRC;;;SU)";

    fn allow(service: &Handle) -> anyhow::Result<()> {
        let sddl = wide(SERVICE_SDDL);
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

    /// Stops and removes the service, its program, its data folder and its
    /// settings. Needs administrator rights.
    pub fn uninstall() -> anyhow::Result<()> {
        if let Some(service) = service(SERVICE_ALL_ACCESS)? {
            stop_service(&service)?;
            // SAFETY: a valid service handle opened with DELETE (in ALL_ACCESS).
            unsafe { DeleteService(service.0) }.context("cannot remove the RWPI service")?;
        }
        remove(&install_dir())?;
        remove(&data_dir())?;
        let key = wide(KEY);
        // SAFETY: `key` is NUL-terminated and outlives the call.
        let deleted = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, PCWSTR(key.as_ptr())) };
        if deleted != NO_ERROR && deleted != ERROR_FILE_NOT_FOUND {
            bail!("cannot remove the RWPI service's settings ({deleted:?})");
        }
        Ok(())
    }

    /// Removes `path` if it exists: a link itself (not what it points to), a
    /// folder with everything in it (links in it removed, not followed).
    fn remove(path: &Path) -> anyhow::Result<()> {
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let attributes = meta.file_attributes();
        let removed = if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            if attributes & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
                std::fs::remove_dir(path)
            } else {
                std::fs::remove_file(path)
            }
        } else if meta.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        };
        removed.with_context(|| format!("cannot remove {}", path.display()))
    }

    /// Removes the users earlier builds recorded: the service serves
    /// administrators only.
    fn forget_old_users() -> anyhow::Result<()> {
        let (key, value) = (wide(KEY), wide(OLD_USERS));
        // SAFETY: the names are NUL-terminated and outlive the call.
        let deleted = unsafe {
            RegDeleteKeyValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(key.as_ptr()),
                PCWSTR(value.as_ptr()),
            )
        };
        if deleted != NO_ERROR && deleted != ERROR_FILE_NOT_FOUND {
            bail!("cannot remove the users earlier builds recorded ({deleted:?})");
        }
        Ok(())
    }

    /// Makes the data folder SYSTEM's and administrators' only. The service
    /// writes its log there as SYSTEM: in a folder anyone else could change
    /// (`ProgramData`'s subfolders let users add files, and a user could make
    /// the folder before RWPI is installed, as a link), a link in place of
    /// the log would have SYSTEM write, or truncate, a file of the user's
    /// choosing. A folder that is not so already is replaced, with what is in
    /// it; one made in its place meanwhile fails the install.
    fn secure_data_dir() -> anyhow::Result<()> {
        let dir = data_dir();
        if is_secure(&dir)? {
            return Ok(());
        }
        remove(&dir)?;
        let sddl = wide(DATA_DIR_SDDL);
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
        .context("invalid data folder security descriptor")?;
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor.0,
            bInheritHandle: false.into(),
        };
        let path = wide_path(&dir);
        // SAFETY: `path` is NUL-terminated; the attributes and their descriptor
        // outlive the call.
        let created = unsafe { CreateDirectoryW(PCWSTR(path.as_ptr()), Some(&attributes)) };
        // SAFETY: allocated by the conversion above, not used after this.
        unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        created.with_context(|| format!("cannot create {}", dir.display()))
    }

    /// `dir` is a folder (not a link) owned by SYSTEM or Administrators with
    /// a DACL that inherits nothing: only administrators could have made it
    /// so, and then nobody else can add anything to it. `false` when missing.
    pub(crate) fn is_secure(dir: &Path) -> anyhow::Result<bool> {
        let meta = match std::fs::symlink_metadata(dir) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", dir.display())),
        };
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Ok(false);
        }
        let path = wide_path(dir);
        let mut owner = PSID::default();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `path` is NUL-terminated; `owner` points into `descriptor`,
        // which receives a LocalAlloc'ed descriptor, freed below.
        let read = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(path.as_ptr()),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                Some(&mut owner),
                None,
                None,
                None,
                &mut descriptor,
            )
        };
        if read != NO_ERROR {
            bail!(
                "cannot read the permissions of {} ({read:?})",
                dir.display()
            );
        }
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: a valid descriptor; valid out-pointers.
        let protected =
            unsafe { GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) }
                .is_ok()
                && control & SE_DACL_PROTECTED.0 != 0;
        // SAFETY: `owner` is a valid SID inside `descriptor`, still allocated.
        let trusted = unsafe {
            IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
        };
        // SAFETY: allocated by GetNamedSecurityInfoW, not used after this.
        unsafe { LocalFree(Some(HLOCAL(descriptor.0))) };
        Ok(protected && trusted)
    }

    /// The service's log, for appending (started afresh when it has grown
    /// past `MAX_LOG`), in the data folder only if that is administrators'
    /// only ([`is_secure`]); a link in its place is opened, not followed.
    pub fn open_log() -> anyhow::Result<std::fs::File> {
        let dir = data_dir();
        anyhow::ensure!(
            is_secure(&dir)?,
            "{} is missing or not for administrators only (install the service again)",
            dir.display()
        );
        let path = dir.join(LOG);
        let fresh = std::fs::symlink_metadata(&path).is_ok_and(|m| m.len() > MAX_LOG);
        std::fs::OpenOptions::new()
            .create(true)
            .append(!fresh)
            .write(true)
            .truncate(fresh)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(&path)
            .with_context(|| format!("cannot open {}", path.display()))
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn known_folder(id: &windows::core::GUID, fallback: &str) -> PathBuf {
        // SAFETY: a known folder ID; no token: the folder as every user has it.
        match unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) } {
            Ok(path) => {
                // SAFETY: a NUL-terminated string Windows allocated.
                let folder = unsafe { path.to_string() };
                // SAFETY: allocated by SHGetKnownFolderPath, not used after this.
                unsafe { CoTaskMemFree(Some(path.0 as *const _)) };
                match folder {
                    Ok(folder) => PathBuf::from(folder),
                    Err(_) => PathBuf::from(fallback),
                }
            }
            Err(_) => PathBuf::from(fallback),
        }
    }

    pub fn program_files() -> PathBuf {
        known_folder(&FOLDERID_ProgramFiles, r"C:\Program Files")
    }

    pub fn program_data() -> PathBuf {
        known_folder(&FOLDERID_ProgramData, r"C:\ProgramData")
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
    use std::path::{Path, PathBuf};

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

    pub fn install(_program: &Path) -> anyhow::Result<()> {
        anyhow::bail!("not supported on this platform")
    }

    pub fn uninstall() -> anyhow::Result<()> {
        Ok(())
    }

    pub fn open_log() -> anyhow::Result<std::fs::File> {
        anyhow::bail!("not supported on this platform")
    }

    pub fn program_files() -> PathBuf {
        PathBuf::from("/opt")
    }

    pub fn program_data() -> PathBuf {
        PathBuf::from("/var/lib")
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

    /// Interactive users may start the service and query it, but neither
    /// stop nor change it.
    #[test]
    fn interactive_users_may_start_the_service_but_not_stop_it() {
        let sddl = imp::SERVICE_SDDL;
        let interactive = sddl
            .split(')')
            .find(|ace| ace.ends_with(";;;IU"))
            .expect("an ACE for interactive users");
        let rights = interactive
            .trim_start_matches("D:")
            .trim_start_matches("(A;;")
            .trim_end_matches(";;;IU");
        let pairs: Vec<&str> = rights
            .as_bytes()
            .chunks(2)
            .map(|pair| std::str::from_utf8(pair).expect("ASCII"))
            .collect();
        assert!(pairs.contains(&"RP"), "start: {interactive}");
        for not_theirs in ["WP", "DC", "SD", "WD", "WO"] {
            assert!(!pairs.contains(&not_theirs), "{not_theirs}: {interactive}");
        }
    }

    /// A folder the user made (owned by the user, inheriting `ProgramData`'s
    /// permissions) is not taken for the data folder, nor a missing one.
    #[test]
    fn a_folder_of_the_users_is_not_secure() {
        let dir = std::env::temp_dir().join(format!("rwpi-secure-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create");
        assert!(!imp::is_secure(&dir).expect("read"));
        std::fs::remove_dir(&dir).expect("remove");
        assert!(!imp::is_secure(&dir).expect("missing"));
    }

    /// From Windows' known folders, not the environment.
    #[test]
    fn folders_are_windows_known_folders() {
        let program_files = install_dir();
        assert!(
            program_files.ends_with(r"Program Files\RWPI"),
            "{program_files:?}"
        );
        assert!(
            data_dir().ends_with(r"ProgramData\RWPI"),
            "{:?}",
            data_dir()
        );
    }
}
