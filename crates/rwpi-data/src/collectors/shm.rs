//! Shared memory for the RWPI service's answers: a section without a name, which
//! only the service writes; it hands a read-only handle to it to one client
//! process ([`Writer::share_with`]), so no other process can find it, and the
//! client cannot change what the service reads (it reads nothing from it).
//! Which bytes are valid, and when, comes over the pipe, so the section needs no
//! header of its own; data starts at the section's start, page-aligned, so a
//! zero-copy format (rkyv) can be read where it lies.
//!
//! Measured against the pipe alone (`examples/ipc_transport.rs`): ~3× faster
//! for answers of hundreds of KB.

pub use imp::{Reader, Writer};

#[cfg(windows)]
mod imp {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use anyhow::{bail, Context};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_HANDLE_OPTIONS, HANDLE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_READ, FILE_MAP_WRITE,
        MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE};

    fn raw(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    /// A mapped view of a section.
    struct View {
        address: MEMORY_MAPPED_VIEW_ADDRESS,
        size: usize,
    }

    // SAFETY: the view is plain memory; the protocol orders every access to it
    // (the service writes it only while the client waits for an answer, the
    // client reads it only after the answer was announced), and only the owner
    // of the View touches it.
    unsafe impl Send for View {}

    impl View {
        fn map(section: &OwnedHandle, size: usize, write: bool) -> anyhow::Result<Self> {
            let access = if write { FILE_MAP_WRITE } else { FILE_MAP_READ };
            // SAFETY: `section` is a section of at least `size` bytes.
            let address = unsafe { MapViewOfFile(raw(section), access, 0, 0, size) };
            if address.Value.is_null() {
                return Err(windows::core::Error::from_win32()).context("MapViewOfFile failed");
            }
            Ok(Self { address, size })
        }

        fn base(&self) -> *mut u8 {
            self.address.Value.cast()
        }
    }

    impl Drop for View {
        fn drop(&mut self) {
            // SAFETY: mapped in `map`, not used after this.
            let _ = unsafe { UnmapViewOfFile(self.address) };
        }
    }

    /// The service's end of one client's section.
    pub struct Writer {
        section: OwnedHandle,
        view: View,
    }

    impl Writer {
        /// A new section of `capacity` bytes, only in this process so far.
        pub fn create(capacity: usize) -> anyhow::Result<Self> {
            // SAFETY: a pagefile-backed section without a name.
            let section = unsafe {
                CreateFileMappingW(
                    windows::Win32::Foundation::INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    (capacity as u64 >> 32) as u32,
                    capacity as u32,
                    PCWSTR::null(),
                )
            }
            .context("CreateFileMappingW failed")?;
            // SAFETY: a new, valid handle that nothing else owns.
            let section = unsafe { OwnedHandle::from_raw_handle(section.0) };
            let view = View::map(&section, capacity, true)?;
            Ok(Self { section, view })
        }

        pub fn capacity(&self) -> usize {
            self.view.size
        }

        /// Gives process `pid` a read-only handle to the section; returns the
        /// handle's value in that process, for [`Reader::open`] there.
        pub fn share_with(&self, pid: u32) -> anyhow::Result<u64> {
            // SAFETY: OpenProcess has no memory-safety preconditions.
            let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, pid) }
                .context("cannot open the client process")?;
            // SAFETY: a new, valid handle that nothing else owns.
            let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
            let mut target = HANDLE::default();
            // SAFETY: both process handles and the section handle are valid;
            // `target` is a valid out-pointer.
            unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    raw(&self.section),
                    raw(&process),
                    &mut target,
                    FILE_MAP_READ.0,
                    false,
                    DUPLICATE_HANDLE_OPTIONS(0),
                )
            }
            .context("DuplicateHandle failed")?;
            Ok(target.0 as u64)
        }

        /// Writes `parts` one after another from the section's start; returns
        /// how many bytes that is.
        pub fn write(&mut self, parts: &[&[u8]]) -> anyhow::Result<usize> {
            let len: usize = parts.iter().map(|p| p.len()).sum();
            if len > self.capacity() {
                bail!("{len} bytes do not fit {}", self.capacity());
            }
            let mut at = self.view.base();
            for part in parts {
                // SAFETY: the parts fit the view (checked above); the client reads
                // the section only after this answer is announced.
                unsafe {
                    std::ptr::copy_nonoverlapping(part.as_ptr(), at, part.len());
                    at = at.add(part.len());
                }
            }
            Ok(len)
        }
    }

    /// A client's end: a section the service shared with this process.
    pub struct Reader {
        _section: OwnedHandle,
        view: View,
    }

    impl Reader {
        /// Maps the section the service shared as `handle` (a handle value in
        /// this process), `capacity` bytes long.
        pub fn open(handle: u64, capacity: usize) -> anyhow::Result<Self> {
            // SAFETY: the service duplicated this handle into this process for us
            // to own; nothing else in this process uses it.
            let section = unsafe { OwnedHandle::from_raw_handle(handle as *mut _) };
            let view = View::map(&section, capacity, false)?;
            Ok(Self {
                _section: section,
                view,
            })
        }

        /// The first `len` bytes, as the service announced them.
        pub fn read(&self, len: usize) -> anyhow::Result<&[u8]> {
            if len > self.view.size {
                bail!("{len} bytes announced, the section has {}", self.view.size);
            }
            // SAFETY: the view is mapped for `size` bytes, `len` is within it, and
            // the service does not write it until this client asks again.
            Ok(unsafe { std::slice::from_raw_parts(self.view.base(), len) })
        }
    }
}

#[cfg(not(windows))]
mod imp {
    pub struct Writer;
    pub struct Reader;

    impl Writer {
        pub fn create(_capacity: usize) -> anyhow::Result<Self> {
            anyhow::bail!("not supported on this platform")
        }
        pub fn capacity(&self) -> usize {
            0
        }
        pub fn share_with(&self, _pid: u32) -> anyhow::Result<u64> {
            anyhow::bail!("not supported on this platform")
        }
        pub fn write(&mut self, _parts: &[&[u8]]) -> anyhow::Result<usize> {
            anyhow::bail!("not supported on this platform")
        }
    }

    impl Reader {
        pub fn open(_handle: u64, _capacity: usize) -> anyhow::Result<Self> {
            anyhow::bail!("not supported on this platform")
        }
        pub fn read(&self, _len: usize) -> anyhow::Result<&[u8]> {
            anyhow::bail!("not supported on this platform")
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_shared_section_reads_back_what_was_written_aligned_and_read_only() {
        let mut writer = Writer::create(1 << 20).expect("create");
        // Shared with this process: a second, read-only handle to the section.
        let handle = writer.share_with(std::process::id()).expect("share");
        let reader = Reader::open(handle, 1 << 20).expect("open");
        let big: Vec<u8> = (0..1_000_000u32).map(|i| i as u8).collect();
        let len = writer.write(&[b"head", &big]).expect("write");
        assert_eq!(len, 4 + big.len());
        let read = reader.read(len).expect("read");
        assert_eq!(&read[..4], b"head");
        assert_eq!(&read[4..], &big[..]);
        assert_eq!(read.as_ptr() as usize % 4096, 0, "page-aligned");
        assert!(
            writer.write(&[&vec![0; (1 << 20) + 1]]).is_err(),
            "too large"
        );
        assert!(reader.read((1 << 20) + 1).is_err(), "beyond the section");
    }
}
