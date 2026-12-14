//! Loaded kernel drivers (and the kernel image itself), as the RAM › Drivers
//! page lists them.
//!
//! Windows reports each driver's image size, not what of it is resident: pages
//! of a driver's code can be paged out, and its allocations are in the pools.
//! So the sizes here do not add up to the System view's "Drivers" figure.

/// A loaded kernel module.
#[derive(
    Debug,
    Clone,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Driver {
    /// File name, e.g. `ACPI.sys`.
    pub name: String,
    /// Where the image was loaded from: a drive path where it could be resolved,
    /// else the path as Windows reports it.
    pub path: String,
    /// Size of the image in memory (virtual), in bytes.
    pub image_size: u64,
    /// Position in the order Windows loaded the modules (the kernel first).
    pub load_order: u16,
    /// Where the image is mapped. Windows reports kernel addresses only to
    /// administrators (`SeDebugPrivilege`); `None` otherwise.
    pub base: Option<u64>,
    /// From the file's version resource; `None` where it has none or the file
    /// cannot be read.
    pub description: Option<String>,
    pub company: Option<String>,
    pub version: Option<String>,
}

impl Driver {
    /// Whether Microsoft made it (Windows' own drivers), by the version
    /// resource's company name.
    pub fn is_microsoft(&self) -> bool {
        self.company
            .as_deref()
            .is_some_and(|c| c.to_ascii_lowercase().starts_with("microsoft"))
    }

    /// Whether the name filter `query` (lower case, trimmed) keeps it: its
    /// name, description, company or path contains it. An empty query keeps
    /// every driver.
    pub fn matches(&self, query: &str) -> bool {
        let has = |text: &str| text.to_lowercase().contains(query);
        query.is_empty()
            || has(&self.name)
            || has(&self.path)
            || self.description.as_deref().is_some_and(has)
            || self.company.as_deref().is_some_and(has)
    }
}

/// The modules loaded at one moment.
#[derive(
    Debug,
    Clone,
    Default,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct DriverList {
    /// In load order.
    pub drivers: Vec<Driver>,
}

impl DriverList {
    /// The images' sizes added up.
    pub fn total_image_size(&self) -> u64 {
        self.drivers.iter().map(|d| d.image_size).sum()
    }

    /// Whether Windows hid the addresses (unelevated).
    pub fn addresses_hidden(&self) -> bool {
        !self.drivers.is_empty() && self.drivers.iter().all(|d| d.base.is_none())
    }

    /// Forgets where the drivers are loaded: the RWPI service hands out no
    /// kernel addresses, which would defeat kernel address randomization.
    pub fn hide_addresses(&mut self) {
        for driver in &mut self.drivers {
            driver.base = None;
        }
    }
}

/// The drive path of a module's image from the path `SystemModuleInformation`
/// reports, given the Windows directory (`C:\Windows`). Windows reports
/// `\SystemRoot\…` for most, `\??\C:\…` or `\\?\C:\…` for some, `\Windows\…`
/// (on the Windows drive) and, rarely, `System32\…` relative to the Windows
/// directory. `\Device\…` paths are left to the caller, which knows the
/// devices; `None` for those and anything else.
pub fn dos_path(reported: &str, windows_dir: &str) -> Option<String> {
    let windows_dir = windows_dir.trim_end_matches('\\');
    let strip = |prefix: &str| {
        reported
            .get(..prefix.len())
            .filter(|p| p.eq_ignore_ascii_case(prefix))
            .map(|_| &reported[prefix.len()..])
    };
    if let Some(rest) = strip(r"\SystemRoot\") {
        return Some(format!(r"{windows_dir}\{rest}"));
    }
    if let Some(rest) = strip(r"\??\").or_else(|| strip(r"\\?\")) {
        return is_drive_path(rest).then(|| rest.to_string());
    }
    if let Some(rest) = strip(r"\Windows\") {
        return Some(format!(r"{windows_dir}\{rest}"));
    }
    if is_drive_path(reported) {
        return Some(reported.to_string());
    }
    if strip(r"System32\").is_some() || strip(r"SysWOW64\").is_some() {
        return Some(format!(r"{windows_dir}\{reported}"));
    }
    None
}

