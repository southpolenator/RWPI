//! Static system information.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowsVersion {
    pub major: u32,
    pub minor: u32,
    pub build: u32,
}

impl WindowsVersion {
    /// Marketing name derived from the version numbers.
    pub fn product(&self) -> &'static str {
        match (self.major, self.minor) {
            (10, 0) if self.build >= 22000 => "Windows 11",
            (10, 0) => "Windows 10",
            (6, 3) => "Windows 8.1",
            (6, 2) => "Windows 8",
            (6, 1) => "Windows 7",
            _ => "Windows",
        }
    }
}

impl std::fmt::Display for WindowsVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} (version {}.{}, build {})",
            self.product(),
            self.major,
            self.minor,
            self.build
        )
    }
}

/// Queries the real OS version via `RtlGetVersion` (not subject to manifest shimming).
#[cfg(windows)]
pub fn windows_version() -> anyhow::Result<WindowsVersion> {
    use windows::Wdk::System::SystemServices::RtlGetVersion;
    use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `info` is a valid, writable OSVERSIONINFOW with `dwOSVersionInfoSize`
    // set as the API requires, and it outlives the call.
    unsafe { RtlGetVersion(&mut info).ok()? };
    Ok(WindowsVersion {
        major: info.dwMajorVersion,
        minor: info.dwMinorVersion,
        build: info.dwBuildNumber,
    })
}

#[cfg(not(windows))]
pub fn windows_version() -> anyhow::Result<WindowsVersion> {
    anyhow::bail!("not running on Windows")
}

/// RAM usable by Windows, in bytes (installed RAM less what firmware and
/// hardware reserve): the base of memory shares, as in Task Manager.
#[cfg(windows)]
pub fn usable_memory() -> anyhow::Result<u64> {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    let mut status = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `status` is a valid, writable MEMORYSTATUSEX with `dwLength` set as
    // the API requires.
    unsafe { GlobalMemoryStatusEx(&mut status)? };
    Ok(status.ullTotalPhys)
}

#[cfg(not(windows))]
pub fn usable_memory() -> anyhow::Result<u64> {
    anyhow::bail!("not running on Windows")
}

/// Windows' edition and build, the machine's maker, model and firmware: registry
/// values and a few system calls, well under a millisecond, so read once.
pub fn system_info() -> SystemInfo {
    imp::system_info()
}

/// Why Windows waits for a restart; empty when it does not.
pub fn restart_pending() -> Vec<RestartReason> {
    imp::restart_pending()
}

/// When Windows last started, FILETIME (UTC): now less the time since (time
/// asleep included).
pub fn boot_time() -> u64 {
    imp::boot_time()
}

/// A FILETIME (UTC) in the local time zone.
pub fn local_date_time(filetime: u64) -> Option<LocalDateTime> {
    imp::local_date_time(filetime)
}

use crate::model::system::{LocalDateTime, RestartReason, SystemInfo};
#[cfg(windows)]
pub(crate) use imp::account_domain;

