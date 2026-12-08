//! Power source and wall-clock time, for refresh policies that spare the battery.

/// Where the machine draws power from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PowerSource {
    /// Mains power, or a machine without a battery.
    Plugged,
    Battery,
}

/// Local wall-clock time of day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockTime {
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl std::fmt::Display for ClockTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }
}

/// `SYSTEM_POWER_STATUS::ACLineStatus` value meaning the AC line is disconnected.
const AC_OFFLINE: u8 = 0;

#[cfg(windows)]
pub fn power_source() -> PowerSource {
    use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: `status` is a valid, writable SYSTEM_POWER_STATUS.
    match unsafe { GetSystemPowerStatus(&mut status) } {
        // Online, or unknown (255): treat as plugged in, the common case.
        Ok(()) if status.ACLineStatus == AC_OFFLINE => PowerSource::Battery,
        Ok(()) => PowerSource::Plugged,
        Err(e) => {
            tracing::debug!("GetSystemPowerStatus failed: {e}");
            PowerSource::Plugged
        }
    }
}

#[cfg(not(windows))]
pub fn power_source() -> PowerSource {
    PowerSource::Plugged
}

#[cfg(windows)]
pub fn local_time() -> ClockTime {
    use windows::Win32::System::SystemInformation::GetLocalTime;

    // SAFETY: GetLocalTime has no preconditions.
    let t = unsafe { GetLocalTime() };
    ClockTime {
        hour: t.wHour as u8,
        minute: t.wMinute as u8,
        second: t.wSecond as u8,
    }
}

#[cfg(not(windows))]
pub fn local_time() -> ClockTime {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    ClockTime {
        hour: (seconds / 3600 % 24) as u8,
        minute: (seconds / 60 % 60) as u8,
        second: (seconds % 60) as u8,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_clock_time() {
        let t = ClockTime {
            hour: 9,
            minute: 5,
            second: 0,
        };
        assert_eq!(t.to_string(), "09:05:00");
    }

    #[test]
    fn queries_live_values() {
        // Either source is valid; the call must just work.
        let _ = power_source();
        let t = local_time();
        assert!(t.hour < 24 && t.minute < 60 && t.second < 61, "{t}");
    }
}
