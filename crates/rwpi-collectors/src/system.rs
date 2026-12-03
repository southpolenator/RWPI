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
