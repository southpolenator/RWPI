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

/// The current time in FILETIME units (100 ns since 1601, UTC), as process
/// creation times are given.
#[cfg(windows)]
pub fn filetime_now() -> u64 {
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

    // SAFETY: GetSystemTimeAsFileTime has no preconditions.
    let t = unsafe { GetSystemTimeAsFileTime() };
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
}

#[cfg(not(windows))]
pub fn filetime_now() -> u64 {
    /// Seconds from 1601 to 1970.
    const UNIX_EPOCH_IN_FILETIME: u64 = 11_644_473_600;
    let since_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (UNIX_EPOCH_IN_FILETIME + since_unix.as_secs()) * 10_000_000
        + u64::from(since_unix.subsec_nanos() / 100)
}

/// Tells Windows not to throttle this process's execution speed (high quality
/// of service), whatever its windows. A process without a window, such as the
/// RWPI service, otherwise gets Eco QoS: on hybrid processors it runs on the
/// efficiency cores at low clocks, and a memory scan took twice as long and
/// twice the CPU time (`examples/scan_qos.rs`: ~900 ms and 2.4 s against ~450 ms
/// and 1.3 s). For a process that works in short bursts for a user waiting on
/// it, and is idle otherwise.
#[cfg(windows)]
pub fn run_at_full_speed() -> anyhow::Result<()> {
    use windows::Win32::System::Threading::{
        GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
        PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        PROCESS_POWER_THROTTLING_STATE,
    };

    // Execution speed under our control (ControlMask), and not throttled
    // (StateMask without the flag).
    let throttling = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    // SAFETY: a pseudo-handle and a valid structure of the size passed.
    unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&raw const throttling).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }?;
    Ok(())
}

#[cfg(not(windows))]
pub fn run_at_full_speed() -> anyhow::Result<()> {
    Ok(())
}

/// Local wall-clock time of a past moment given in FILETIME units, e.g. when a
/// process exited; `None` for 0 (unknown) or a moment in the future.
pub fn clock_time_of(filetime: u64) -> Option<ClockTime> {
    let ago = filetime_now()
        .checked_sub(filetime)
        .filter(|_| filetime != 0)?;
    Some(local_time().earlier_by(std::time::Duration::from_nanos(ago.saturating_mul(100))))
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
    fn clock_time_of_a_past_filetime_is_that_long_ago() {
        assert_eq!(clock_time_of(0), None);
        assert_eq!(clock_time_of(u64::MAX), None, "in the future");
        let now = local_time();
        let minute_ago = clock_time_of(filetime_now() - 60 * 10_000_000).expect("past");
        let expected = now.earlier_by(std::time::Duration::from_secs(60));
        // The two calls are a moment apart.
        let diff =
            (minute_ago.day_ms() + ClockTime::DAY_MS - expected.day_ms()) % ClockTime::DAY_MS;
        assert!(
            !(1000..=ClockTime::DAY_MS - 1000).contains(&diff),
            "{minute_ago} vs {expected}"
        );
    }

    #[test]
    fn queries_live_values() {
        // Either source is valid; the call must just work.
        let _ = power_source();
        let t = local_time();
        assert!(t.hour < 24 && t.minute < 60 && t.second < 61, "{t}");
    }
}
