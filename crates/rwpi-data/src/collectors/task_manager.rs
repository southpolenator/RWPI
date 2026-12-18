//! The machine-wide Task Manager replacement, independent of the RWPI service.

#[derive(Debug, PartialEq, Eq)]
pub enum Status {
    Windows,
    Rwpi,
    Other(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Replace,
    Update,
    Restore,
}

/// Windows appends the original Task Manager command line to this argument.
pub const LAUNCH_ARG: &str = "--task-manager";

#[cfg(windows)]
pub use imp::{apply, running_copy, status};

#[cfg(not(windows))]
pub fn running_copy() -> bool {
    false
}

#[cfg(not(windows))]
pub fn status() -> std::io::Result<Status> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(not(windows))]
pub fn apply(_: Action) -> std::io::Result<()> {
    Err(std::io::ErrorKind::Unsupported.into())
}

#[cfg(any(windows, test))]
fn classify(value: String, command: &str) -> Status {
    if value.eq_ignore_ascii_case(command) {
        Status::Rwpi
    } else {
        Status::Other(value)
    }
}

impl Action {
    pub fn allowed(self, status: &Status) -> bool {
        matches!(
            (self, status),
            (Self::Replace, Status::Windows) | (Self::Restore | Self::Update, Status::Rwpi)
        )
    }
}

#[cfg(windows)]
mod imp {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::{fs, io};

