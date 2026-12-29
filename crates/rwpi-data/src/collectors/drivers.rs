//! Loaded kernel drivers: `NtQuerySystemInformation(SystemModuleInformation)`
//! (class 11) for the modules, their files' version resources for what they
//! are. Works unelevated; only administrators (`SeDebugPrivilege`) get the
//! addresses the modules are loaded at.

#[cfg(windows)]
pub use imp::{loaded, DriverFiles};
#[cfg(windows)]
pub(crate) use imp::{modules, windows_dir, FileStamp};

/// Driver files read before; nothing to keep without Windows.
#[cfg(not(windows))]
#[derive(Default)]
pub struct DriverFiles;

#[cfg(not(windows))]
pub fn loaded(_files: &mut DriverFiles) -> anyhow::Result<crate::model::drivers::DriverList> {
    anyhow::bail!("driver list is only available on Windows")
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::mem::size_of;
    use std::time::SystemTime;

    use anyhow::Context;
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SYSTEM_INFORMATION_CLASS,
    };
    use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;
    use windows::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

    use crate::collectors::identity::{nt_to_dos_paths, version_strings};
    use crate::model::drivers::{dos_path, Driver, DriverList};

    /// `SystemModuleInformation`; not named in the public SDK headers.
    const SYSTEM_MODULE_INFORMATION: SYSTEM_INFORMATION_CLASS = SYSTEM_INFORMATION_CLASS(11);

    /// `RTL_PROCESS_MODULE_INFORMATION`, the records of `SystemModuleInformation`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct ModuleRecord {
        _section: usize,
        _mapped_base: usize,
        image_base: usize,
        image_size: u32,
        _flags: u32,
        load_order_index: u16,
        _init_order_index: u16,
        _load_count: u16,
        offset_to_file_name: u16,
        full_path_name: [u8; 256],
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = assert!(size_of::<ModuleRecord>() == 296);

    /// A module as `SystemModuleInformation` reports it.
    pub(crate) struct Module {
        /// 0 when Windows hides kernel addresses (unelevated).
        pub base: u64,
        pub size: u64,
        pub load_order: u16,
        /// As reported: `\SystemRoot\System32\drivers\ACPI.sys`, `\??\C:\…`.
        pub path: String,
        /// The file name within `path`.
        pub name: String,
    }

    /// The loaded kernel modules, in load order (the kernel first).
    pub(crate) fn modules() -> anyhow::Result<Vec<Module>> {
        let mut buf: Vec<u64> = vec![0; 64 * 1024 / size_of::<u64>()];
        loop {
            let bytes = u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
            let mut needed = 0u32;
            // SAFETY: `buf` is writable for `bytes` bytes and `needed` is a valid
            // out-pointer.
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_MODULE_INFORMATION,
                    buf.as_mut_ptr().cast(),
                    bytes,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH && (needed as usize) > bytes as usize {
                buf.resize((needed as usize).div_ceil(size_of::<u64>()) + 512, 0);
                continue;
            }
            status
                .ok()
                .context("NtQuerySystemInformation(SystemModuleInformation)")?;
            break;
        }
        let bytes = buf.len() * size_of::<u64>();
        let base = buf.as_ptr().cast::<u8>();
        // SAFETY: the buffer starts with the module count (ULONG), written by the
        // call; it is at least 8 bytes long.
        let count = unsafe { base.cast::<u32>().read() } as usize;
        // Records start after the count, aligned for their pointers.
        let first = size_of::<usize>();
        let count = count.min(bytes.saturating_sub(first) / size_of::<ModuleRecord>());
        Ok((0..count)
            .map(|i| {
                // SAFETY: record `i` lies within the buffer (`count` is bounded by
                // its length); read_unaligned has no alignment requirement.
                let m = unsafe {
                    base.add(first + i * size_of::<ModuleRecord>())
                        .cast::<ModuleRecord>()
                        .read_unaligned()
                };
                let raw = &m.full_path_name;
                let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                let start = usize::from(m.offset_to_file_name).min(end);
                Module {
                    base: m.image_base as u64,
                    size: u64::from(m.image_size),
                    load_order: m.load_order_index,
                    path: String::from_utf8_lossy(&raw[..end]).into_owned(),
                    name: String::from_utf8_lossy(&raw[start..end]).into_owned(),
                }
            })
            .collect())
    }

    /// What a driver's file says it is: description, company, version.
    type FileInfo = [Option<String>; 3];

    /// The version resources of driver files read before, kept to list again
    /// without opening every file: an entry is used only while its file's size
    /// and last write time are unchanged.
    #[derive(Default)]
    pub struct DriverFiles {
        read: HashMap<String, (FileStamp, FileInfo)>,
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(crate) struct FileStamp {
        len: u64,
        modified: SystemTime,
    }

    impl FileStamp {
        pub(crate) fn of(path: &str) -> Option<Self> {
            let meta = std::fs::metadata(path).ok()?;
            Some(Self {
                len: meta.len(),
                modified: meta.modified().ok()?,
            })
        }
    }

    impl DriverFiles {
        /// The file's version strings, from the cache when the file is
        /// unchanged. Files whose size and time cannot be read are read every
        /// time (and usually cannot be opened either).
        fn info(&mut self, path: &str) -> FileInfo {
            let stamp = FileStamp::of(path);
            if let (Some(stamp), Some((cached, info))) = (stamp, self.read.get(path)) {
                if stamp == *cached {
                    return info.clone();
                }
            }
            let [description, company, version] =
                version_strings(path, ["FileDescription", "CompanyName", "FileVersion"]);
            // "10.0.26100.1 (WinBuild.160101.0800)": the number is enough.
            let version =
                version.map(|v| v.split_whitespace().next().unwrap_or_default().to_string());
            let info = [description, company, version];
            if let Some(stamp) = stamp {
                self.read.insert(path.to_string(), (stamp, info.clone()));
            }
            info
        }
    }

    /// The loaded drivers with their files' descriptions, companies and
    /// versions. The first call reads every driver's version resource (0.4 s
    /// for ~280 drivers, more with endpoint security scanning file opens), so
    /// call it off the UI thread; later calls with the same `files` read only
    /// new or changed files.
    pub fn loaded(files: &mut DriverFiles) -> anyhow::Result<DriverList> {
        let windows_dir = windows_dir()?;
        let nt_to_dos = nt_to_dos_paths();
        let mut drivers: Vec<Driver> = modules()?
            .into_iter()
            .map(|m| {
                let path = dos_path(&m.path, &windows_dir)
                    .or_else(|| nt_to_dos(&m.path))
                    .unwrap_or(m.path);
                let [description, company, version] = files.info(&path);
                Driver {
                    name: m.name,
                    path,
                    image_size: m.size,
                    load_order: m.load_order,
                    base: (m.base != 0).then_some(m.base),
                    description,
                    company,
                    version,
                }
            })
            .collect();
        drivers.sort_by_key(|d| d.load_order);
        // Unloaded drivers' files are not asked for again soon.
        files
            .read
            .retain(|path, _| drivers.iter().any(|d| &d.path == path));
        Ok(DriverList { drivers })
    }

    /// The Windows directory as Windows spells it (`C:\WINDOWS`).
    pub(crate) fn windows_dir() -> anyhow::Result<String> {
        let mut buf = [0u16; 512];
        // SAFETY: `buf` is a valid writable buffer.
        let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut buf)) } as usize;
        anyhow::ensure!(
            len != 0 && len < buf.len(),
            "cannot read the Windows directory"
        );
        Ok(String::from_utf16_lossy(&buf[..len]))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Listing again with the files read before gives what reading every
        /// file afresh gives, without opening the unchanged ones.
        #[test]
        fn reused_file_versions_equal_fresh_ones() {
            let mut files = DriverFiles::default();
            let start = std::time::Instant::now();
            let first = loaded(&mut files).expect("driver list");
            let first_took = start.elapsed();
            let start = std::time::Instant::now();
            let reused = loaded(&mut files).expect("driver list");
            let reused_took = start.elapsed();
            let fresh = loaded(&mut DriverFiles::default()).expect("driver list");
            eprintln!("first {first_took:?}, reusing {reused_took:?}");
            // A driver may load or unload in between: compare those in all three.
            let mut compared = 0;
            for d in &reused.drivers {
                let same = |list: &DriverList| {
                    list.drivers
                        .iter()
                        .find(|f| f.path == d.path && f.load_order == d.load_order)
                        .cloned()
                };
                if let (Some(f), Some(_)) = (same(&fresh), same(&first)) {
                    assert_eq!(d, &f, "{}", d.name);
                    compared += 1;
                }
            }
            assert!(
                compared * 10 >= reused.drivers.len() * 9,
                "{compared} compared"
            );
        }

        /// Lists the live system's drivers: the kernel first, every driver with a
        /// name and size, and nearly all with a drive path and a version
        /// resource.
        #[test]
        fn lists_the_loaded_drivers_with_their_files() {
            let start = std::time::Instant::now();
            let count = modules().expect("modules").len();
            eprintln!("{count} modules listed in {:?}", start.elapsed());
            let start = std::time::Instant::now();
            let list = loaded(&mut DriverFiles::default()).expect("driver list");
            eprintln!(
                "{} drivers, {} bytes of images, addresses hidden: {}, in {:?}",
                list.drivers.len(),
                list.total_image_size(),
                list.addresses_hidden(),
                start.elapsed()
            );
            assert!(list.drivers.len() > 50, "too few drivers");
            let kernel = &list.drivers[0];
            assert!(
                kernel.name.to_ascii_lowercase().starts_with("nt"),
                "the kernel is loaded first, got {}",
                kernel.name
            );
            assert!(list
                .drivers
                .iter()
                .all(|d| !d.name.is_empty() && d.image_size > 0));
            let resolved = list
                .drivers
                .iter()
                .filter(|d| std::path::Path::new(&d.path).is_file())
                .count();
            let described = list
                .drivers
                .iter()
                .filter(|d| d.description.is_some())
                .count();
            for d in list
                .drivers
                .iter()
                .filter(|d| !std::path::Path::new(&d.path).is_file())
            {
                eprintln!("not found: {} ({})", d.name, d.path);
            }
            assert!(
                resolved * 10 >= list.drivers.len() * 9,
                "{resolved} paths found"
            );
            assert!(
                described * 10 >= list.drivers.len() * 8,
                "{described} described"
            );
        }
    }
}