/// `C:\…`.
fn is_drive_path(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reported_paths_resolve_to_drive_paths() {
        let win = r"C:\Windows";
        for (reported, expected) in [
            (
                r"\SystemRoot\system32\ntoskrnl.exe",
                Some(r"C:\Windows\system32\ntoskrnl.exe"),
            ),
            (
                r"\SystemRoot\System32\drivers\ACPI.sys",
                Some(r"C:\Windows\System32\drivers\ACPI.sys"),
            ),
            (
                r"\systemroot\System32\drivers\x.sys",
                Some(r"C:\Windows\System32\drivers\x.sys"),
            ),
            (
                r"\??\C:\Program Files\Vendor\v.sys",
                Some(r"C:\Program Files\Vendor\v.sys"),
            ),
            (r"\\?\D:\drv\d.sys", Some(r"D:\drv\d.sys")),
            (
                r"\Windows\System32\drivers\wd.sys",
                Some(r"C:\Windows\System32\drivers\wd.sys"),
            ),
            (
                r"System32\DRIVERS\y.sys",
                Some(r"C:\Windows\System32\DRIVERS\y.sys"),
            ),
            (r"C:\drivers\z.sys", Some(r"C:\drivers\z.sys")),
            (r"\Device\HarddiskVolume3\a.sys", None),
            (r"\??\UNC\server\a.sys", None),
            ("", None),
        ] {
            assert_eq!(dos_path(reported, win).as_deref(), expected, "{reported}");
        }
        // A trailing separator on the Windows directory makes no difference.
        assert_eq!(
            dos_path(r"\SystemRoot\a.sys", r"C:\Windows\").as_deref(),
            Some(r"C:\Windows\a.sys")
        );
    }

    fn driver(company: Option<&str>, size: u64, base: Option<u64>) -> Driver {
        Driver {
            name: "a.sys".into(),
            path: r"C:\a.sys".into(),
            image_size: size,
            load_order: 0,
            base,
            description: None,
            company: company.map(str::to_string),
            version: None,
        }
    }

    #[test]
    fn microsoft_drivers_are_told_by_company() {
        assert!(driver(Some("Microsoft Corporation"), 0, None).is_microsoft());
        assert!(driver(Some("microsoft corporation"), 0, None).is_microsoft());
        assert!(!driver(Some("Intel Corporation"), 0, None).is_microsoft());
        assert!(!driver(None, 0, None).is_microsoft());
    }

    #[test]
    fn the_filter_looks_at_name_description_company_and_path() {
        let d = Driver {
            name: "ACPI.sys".into(),
            path: r"C:\Windows\System32\drivers\ACPI.sys".into(),
            description: Some("ACPI Driver for NT".into()),
            company: Some("Microsoft Corporation".into()),
            ..driver(None, 0, None)
        };
        for query in ["", "acpi", "for nt", "microsoft", r"drivers\acpi"] {
            assert!(d.matches(query), "{query}");
        }
        assert!(!d.matches("intel"));
    }

    #[test]
    fn totals_and_hidden_addresses() {
        let list = DriverList {
            drivers: vec![driver(None, 100, None), driver(None, 50, None)],
        };
        assert_eq!(list.total_image_size(), 150);
        assert!(list.addresses_hidden());
        let list = DriverList {
            drivers: vec![driver(None, 100, Some(0xFFFF_F800_0000_0000))],
        };
        assert!(!list.addresses_hidden());
        let mut hidden = list.clone();
        hidden.hide_addresses();
        assert!(hidden.addresses_hidden());
        assert!(!DriverList::default().addresses_hidden());
    }
}
