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

#[cfg(test)]
mod tests {
    use super::*;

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