#[cfg(windows)]
mod imp {
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{ERROR_SUCCESS, FILETIME, SYSTEMTIME};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
        REG_ROUTINE_FLAGS, RRF_RT_REG_DWORD, RRF_RT_REG_QWORD, RRF_RT_REG_SZ,
    };
    use windows::Win32::System::SystemInformation::{
        ComputerNameNetBIOS, ComputerNamePhysicalDnsHostname, FirmwareTypeBios, FirmwareTypeUefi,
        GetComputerNameExW, GetFirmwareType, GetTickCount64, COMPUTER_NAME_FORMAT, FIRMWARE_TYPE,
    };
    use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PF_VIRT_FIRMWARE_ENABLED};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

    use crate::model::system::{
        filetime_of_unix, windows_name, Firmware, LocalDateTime, RestartReason, SystemInfo,
    };

    const CURRENT_VERSION: PCWSTR = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    const BIOS: PCWSTR = w!("HARDWARE\\DESCRIPTION\\System\\BIOS");

    /// `value` of `key` under HKLM into `data` (`bytes` long); whether it was
    /// read.
    ///
    /// # Safety
    /// `data` must be writable for `bytes` bytes.
    unsafe fn read(
        key: PCWSTR,
        value: PCWSTR,
        flags: REG_ROUTINE_FLAGS,
        data: *mut core::ffi::c_void,
        bytes: &mut u32,
    ) -> bool {
        // SAFETY: the names are NUL-terminated constants; `data` is writable for
        // `bytes` (the caller's contract).
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key,
                value,
                flags,
                None,
                Some(data),
                Some(bytes),
            )
        };
        status == ERROR_SUCCESS
    }

    fn string(key: PCWSTR, value: PCWSTR) -> Option<String> {
        let mut buf = [0u16; 256];
        let mut bytes = size_of_val(&buf) as u32;
        // SAFETY: `buf` is writable for `bytes`.
        if !unsafe {
            read(
                key,
                value,
                RRF_RT_REG_SZ,
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        } {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }

    fn dword(key: PCWSTR, value: PCWSTR) -> Option<u32> {
        let mut data = 0u32;
        let mut bytes = size_of::<u32>() as u32;
        // SAFETY: `data` is writable for `bytes`.
        unsafe {
            read(
                key,
                value,
                RRF_RT_REG_DWORD,
                (&raw mut data).cast(),
                &mut bytes,
            )
        }
        .then_some(data)
    }

    fn qword(key: PCWSTR, value: PCWSTR) -> Option<u64> {
        let mut data = 0u64;
        let mut bytes = size_of::<u64>() as u32;
        // SAFETY: `data` is writable for `bytes`.
        unsafe {
            read(
                key,
                value,
                RRF_RT_REG_QWORD,
                (&raw mut data).cast(),
                &mut bytes,
            )
        }
        .then_some(data)
    }

    fn key_exists(key: PCWSTR) -> bool {
        let mut handle = HKEY::default();
        // SAFETY: `key` is NUL-terminated; `handle` is writable.
        let status = unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, key, None, KEY_READ, &mut handle) };
        if status != ERROR_SUCCESS {
            return false;
        }
        // SAFETY: `handle` was opened above and is closed once.
        let _ = unsafe { RegCloseKey(handle) };
        true
    }

    pub(crate) fn account_domain() -> Option<String> {
        computer_name(ComputerNameNetBIOS)
    }

    fn computer_name(format: COMPUTER_NAME_FORMAT) -> Option<String> {
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` characters.
        unsafe { GetComputerNameExW(format, Some(PWSTR(buf.as_mut_ptr())), &mut len) }.ok()?;
        let name = String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())]);
        (!name.is_empty()).then_some(name)
    }

    fn firmware() -> Option<Firmware> {
        let mut kind = FIRMWARE_TYPE::default();
        // SAFETY: `kind` is writable.
        unsafe { GetFirmwareType(&mut kind) }.ok()?;
        if kind == FirmwareTypeUefi {
            Some(Firmware::Uefi)
        } else if kind == FirmwareTypeBios {
            Some(Firmware::Bios)
        } else {
            None
        }
    }

    /// On in the firmware, or Windows already runs on a hypervisor (Hyper-V,
    /// virtualization-based security), which then hides the feature from it.
    fn virtualization() -> Option<bool> {
        // SAFETY: IsProcessorFeaturePresent has no preconditions.
        let firmware = unsafe { IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED) }.as_bool();
        #[cfg(target_arch = "x86_64")]
        let hypervisor = std::arch::x86_64::__cpuid(1).ecx & (1 << 31) != 0;
        #[cfg(not(target_arch = "x86_64"))]
        let hypervisor = false;
        Some(firmware || hypervisor)
    }

    pub fn system_info() -> SystemInfo {
        let build = string(CURRENT_VERSION, w!("CurrentBuild")).and_then(|b| b.parse().ok());
        let installed = qword(CURRENT_VERSION, w!("InstallTime")).or_else(|| {
            dword(CURRENT_VERSION, w!("InstallDate")).map(|s| filetime_of_unix(s.into()))
        });
        SystemInfo {
            edition: string(CURRENT_VERSION, w!("ProductName"))
                .map(|name| windows_name(&name, build)),
            display_version: string(CURRENT_VERSION, w!("DisplayVersion")),
            build,
            revision: dword(CURRENT_VERSION, w!("UBR")),
            installed,
            computer_name: computer_name(ComputerNamePhysicalDnsHostname),
            manufacturer: string(BIOS, w!("SystemManufacturer")),
            product: string(BIOS, w!("SystemProductName")),
            family: string(BIOS, w!("SystemFamily")),
            bios_vendor: string(BIOS, w!("BIOSVendor")),
            bios_version: string(BIOS, w!("BIOSVersion")),
            bios_date: string(BIOS, w!("BIOSReleaseDate")),
            firmware: firmware(),
            secure_boot: dword(
                w!("SYSTEM\\CurrentControlSet\\Control\\SecureBoot\\State"),
                w!("UEFISecureBootEnabled"),
            )
            .map(|on| on != 0),
            virtualization: virtualization(),
        }
    }

    pub fn restart_pending() -> Vec<RestartReason> {
        [
            (
                RestartReason::WindowsUpdate,
                w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\WindowsUpdate\\Auto Update\\RebootRequired"),
            ),
            (
                RestartReason::ComponentServicing,
                w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Component Based Servicing\\RebootPending"),
            ),
        ]
        .into_iter()
        .filter(|(_, key)| key_exists(*key))
        .map(|(reason, _)| reason)
        .collect()
    }

    pub fn boot_time() -> u64 {
        // SAFETY: GetTickCount64 has no preconditions.
        let up_ms = unsafe { GetTickCount64() };
        super::super::power::filetime_now().saturating_sub(up_ms.saturating_mul(10_000))
    }

    pub fn local_date_time(filetime: u64) -> Option<LocalDateTime> {
        let utc = FILETIME {
            dwLowDateTime: filetime as u32,
            dwHighDateTime: (filetime >> 32) as u32,
        };
        let mut system = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        // SAFETY: the structures are valid and writable for the calls.
        unsafe {
            FileTimeToSystemTime(&utc, &mut system).ok()?;
            SystemTimeToTzSpecificLocalTime(None, &system, &mut local).ok()?;
        }
        Some(LocalDateTime {
            year: local.wYear,
            month: local.wMonth as u8,
            day: local.wDay as u8,
            hour: local.wHour as u8,
            minute: local.wMinute as u8,
            second: local.wSecond as u8,
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use crate::model::system::{LocalDateTime, RestartReason, SystemInfo};

    pub fn system_info() -> SystemInfo {
        SystemInfo::default()
    }

    pub fn restart_pending() -> Vec<RestartReason> {
        Vec::new()
    }

    pub fn boot_time() -> u64 {
        0
    }

    pub fn local_date_time(_filetime: u64) -> Option<LocalDateTime> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn reads_system_info() {
        let info = system_info();
        let build = info.build.expect("CurrentBuild is in the registry");
        assert!(build >= 10240, "unexpected build {build}");
        assert!(info.edition.is_some_and(|e| e.starts_with("Windows")));
        assert!(info.computer_name.is_some());
        let boot = local_date_time(boot_time()).expect("a local time");
        assert!(boot.year >= 2015, "{boot}");
    }

    fn v(major: u32, minor: u32, build: u32) -> WindowsVersion {
        WindowsVersion {
            major,
            minor,
            build,
        }
    }

    #[test]
    fn product_names() {
        assert_eq!(v(10, 0, 19045).product(), "Windows 10");
        assert_eq!(v(10, 0, 22000).product(), "Windows 11");
        assert_eq!(v(10, 0, 26200).product(), "Windows 11");
        assert_eq!(v(6, 1, 7601).product(), "Windows 7");
        assert_eq!(v(5, 1, 2600).product(), "Windows");
    }

    #[test]
    fn display_format() {
        assert_eq!(
            v(10, 0, 26200).to_string(),
            "Windows 11 (version 10.0, build 26200)"
        );
    }

    #[cfg(windows)]
    #[test]
    fn queries_running_os() {
        let version = windows_version().expect("RtlGetVersion should succeed");
        assert!(version.major >= 10, "unexpected version: {version}");
    }

    #[cfg(windows)]
    #[test]
    fn queries_usable_memory() {
        let bytes = usable_memory().expect("GlobalMemoryStatusEx should succeed");
        assert!(bytes >= 1 << 30, "under 1 GiB: {bytes}");
    }
}
