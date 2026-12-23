//! What the machine and its Windows are: edition and build, maker and model,
//! firmware, and Windows Update's state. Read once (the registry) or on the
//! user's request (Windows Update); see `collectors::system` and
//! `collectors::updates`.

use std::fmt;

/// Seconds from 1601 (FILETIME's epoch) to 1970 (Unix's).
const UNIX_EPOCH_IN_FILETIME_SECS: u64 = 11_644_473_600;
/// FILETIME ticks (100 ns) per second.
const FILETIME_PER_SEC: u64 = 10_000_000;
/// Days from 1899-12-30 (an OLE automation date's epoch) to 1970-01-01.
const OLE_DAYS_TO_UNIX: f64 = 25_569.;

/// How the machine started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    Uefi,
    Bios,
}

impl Firmware {
    pub fn label(self) -> &'static str {
        match self {
            Firmware::Uefi => "UEFI",
            Firmware::Bios => "Legacy BIOS",
        }
    }
}

/// Static facts about Windows and the machine; anything Windows did not report
/// is `None`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    /// "Windows 11 Pro" ([`windows_name`]).
    pub edition: Option<String>,
    /// Feature update, as Settings shows it: "25H2".
    pub display_version: Option<String>,
    pub build: Option<u32>,
    /// Update build revision: the part after the dot in "26200.7462".
    pub revision: Option<u32>,
    /// When Windows was installed, or last upgraded in place to a new feature
    /// update, FILETIME (UTC).
    pub installed: Option<u64>,
    pub computer_name: Option<String>,
    pub manufacturer: Option<String>,
    /// The maker's model number ("21Q60025US").
    pub product: Option<String>,
    /// The model's family, often its marketing name ("ThinkPad X9-15 Gen 1").
    pub family: Option<String>,
    pub bios_vendor: Option<String>,
    pub bios_version: Option<String>,
    /// As the firmware reports it ("08/14/2026").
    pub bios_date: Option<String>,
    pub firmware: Option<Firmware>,
    pub secure_boot: Option<bool>,
    /// Hardware virtualization is on in the firmware, or Windows already runs
    /// on a hypervisor (which hides the feature from it).
    pub virtualization: Option<bool>,
}

impl SystemInfo {
    /// "26200.7462", or the build alone without a revision.
    pub fn os_build(&self) -> Option<String> {
        let build = self.build?;
        Some(match self.revision {
            Some(revision) => format!("{build}.{revision}"),
            None => build.to_string(),
        })
    }

    /// What the machine is called by its maker: "LENOVO ThinkPad X9-15 Gen 1",
    /// the family if it names the model, else the product number.
    pub fn model(&self) -> Option<String> {
        let model = [&self.family, &self.product]
            .into_iter()
            .flatten()
            .map(|s| s.trim())
            .find(|s| is_meaningful(s));
        let maker = self
            .manufacturer
            .as_deref()
            .map(str::trim)
            .filter(|s| is_meaningful(s));
        match (maker, model) {
            (Some(maker), Some(model)) if model.starts_with(maker) => Some(model.to_string()),
            (Some(maker), Some(model)) => Some(format!("{maker} {model}")),
            (None, Some(model)) => Some(model.to_string()),
            (Some(maker), None) => Some(maker.to_string()),
            (None, None) => None,
        }
    }
}

/// Firmware fills unset SMBIOS strings with placeholders.
fn is_meaningful(s: &str) -> bool {
    const PLACEHOLDERS: [&str; 7] = [
        "to be filled by o.e.m.",
        "system product name",
        "system manufacturer",
        "default string",
        "not applicable",
        "none",
        "o.e.m.",
    ];
    !s.is_empty() && !PLACEHOLDERS.contains(&s.to_ascii_lowercase().as_str())
}

/// The edition's name from the registry's `ProductName`, which says "Windows
/// 10" on Windows 11 too (kept so for compatibility): builds from 22000 on are
/// Windows 11.
pub fn windows_name(product_name: &str, build: Option<u32>) -> String {
    match product_name.strip_prefix("Windows 10") {
        Some(rest) if build.is_some_and(|b| b >= 22000) => format!("Windows 11{rest}"),
        _ => product_name.to_string(),
    }
}

/// Why Windows waits for a restart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartReason {
    /// Windows Update installed updates that take effect at a restart.
    WindowsUpdate,
    /// Windows components (features, servicing stack) were changed.
    ComponentServicing,
}

impl RestartReason {
    pub fn label(self) -> &'static str {
        match self {
            RestartReason::WindowsUpdate => "Windows Update",
            RestartReason::ComponentServicing => "Windows component changes",
        }
    }
}

