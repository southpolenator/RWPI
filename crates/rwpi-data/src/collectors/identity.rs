//! Process identity: image path, file description, hosted services, window titles
//! and command line. `crate::model::apps` uses it to group processes into
//! applications, services, Windows components and kernel, `crate::model::roles` to
//! tell what each process of an application does.
//!
//! All but the command line work without a process handle, so for every process
//! without elevation: image paths come from `NtQuerySystemInformation`
//! (`SystemProcessIdInformation`), services from the service control manager. The
//! command line needs `PROCESS_QUERY_LIMITED_INFORMATION`, which unelevated callers
//! get for their own processes.

#[cfg(windows)]
pub(crate) use imp::{command_line, nt_to_dos_paths, version_strings, IdentityResolver};

#[cfg(windows)]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr;

    use crate::collectors::privileged::Privileged;
    use crate::model::apps::{ProcessInfo, Service};
    use crate::model::process_map::ProcessId;
    use anyhow::Context;
    use windows::core::{BOOL, PCWSTR, PWSTR};
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_MORE_DATA, HANDLE, HWND, LPARAM, STATUS_BUFFER_OVERFLOW,
        STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH,
    };
    use windows::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, GetLogicalDrives, QueryDosDeviceW,
        VerQueryValueW,
    };
    use windows::Win32::System::Services::{
        CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, ENUM_SERVICE_STATUS_PROCESSW,
        ENUM_SERVICE_TYPE, SC_ENUM_PROCESS_INFO, SC_HANDLE, SC_MANAGER_ENUMERATE_SERVICE,
        SERVICE_ACTIVE, SERVICE_USER_OWN_PROCESS, SERVICE_USER_SHARE_PROCESS, SERVICE_WIN32,
    };
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindow, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId,
        IsWindowVisible, GW_OWNER,
    };

    use crate::collectors::process::ProcessEntry;

    /// `SystemProcessIdInformation`; not named in the public SDK headers.
    const SYSTEM_PROCESS_ID_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(88);

    /// Services running as their own process, shared in a host, or per user
    /// (`CDPUserSvc_…`); excludes drivers, which run in the kernel.
    const SERVICE_TYPES: ENUM_SERVICE_TYPE = ENUM_SERVICE_TYPE(
        SERVICE_WIN32.0 | SERVICE_USER_OWN_PROCESS.0 | SERVICE_USER_SHARE_PROCESS.0,
    );

    /// `UNICODE_STRING` with a caller-provided buffer.
    #[repr(C)]
    struct UnicodeString {
        length: u16,
        maximum_length: u16,
        buffer: *mut u16,
    }

    /// `SYSTEM_PROCESS_ID_INFORMATION`: the caller sets the PID and provides the
    /// buffer; the kernel fills in the NT path of the image.
    #[repr(C)]
    struct ProcessIdInfo {
        process_id: usize,
        image_name: UnicodeString,
    }

    pub(crate) struct IdentityResolver {
        /// NT device names (`\Device\HarddiskVolume3`) and their drive (`C:`).
        devices: Vec<(String, String)>,
        /// Lower-case Windows directory with a trailing backslash.
        windows_dir: String,
        /// File description by image path, of the images seen in the last scan.
        descriptions: HashMap<String, Option<String>>,
        /// Command line by (PID, creation time), of the processes in the last scan;
        /// a process's command line does not change once it has started.
        command_lines: HashMap<(u32, u64), Option<String>>,
        /// For `ProcessCommandLineInformation`; u64 for the alignment of the
        /// `UNICODE_STRING` at its start.
        command_line_buf: Vec<u64>,
        path_buf: Vec<u16>,
        /// For `EnumServicesStatusExW`; u64 for the alignment of the records.
        services_buf: Vec<u64>,
        services_failing: bool,
        /// `Privileged::generation` when command lines were last asked of it.
        generation: Option<u64>,
    }

    impl IdentityResolver {
        pub(crate) fn new() -> Self {
            Self {
                devices: Vec::new(),
                windows_dir: windows_dir(),
                descriptions: HashMap::new(),
                command_lines: HashMap::new(),
                command_line_buf: vec![0; 1024],
                path_buf: vec![0; 1024],
                services_buf: vec![0; 8 * 1024],
                services_failing: false,
                generation: None,
            }
        }

        /// Identity of every process in `processes`, in the same order. Command
        /// lines this process cannot read (other users' processes) are asked of
        /// `privileged`, once per process instance, and again where it gave none
        /// when the calls moved (the service may hand them out now: started,
        /// or its setting changed).
        pub(crate) fn identify(
            &mut self,
            processes: &[ProcessEntry],
            privileged: Option<&mut dyn Privileged>,
        ) -> Vec<ProcessInfo> {
            if let Some(privileged) = privileged.as_deref() {
                let generation = privileged.generation();
                if self
                    .generation
                    .replace(generation)
                    .is_some_and(|g| g != generation)
                {
                    self.command_lines.retain(|_, line| line.is_some());
                }
            }
            // Drives can be mounted at any time; the mapping is cheap to rebuild.
            self.devices = dos_devices();
            let mut services = match self.services() {
                Ok(services) => {
                    self.services_failing = false;
                    Some(services)
                }
                Err(e) => {
                    if !self.services_failing {
                        tracing::warn!("cannot list services: {e:#}");
                        self.services_failing = true;
                    }
                    None
                }
            };
            let mut windows = top_level_windows();

            let mut seen = HashSet::new();
            let mut live = HashSet::new();
            let mut infos = Vec::with_capacity(processes.len());
            // Indices into `infos` of new instances whose command line was not read.
            let mut unread = Vec::new();
            for p in processes {
                let pid = p.memory.pid;
                let instance = (pid, p.create_time);
                live.insert(instance);
                let command_line = match self.command_lines.get(&instance) {
                    Some(known) => known.clone(),
                    None => {
                        let read = command_line(pid, &mut self.command_line_buf);
                        if read.is_none() {
                            unread.push(infos.len());
                        }
                        self.command_lines.insert(instance, read.clone());
                        read
                    }
                };
                let path = self.image_path(pid);
                let description = path.as_ref().and_then(|path| {
                    seen.insert(path.clone());
                    self.descriptions
                        .entry(path.clone())
                        .or_insert_with(|| file_description(path))
                        .clone()
                });
                let windows_component = path
                    .as_ref()
                    .is_some_and(|path| path.to_lowercase().starts_with(&self.windows_dir));
                let mut window_titles = windows.remove(&pid).unwrap_or_default();
                let has_window = !window_titles.is_empty();
                window_titles.retain(|title| !title.is_empty());
                infos.push(ProcessInfo {
                    pid,
                    name: p.memory.name.clone(),
                    parent_pid: p.parent_pid,
                    create_time: p.create_time,
                    path,
                    description,
                    windows_component,
                    services: services
                        .as_mut()
                        .map(|s| s.remove(&pid).unwrap_or_default()),
                    has_window,
                    window_titles,
                    command_line,
                });
            }
            if let (Some(privileged), false) = (privileged, unread.is_empty()) {
                let ids: Vec<ProcessId> =
                    unread.iter().map(|&i| ProcessId::of(&infos[i])).collect();
                match privileged.command_lines(&ids) {
                    Ok(lines) => {
                        for (i, line) in unread.into_iter().zip(lines) {
                            if line.is_some() {
                                let info: &mut ProcessInfo = &mut infos[i];
                                self.command_lines
                                    .insert((info.pid, info.create_time), line.clone());
                                info.command_line = line;
                            }
                        }
                    }
                    Err(e) => tracing::debug!("command lines: {e:#}"),
                }
            }
            self.descriptions.retain(|path, _| seen.contains(path));
            self.command_lines
                .retain(|instance, _| live.contains(instance));
            infos
        }

        /// Identity of a process known only from its start event, which may
        /// already have exited: no services, windows or command line, but image,
        /// description and parent, which is enough to group it.
        pub(crate) fn identify_started(
            &mut self,
            pid: u32,
            parent_pid: u32,
            create_time: u64,
            nt_image_path: &str,
        ) -> ProcessInfo {
            let path = nt_to_dos(nt_image_path, &self.devices);
            let name = nt_image_path
                .rsplit('\\')
                .next()
                .unwrap_or(nt_image_path)
                .to_string();
            let description = path.as_ref().and_then(|path| {
                self.descriptions
                    .entry(path.clone())
                    .or_insert_with(|| file_description(path))
                    .clone()
            });
            ProcessInfo {
                pid,
                name,
                parent_pid,
                create_time,
                windows_component: path
                    .as_ref()
                    .is_some_and(|path| path.to_lowercase().starts_with(&self.windows_dir)),
                path,
                description,
                ..Default::default()
            }
        }

        /// Win32 path of the process's image; `None` for processes without one
        /// (System, Registry) or on network shares and other unmapped devices.
        fn image_path(&mut self, pid: u32) -> Option<String> {
            let nt_path = self.nt_image_path(pid)?;
            nt_to_dos(&nt_path, &self.devices)
        }

        fn nt_image_path(&mut self, pid: u32) -> Option<String> {
            loop {
                let capacity = (self.path_buf.len() * 2).min(usize::from(u16::MAX) & !1);
                let mut info = ProcessIdInfo {
                    process_id: pid as usize,
                    image_name: UnicodeString {
                        length: 0,
                        maximum_length: capacity as u16,
                        buffer: self.path_buf.as_mut_ptr(),
                    },
                };
                let mut returned = 0u32;
                // SAFETY: `info` is a valid SYSTEM_PROCESS_ID_INFORMATION whose buffer
                // points to `path_buf`, writable for `maximum_length` bytes.
                let status = unsafe {
                    NtQuerySystemInformation(
                        SYSTEM_PROCESS_ID_INFORMATION,
                        ptr::from_mut(&mut info).cast(),
                        size_of::<ProcessIdInfo>() as u32,
                        &mut returned,
                    )
                };
                if status == STATUS_INFO_LENGTH_MISMATCH {
                    // The required size is reported in `maximum_length`.
                    let needed = usize::from(info.image_name.maximum_length);
                    if needed <= capacity {
                        return None;
                    }
                    self.path_buf.resize(needed.div_ceil(2), 0);
                    continue;
                }
                if status.is_err() {
                    return None;
                }
                let len = (usize::from(info.image_name.length) / 2).min(self.path_buf.len());
                return (len > 0).then(|| String::from_utf16_lossy(&self.path_buf[..len]));
            }
        }

        /// Running services by the PID of the process hosting them.
        fn services(&mut self) -> anyhow::Result<HashMap<u32, Vec<Service>>> {
            // SAFETY: OpenSCManagerW has no memory-safety preconditions.
            let scm = unsafe {
                OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE)
            }
            .context("OpenSCManagerW")?;
            let scm = ScHandle(scm);

            const MAX_ATTEMPTS: usize = 4;
            let mut attempt = 0;
            let count = loop {
                attempt += 1;
                let bytes = self.services_buf.len() * size_of::<u64>();
                // SAFETY: the u64 buffer is reinterpreted as bytes of the same length;
                // u8 has no alignment or validity requirements.
                let buf = unsafe {
                    std::slice::from_raw_parts_mut(self.services_buf.as_mut_ptr().cast(), bytes)
                };
                let mut needed = 0u32;
                let mut count = 0u32;
                // SAFETY: `buf` is a valid writable buffer and the out-pointers are valid;
                // without a resume handle the enumeration starts from the beginning.
                let result = unsafe {
                    EnumServicesStatusExW(
                        scm.0,
                        SC_ENUM_PROCESS_INFO,
                        SERVICE_TYPES,
                        SERVICE_ACTIVE,
                        Some(buf),
                        &mut needed,
                        &mut count,
                        None,
                        PCWSTR::null(),
                    )
                };
                match result {
                    Ok(()) => break count as usize,
                    Err(e)
                        if e.code() == ERROR_MORE_DATA.to_hresult() && attempt < MAX_ATTEMPTS =>
                    {
                        // `needed` covers the entries that did not fit; add headroom
                        // for services starting before the next call.
                        let words = (bytes + needed as usize).div_ceil(size_of::<u64>()) + 512;
                        self.services_buf.resize(words, 0);
                    }
                    Err(e) => return Err(e).context("EnumServicesStatusExW"),
                }
            };

            let capacity = self.services_buf.len() * size_of::<u64>()
                / size_of::<ENUM_SERVICE_STATUS_PROCESSW>();
            // SAFETY: the call wrote `count` ENUM_SERVICE_STATUS_PROCESSW records at the
            // start of the buffer, which is aligned for them (u64); `count` is clamped
            // to what the buffer can hold.
            let entries = unsafe {
                std::slice::from_raw_parts(
                    self.services_buf
                        .as_ptr()
                        .cast::<ENUM_SERVICE_STATUS_PROCESSW>(),
                    count.min(capacity),
                )
            };
            let mut services: HashMap<u32, Vec<Service>> = HashMap::new();
            for entry in entries {
                let pid = entry.ServiceStatusProcess.dwProcessId;
                if pid == 0 {
                    continue;
                }
                // SAFETY: the strings point into `services_buf`, which the call filled
                // with NUL-terminated names and which is still alive.
                let (name, display_name) = unsafe {
                    (
                        wide_string(entry.lpServiceName),
                        wide_string(entry.lpDisplayName),
                    )
                };
                services
                    .entry(pid)
                    .or_default()
                    .push(Service { name, display_name });
            }
            Ok(services)
        }
    }

    /// # Safety
    /// `s` must be null or point to a NUL-terminated UTF-16 string.
    unsafe fn wide_string(s: PWSTR) -> String {
        if s.is_null() {
            return String::new();
        }
        // SAFETY: guaranteed by the caller.
        String::from_utf16_lossy(unsafe { s.as_wide() })
    }

    struct ScHandle(SC_HANDLE);

    impl Drop for ScHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by OpenSCManagerW and is closed only here.
            let _ = unsafe { CloseServiceHandle(self.0) };
        }
    }

    /// Converts NT paths (`\Device\HarddiskVolume3\…`) into Win32 paths, with
    /// the drives as they are now.
    pub(crate) fn nt_to_dos_paths() -> impl Fn(&str) -> Option<String> {
        let devices = dos_devices();
        move |nt_path| nt_to_dos(nt_path, &devices)
    }

    /// Converts an NT path (`\Device\HarddiskVolume3\…`) into a Win32 path.
    fn nt_to_dos(nt_path: &str, devices: &[(String, String)]) -> Option<String> {
        for (device, drive) in devices {
            let matches = nt_path
                .get(..device.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(device));
            if matches && nt_path[device.len()..].starts_with('\\') {
                return Some(format!("{drive}{}", &nt_path[device.len()..]));
            }
        }
        const NETWORK: &str = r"\Device\Mup\";
        nt_path
            .get(..NETWORK.len())
            .filter(|prefix| prefix.eq_ignore_ascii_case(NETWORK))
            .map(|_| format!(r"\\{}", &nt_path[NETWORK.len()..]))
    }

    /// NT device names of the drive letters, e.g. (`\Device\HarddiskVolume3`, `C:`).
    fn dos_devices() -> Vec<(String, String)> {
        // SAFETY: GetLogicalDrives has no preconditions.
        let mask = unsafe { GetLogicalDrives() };
        let mut target = vec![0u16; 1024];
        let mut devices = Vec::new();
        for (bit, letter) in ('A'..='Z').enumerate() {
            if mask & (1 << bit) == 0 {
                continue;
            }
            let drive = format!("{letter}:");
            let name = wide(&drive);
            // SAFETY: `name` is NUL-terminated and `target` is a valid writable buffer.
            let len = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut target)) };
            if len == 0 {
                continue;
            }
            // The result is a list of NUL-terminated strings; the first is current.
            let first = target[..len as usize]
                .split(|&c| c == 0)
                .next()
                .unwrap_or(&[]);
            let device = String::from_utf16_lossy(first);
            // `subst` drives point at a directory, not a device.
            if device.starts_with(r"\Device\") {
                devices.push((device, drive));
            }
        }
        // Longest first, so `\Device\HarddiskVolume10` is not matched as volume 1.
        devices.sort_by_key(|(device, _)| std::cmp::Reverse(device.len()));
        devices
    }

    fn windows_dir() -> String {
        let mut buf = [0u16; 512];
        // SAFETY: `buf` is a valid writable buffer.
        let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        if len == 0 || len >= buf.len() {
            tracing::warn!("cannot read the Windows directory; assuming C:\\Windows");
            return r"c:\windows\".into();
        }
        let mut dir = String::from_utf16_lossy(&buf[..len]).to_lowercase();
        if !dir.ends_with('\\') {
            dir.push('\\');
        }
        dir
    }

    /// The `FileDescription` from the file's version resource, e.g. `Firefox`.
    fn file_description(path: &str) -> Option<String> {
        let [description] = version_strings(path, ["FileDescription"]);
        description
    }

    /// The strings `names` (`FileDescription`, `CompanyName`, …) from the
    /// file's version resource, each `None` where it is missing or empty; all
    /// `None` when the file has no version resource or cannot be read.
    pub(crate) fn version_strings<const N: usize>(
        path: &str,
        names: [&str; N],
    ) -> [Option<String>; N] {
        let none = || std::array::from_fn(|_| None);
        let path = wide(path);
        // SAFETY: `path` is NUL-terminated.
        let size = unsafe { GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None) };
        if size == 0 {
            return none();
        }
        // u64 for alignment of the structures inside the resource.
        let mut data = vec![0u64; (size as usize).div_ceil(size_of::<u64>())];
        // SAFETY: `data` is writable for at least `size` bytes.
        let read = unsafe {
            GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, size, data.as_mut_ptr().cast())
        };
        if read.is_err() {
            return none();
        }
        let block = VersionBlock {
            data: &data,
            len: size as usize,
        };

        let mut translations: Vec<(u16, u16)> = block
            .query(r"\VarFileInfo\Translation", 1)
            .map(|bytes| {
                let (entries, _) = bytes.as_chunks::<4>();
                entries
                    .iter()
                    .map(|&[a, b, c, d]| (u16::from_le_bytes([a, b]), u16::from_le_bytes([c, d])))
                    .collect()
            })
            .unwrap_or_default();
        // Common tables for files whose translation list is missing or wrong:
        // US English and language-neutral, Unicode and Windows-1252.
        translations.extend([(0x0409, 0x04b0), (0x0409, 0x04e4), (0x0000, 0x04b0)]);
        names.map(|name| {
            translations.iter().find_map(|&(lang, codepage)| {
                let key = format!(r"\StringFileInfo\{lang:04x}{codepage:04x}\{name}");
                let bytes = block.query(&key, 2)?;
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&c| u16::from_le_bytes(c))
                    .take_while(|&c| c != 0)
                    .collect();
                let text = String::from_utf16_lossy(&units).trim().to_string();
                (!text.is_empty()).then_some(text)
            })
        })
    }

    /// A version resource read by `GetFileVersionInfoW`.
    struct VersionBlock<'a> {
        data: &'a [u64],
        /// Bytes of `data` holding the resource.
        len: usize,
    }

    impl VersionBlock<'_> {
        /// The value at `sub_block`, as bytes. `VerQueryValueW` reports the length in
        /// characters for strings (UTF-16, `unit` 2) and in bytes otherwise (`unit` 1).
        fn query(&self, sub_block: &str, unit: usize) -> Option<&[u8]> {
            let sub_block = wide(sub_block);
            let mut value: *mut c_void = ptr::null_mut();
            let mut len = 0u32;
            // SAFETY: `data` holds a version resource from GetFileVersionInfoW,
            // `sub_block` is NUL-terminated and the out-pointers are valid.
            let found = unsafe {
                VerQueryValueW(
                    self.data.as_ptr().cast(),
                    PCWSTR(sub_block.as_ptr()),
                    &mut value,
                    &mut len,
                )
            };
            if !found.as_bool() || value.is_null() {
                return None;
            }
            // Clamped to the end of the resource in case `len` overstates it.
            let start = (value as usize).checked_sub(self.data.as_ptr() as usize)?;
            let end = (start + len as usize * unit).min(self.len);
            if start >= end {
                return None;
            }
            // SAFETY: start..end lies within the first `self.len` bytes of `data` (checked
            // above), which are initialised.
            Some(unsafe {
                std::slice::from_raw_parts(self.data.as_ptr().cast::<u8>().add(start), end - start)
            })
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by OpenProcess and is closed only here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// The command line the process was started with; `None` when the process
    /// cannot be opened (other users' processes without elevation, protected
    /// processes) or has none (System, Registry).
    pub(crate) fn command_line(pid: u32, buf: &mut Vec<u64>) -> Option<String> {
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let handle = OwnedHandle(
            unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?,
        );
        const MAX_ATTEMPTS: usize = 3;
        for _ in 0..MAX_ATTEMPTS {
            let bytes = u32::try_from(buf.len() * size_of::<u64>()).ok()?;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `bytes` bytes and aligned for the
            // UNICODE_STRING the call writes at its start, followed by the text.
            let status = unsafe {
                NtQueryInformationProcess(
                    handle.0,
                    ProcessCommandLineInformation,
                    buf.as_mut_ptr().cast(),
                    bytes,
                    &mut needed,
                )
            };
            if [
                STATUS_INFO_LENGTH_MISMATCH,
                STATUS_BUFFER_TOO_SMALL,
                STATUS_BUFFER_OVERFLOW,
            ]
            .contains(&status)
            {
                if needed <= bytes {
                    return None;
                }
                buf.resize((needed as usize).div_ceil(size_of::<u64>()), 0);
                continue;
            }
            if status.is_err() {
                return None;
            }
            let start = buf.as_ptr() as usize;
            let end = start + bytes as usize;
            // SAFETY: on success the buffer starts with an initialised UNICODE_STRING.
            let s = unsafe { &*buf.as_ptr().cast::<UnicodeString>() };
            let len = usize::from(s.length);
            let text = s.buffer as usize;
            // The text follows the header inside `buf`; anything else is unexpected.
            if len == 0 || text < start || text + len > end || !text.is_multiple_of(2) {
                return None;
            }
            // SAFETY: `text..text + len` lies within `buf` (checked above), which the
            // call initialised, and is aligned for u16.
            let units = unsafe { std::slice::from_raw_parts(s.buffer, len / 2) };
            return Some(String::from_utf16_lossy(units));
        }
        None
    }

    /// Owners of a visible, titled, unowned top-level window (the windows a user
    /// would call the program's windows) with their titles, in z-order
    /// (front-most first, as `EnumWindows` lists them).
    fn top_level_windows() -> HashMap<u32, Vec<String>> {
        unsafe extern "system" fn visit(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` is the address of the map passed to EnumWindows below,
            // which outlives the enumeration and is not otherwise accessed during it.
            let windows = unsafe { &mut *(lparam.0 as *mut HashMap<u32, Vec<String>>) };
            // SAFETY: `hwnd` is a window handle provided by EnumWindows; these calls
            // tolerate windows destroyed in the meantime.
            unsafe {
                let len = GetWindowTextLengthW(hwnd);
                if len > 0 && IsWindowVisible(hwnd).as_bool() && GetWindow(hwnd, GW_OWNER).is_err()
                {
                    let mut pid = 0u32;
                    GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    let mut text = vec![0u16; len as usize + 1];
                    let copied = GetWindowTextW(hwnd, &mut text).max(0) as usize;
                    let title = String::from_utf16_lossy(&text[..copied.min(text.len())]);
                    let title = title.trim();
                    // A title can vanish between the two calls; the window still counts.
                    windows.entry(pid).or_default().push(title.to_string());
                }
            }
            true.into()
        }

        let mut windows = HashMap::new();
        // SAFETY: the callback only uses `lparam` as the map's address, valid for the
        // duration of the call.
        if let Err(e) =
            unsafe { EnumWindows(Some(visit), LPARAM(ptr::from_mut(&mut windows) as isize)) }
        {
            tracing::debug!("EnumWindows failed: {e}");
        }
        windows
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn converts_nt_paths() {
            let devices = vec![
                (r"\Device\HarddiskVolume10".to_string(), "D:".to_string()),
                (r"\Device\HarddiskVolume1".to_string(), "C:".to_string()),
            ];
            assert_eq!(
                nt_to_dos(r"\Device\HarddiskVolume1\Windows\explorer.exe", &devices).as_deref(),
                Some(r"C:\Windows\explorer.exe")
            );
            assert_eq!(
                nt_to_dos(r"\Device\HarddiskVolume10\a.exe", &devices).as_deref(),
                Some(r"D:\a.exe")
            );
            assert_eq!(
                nt_to_dos(r"\Device\Mup\server\share\a.exe", &devices).as_deref(),
                Some(r"\\server\share\a.exe")
            );
            assert_eq!(nt_to_dos("Registry", &devices), None);
        }

        #[test]
        fn command_line_grows_its_buffer() {
            let mut buf = vec![0u64; 1];
            let read = command_line(std::process::id(), &mut buf).expect("own command line");
            let args: Vec<String> = std::env::args().skip(1).collect();
            for arg in args.iter().filter(|a| !a.contains([' ', '"'])) {
                assert!(read.contains(arg.as_str()), "{arg} not in {read}");
            }
            assert!(buf.len() > 1);
            assert_eq!(command_line(0, &mut buf), None);
        }

        #[test]
        fn identifies_own_process() {
            let mut lister = crate::collectors::process::ProcessLister::default();
            let entries = lister.entries().expect("process list");
            let infos = IdentityResolver::new().identify(&entries, None);
            let me = infos
                .iter()
                .find(|p| p.pid == std::process::id())
                .expect("own process listed");
            let path = me.path.as_deref().expect("own image path");
            assert!(std::path::Path::new(path).is_file(), "{path}");
            assert!(!me.windows_component);
            let exe = std::env::current_exe().expect("own exe");
            let exe_name = exe.file_stem().expect("file name").to_string_lossy();
            let command_line = me.command_line.as_deref().expect("own command line");
            assert!(command_line.contains(&*exe_name), "{command_line}");

            let svchost = infos
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case("svchost.exe"))
                .expect("svchost running");
            assert!(svchost.windows_component);
            // Some svchost instance hosts the RPC service on every system.
            assert!(infos
                .iter()
                .flat_map(ProcessInfo::hosted_services)
                .any(|s| s.name.eq_ignore_ascii_case("RpcSs")));
        }
    }
}
