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
    pub millisecond: u16,
}

/// `hh:mm:ss`; see [`ClockTime::with_millis`] for more precision.
impl std::fmt::Display for ClockTime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:02}:{:02}:{:02}", self.hour, self.minute, self.second)
    }
}

impl ClockTime {
    const DAY_MS: u64 = 24 * 60 * 60 * 1000;

    fn from_day_ms(ms: u64) -> ClockTime {
        let s = ms / 1000;
        ClockTime {
            hour: (s / 3600 % 24) as u8,
            minute: (s / 60 % 60) as u8,
            second: (s % 60) as u8,
            millisecond: (ms % 1000) as u16,
        }
    }

    fn day_ms(self) -> u64 {
        ((u64::from(self.hour) * 60 + u64::from(self.minute)) * 60 + u64::from(self.second)) * 1000
            + u64::from(self.millisecond)
    }

    /// The time `ago` before this one, wrapping past midnight.
    pub fn earlier_by(self, ago: std::time::Duration) -> ClockTime {
        let ago = (ago.as_millis() % u128::from(Self::DAY_MS)) as u64;
        Self::from_day_ms((self.day_ms() + Self::DAY_MS - ago) % Self::DAY_MS)
    }

    /// `hh:mm:ss.mmm`.
    pub fn with_millis(self) -> String {
        format!("{self}.{:03}", self.millisecond)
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
        millisecond: t.wMilliseconds,
    }
}

#[cfg(not(windows))]
pub fn local_time() -> ClockTime {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    ClockTime::from_day_ms((ms % u128::from(ClockTime::DAY_MS)) as u64)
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
            millisecond: 7,
        };
        assert_eq!(t.to_string(), "09:05:00");
        assert_eq!(t.with_millis(), "09:05:00.007");
    }

    #[test]
    fn earlier_by_wraps_past_midnight() {
        let t = ClockTime {
            hour: 0,
            minute: 1,
            second: 30,
            millisecond: 250,
        };
        let ago = |ms| {
            t.earlier_by(std::time::Duration::from_millis(ms))
                .with_millis()
        };
        assert_eq!(ago(0), "00:01:30.250");
        assert_eq!(ago(90_250), "00:00:00.000");
        assert_eq!(ago(90_251), "23:59:59.999");
        assert_eq!(ago((24 * 3600 + 30) * 1000), "00:01:00.250");
    }

    #[test]
    fn queries_live_values() {
        // Either source is valid; the call must just work.
        let _ = power_source();
        let t = local_time();
        assert!(t.hour < 24 && t.minute < 60 && t.second < 61, "{t}");
    }
}