/// An update in Windows Update's history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledUpdate {
    pub title: String,
    /// FILETIME (UTC).
    pub installed: Option<u64>,
}

/// What Windows Update reports, read once at startup (its history is local and
/// quick) and its pending updates on request (a search takes seconds).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateStatus {
    /// The most recently installed update.
    pub last_installed: Option<InstalledUpdate>,
    /// Titles of updates Windows Update knows of and has not installed, from
    /// its last scan (not searched online); `None` until searched.
    pub pending: Option<Vec<String>>,
}

/// A local calendar date and time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl LocalDateTime {
    /// "2026-12-10".
    pub fn date(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    pub fn with_seconds(&self) -> String {
        format!("{self}:{:02}", self.second)
    }
}

/// "2026-12-10 14:33".
impl fmt::Display for LocalDateTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {:02}:{:02}", self.date(), self.hour, self.minute)
    }
}

/// FILETIME of a Unix time in seconds.
pub fn filetime_of_unix(secs: u64) -> u64 {
    (UNIX_EPOCH_IN_FILETIME_SECS + secs) * FILETIME_PER_SEC
}

/// FILETIME of an OLE automation date (days since 1899-12-30, as COM reports
/// dates); `None` before 1970 or not a number.
pub fn filetime_of_ole_date(days: f64) -> Option<u64> {
    let secs = (days - OLE_DAYS_TO_UNIX) * 86_400.;
    (secs.is_finite() && secs >= 0.).then(|| filetime_of_unix(0) + (secs * 1e7).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_windows_11_by_build() {
        assert_eq!(
            windows_name("Windows 10 Pro", Some(26200)),
            "Windows 11 Pro"
        );
        assert_eq!(
            windows_name("Windows 10 Pro", Some(19045)),
            "Windows 10 Pro"
        );
        assert_eq!(windows_name("Windows 10 Home", None), "Windows 10 Home");
        assert_eq!(
            windows_name("Windows Server 2025 Datacenter", Some(26100)),
            "Windows Server 2025 Datacenter"
        );
    }

    #[test]
    fn builds_with_and_without_revision() {
        let info = SystemInfo {
            build: Some(26200),
            revision: Some(7462),
            ..Default::default()
        };
        assert_eq!(info.os_build().as_deref(), Some("26200.7462"));
        let info = SystemInfo {
            revision: None,
            ..info
        };
        assert_eq!(info.os_build().as_deref(), Some("26200"));
        assert_eq!(SystemInfo::default().os_build(), None);
    }

    #[test]
    fn model_prefers_the_family_and_skips_placeholders() {
        let info = |maker: &str, family: &str, product: &str| SystemInfo {
            manufacturer: Some(maker.into()),
            family: Some(family.into()),
            product: Some(product.into()),
            ..Default::default()
        };
        assert_eq!(
            info("LENOVO", "ThinkPad X9-15 Gen 1", "21Q60025US").model(),
            Some("LENOVO ThinkPad X9-15 Gen 1".into())
        );
        assert_eq!(
            info("Dell Inc.", "", "XPS 13 9340").model(),
            Some("Dell Inc. XPS 13 9340".into())
        );
        assert_eq!(
            info("ASUS", "To be filled by O.E.M.", "System Product Name").model(),
            Some("ASUS".into())
        );
        assert_eq!(
            info(
                "Microsoft Corporation",
                "Surface",
                "Microsoft Corporation Surface Pro"
            )
            .model(),
            Some("Microsoft Corporation Surface".into())
        );
        assert_eq!(
            info("Default string", "Default string", "Default string").model(),
            None
        );
    }

    #[test]
    fn converts_times_to_filetime() {
        let unix = 1_797_431_583;
        let filetime = filetime_of_unix(unix);
        assert_eq!(filetime, 134_419_051_830_000_000);
        let ole = OLE_DAYS_TO_UNIX + unix as f64 / 86_400.;
        let from_ole = filetime_of_ole_date(ole).expect("after 1970");
        // Within a millisecond: a day as an f64 fraction rounds.
        assert!(
            from_ole.abs_diff(filetime) < 10_000,
            "{from_ole} vs {filetime}"
        );
        assert_eq!(filetime_of_ole_date(0.), None);
        assert_eq!(filetime_of_ole_date(f64::NAN), None);
    }

    #[test]
    fn formats_local_date_time() {
        let t = LocalDateTime {
            year: 2026,
            month: 3,
            day: 7,
            hour: 9,
            minute: 5,
            second: 4,
        };
        assert_eq!(t.date(), "2026-03-07");
        assert_eq!(t.to_string(), "2026-03-07 09:05");
        assert_eq!(t.with_seconds(), "2026-03-07 09:05:04");
    }
}