    use windows::core::{w, HSTRING};
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, WIN32_ERROR};
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
    use windows::Win32::System::Registry::{
        RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY, HKEY_LOCAL_MACHINE, REG_SZ,
        RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };

    use super::{classify, Action, Status, LAUNCH_ARG};
    use crate::collectors::service_control;

    // A package update can move the original. The service removes its own
    // folder on uninstall, so keep the two installations independent.
    fn registration() -> Registration {
        Registration {
            root: HKEY_LOCAL_MACHINE,
            key: HSTRING::from(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe",
            ),
            target: service_control::program_files().join(r"RWPI Task Manager\rwpi.exe"),
        }
    }

    struct Registration {
        root: HKEY,
        key: HSTRING,
        target: PathBuf,
    }

    fn check(error: WIN32_ERROR) -> io::Result<()> {
        if error.0 == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(error.0 as i32))
        }
    }

    impl Registration {
        fn command(&self) -> String {
            format!("\"{}\" {LAUNCH_ARG}", self.target.display())
        }

        fn read(&self) -> io::Result<Status> {
            // Maximum Windows command line, including its terminator.
            let mut data = vec![0u16; 32768];
            let mut bytes = size_of_val(data.as_slice()) as u32;
            // SAFETY: both names are terminated and data holds the advertised byte count.
            let result = unsafe {
                RegGetValueW(
                    self.root,
                    &self.key,
                    w!("Debugger"),
                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
                    None,
                    Some(data.as_mut_ptr().cast()),
                    Some(&mut bytes),
                )
            };
            if result == ERROR_FILE_NOT_FOUND {
                return Ok(Status::Windows);
            }
            check(result)?;
            let value = &data[..bytes as usize / 2];
            let value = value.strip_suffix(&[0]).ok_or(io::ErrorKind::InvalidData)?;
            if !bytes.is_multiple_of(2) || value.contains(&0) || value.is_empty() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(classify(String::from_utf16_lossy(value), &self.command()))
        }

        fn write(&self, action: Action) -> io::Result<()> {
            // Check again after the prompt and file copy, just before changing the value.
            if !action.allowed(&self.read()?) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            match action {
                Action::Replace => {
                    let data: Vec<u16> = self.command().encode_utf16().chain([0]).collect();
                    // SAFETY: names and data are terminated and live for the call.
                    check(unsafe {
                        RegSetKeyValueW(
                            self.root,
                            &self.key,
                            w!("Debugger"),
                            REG_SZ.0,
                            Some(data.as_ptr().cast()),
                            size_of_val(data.as_slice()) as u32,
                        )
                    })
                }
                Action::Restore => {
                    // SAFETY: both names are terminated. Leave all other values intact.
                    check(unsafe { RegDeleteKeyValueW(self.root, &self.key, w!("Debugger")) })
                }
                Action::Update => Ok(()),
            }
        }
    }

    pub fn status() -> io::Result<Status> {
        registration().read()
    }

    /// Updating only makes sense from a separate build of the app.
    pub fn running_copy() -> bool {
        std::env::current_exe().is_ok_and(|path| path == registration().target)
    }

    // Publish a complete file even if copying fails part way through.
    fn publish(source: &Path, target: &Path) -> io::Result<()> {
        if source == target {
            return Ok(());
        }
        let mut input = fs::File::open(source)?;
        let temp = target.with_extension(format!("{}.tmp", std::process::id()));
        let mut out = fs::File::create_new(&temp)?;
        let result = io::copy(&mut input, &mut out);
        drop(out);
        let result = result.and_then(|_| fs::rename(&temp, target));
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result
    }

    /// Called by an elevated copy of RWPI. No path comes from the caller.
    pub fn apply(action: Action) -> io::Result<()> {
        let registration = registration();
        registration.apply(action, &std::env::current_exe()?)
    }

    impl Registration {
        fn apply(&self, action: Action, source: &Path) -> io::Result<()> {
            if !action.allowed(&self.read()?) {
                return Err(io::ErrorKind::AlreadyExists.into());
            }
            let target = &self.target;
            let dir = target
                .parent()
                .expect("the installed executable has a directory");
            let service = dir.join(service_control::PROGRAM);
            if action == Action::Restore {
                self.write(action)?;
                // Restoration must work even if this process is the running copy.
                if normal_directory(dir).unwrap_or(false) {
                    let _ = fs::remove_file(target);
                    let _ = fs::remove_file(service);
                    let _ = fs::remove_dir(dir);
                }
                return Ok(());
            }

            fs::create_dir_all(dir)?;
            if !normal_directory(dir)? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let companion = source.with_file_name(service_control::PROGRAM);
            if companion.try_exists()? {
                publish(&companion, &service)?;
            }
            publish(source, target)?;
            self.write(action)
        }
    }

    fn normal_directory(dir: &Path) -> io::Result<bool> {
        match fs::symlink_metadata(dir) {
            Ok(meta) => {
                Ok(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows::Win32::System::Registry::{RegDeleteKeyW, HKEY_CURRENT_USER};

        #[test]
        fn round_trip_in_a_private_user_key() -> io::Result<()> {
            let id = format!("RWPI-test-{}", std::process::id());
            let dir = std::env::temp_dir().join(&id);
            fs::create_dir(&dir)?;
            let source = dir.join("source.exe");
            let test = Registration {
                root: HKEY_CURRENT_USER,
                key: HSTRING::from(format!(r"Software\{id}")),
                target: dir.join(r"Test folder\rwpi.exe"),
            };
            assert_eq!(test.read()?, Status::Windows);
            assert!(test.apply(Action::Replace, &source).is_err());
            assert_eq!(test.read()?, Status::Windows);
            fs::write(&source, "first")?;
            test.apply(Action::Replace, &source)?;
            assert_eq!(test.read()?, Status::Rwpi);
            assert_eq!(fs::read_to_string(&test.target)?, "first");
            assert!(test.apply(Action::Replace, &source).is_err());
            fs::write(&source, "second")?;
            test.apply(Action::Update, &source)?;
            assert_eq!(fs::read_to_string(&test.target)?, "second");

            // Simulate a different app taking over while Settings was open.
            let other = Registration {
                target: dir.join("other.exe"),
                key: test.key.clone(),
                root: test.root,
            };
            test.write(Action::Restore)?;
            other.write(Action::Replace)?;
            assert_eq!(test.read()?, Status::Other(other.command()));
            assert!(test.apply(Action::Restore, &source).is_err());
            assert!(test.apply(Action::Replace, &source).is_err());
            assert_eq!(other.read()?, Status::Rwpi);
            other.write(Action::Restore)?;
            test.write(Action::Replace)?;
            test.apply(Action::Restore, &source)?;
            assert_eq!(test.read()?, Status::Windows);
            assert!(!test.target.try_exists()?);
            fs::remove_file(source)?;
            fs::remove_dir(dir)?;
            // SAFETY: the private test key's name is alive and terminated.
            check(unsafe { RegDeleteKeyW(test.root, &test.key) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_registered_command_belongs_to_us() {
        let ours = r#""C:\Program Files\RWPI Task Manager\rwpi.exe" --task-manager"#;
        assert_eq!(classify(ours.to_uppercase(), ours), Status::Rwpi);
        for other in [
            r#""D:\rwpi.exe" --task-manager"#,
            "another.exe",
            &format!("{ours} extra"),
        ] {
            let state = classify(other.into(), ours);
            assert_eq!(state, Status::Other(other.into()));
            for action in [Action::Replace, Action::Update, Action::Restore] {
                assert!(!action.allowed(&state));
            }
        }
    }

    #[test]
    fn actions_require_the_expected_owner() {
        assert!(Action::Replace.allowed(&Status::Windows));
        assert!(!Action::Replace.allowed(&Status::Rwpi));
        for action in [Action::Restore, Action::Update] {
            assert!(action.allowed(&Status::Rwpi));
            assert!(!action.allowed(&Status::Windows));
        }
    }
}
