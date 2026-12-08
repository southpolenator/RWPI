//! Process enumeration shared by collectors.

/// The process whose working set is the memory compression store.
pub const COMPRESSION_PROCESS: &str = "Memory Compression";

#[cfg(windows)]
pub(crate) use imp::{ProcessEntry, ProcessLister};

#[cfg(windows)]
mod imp {
    use std::{mem::size_of, ptr};

    use anyhow::{bail, Context};
    use rwpi_core::memory::ProcessMemory;
    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    use windows::Win32::Foundation::STATUS_INFO_LENGTH_MISMATCH;

    /// `UNICODE_STRING` as embedded in `SYSTEM_PROCESS_INFORMATION`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct UnicodeString {
        length: u16,
        _maximum_length: u16,
        buffer: *const u16,
    }

    /// Leading part of `SYSTEM_PROCESS_INFORMATION`. The public SDK hides most of these
    /// fields as `Reserved*`; this is the well-known layout (stable since Windows 7).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SystemProcessInfo {
        next_entry_offset: u32,
        _number_of_threads: u32,
        working_set_private_size: i64,
        _hard_fault_count: u32,
        _number_of_threads_high_watermark: u32,
        _cycle_time: u64,
        create_time: i64,
        _user_time: i64,
        _kernel_time: i64,
        image_name: UnicodeString,
        _base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
        _handle_count: u32,
        _session_id: u32,
        _unique_process_key: usize,
        _peak_virtual_size: usize,
        _virtual_size: usize,
        page_fault_count: u32,
        _peak_working_set_size: usize,
        working_set_size: usize,
        _quota_peak_paged_pool_usage: usize,
        _quota_paged_pool_usage: usize,
        _quota_peak_non_paged_pool_usage: usize,
        _quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
    }

    #[cfg(target_pointer_width = "64")]
    const _: () = {
        assert!(std::mem::offset_of!(SystemProcessInfo, image_name) == 56);
        assert!(std::mem::offset_of!(SystemProcessInfo, unique_process_id) == 80);
        assert!(std::mem::offset_of!(SystemProcessInfo, working_set_size) == 144);
        assert!(std::mem::offset_of!(SystemProcessInfo, pagefile_usage) == 184);
    };

    /// A process from the system process list.
    pub(crate) struct ProcessEntry {
        pub(crate) memory: ProcessMemory,
        /// Process that created this one. It may have exited and its PID may since
        /// have been reused; compare creation times before trusting it.
        pub(crate) parent_pid: u32,
        /// Creation time in 100 ns units since 1601 (FILETIME).
        pub(crate) create_time: u64,
        /// Page faults so far, hard and soft. A page enters the working set only
        /// through a fault, so an unchanged count means no page was added.
        pub(crate) page_faults: u32,
    }

    /// Lists processes from the system process list; no process handles are needed.
    #[derive(Default)]
    pub(crate) struct ProcessLister {
        /// Reused buffer (u64 for alignment).
        buf: Vec<u64>,
    }

    impl ProcessLister {
        /// All processes except the Idle pseudo-process, including the `Memory Compression`
        /// store.
        pub(crate) fn list(&mut self) -> anyhow::Result<Vec<ProcessMemory>> {
            Ok(self.entries()?.into_iter().map(|e| e.memory).collect())
        }

        /// Like [`list`](Self::list), with process-tree information.
        pub(crate) fn entries(&mut self) -> anyhow::Result<Vec<ProcessEntry>> {
            let buf = &mut self.buf;
            const MAX_ATTEMPTS: usize = 8;
            let mut attempt = 0;
            loop {
                let len =
                    u32::try_from(buf.len() * size_of::<u64>()).context("buffer too large")?;
                let mut needed = 0u32;
                // SAFETY: `buf` is writable for `len` bytes and `needed` is a valid out-pointer.
                let status = unsafe {
                    NtQuerySystemInformation(
                        SystemProcessInformation,
                        buf.as_mut_ptr().cast(),
                        len,
                        &mut needed,
                    )
                };
                attempt += 1;
                if status == STATUS_INFO_LENGTH_MISMATCH && attempt < MAX_ATTEMPTS {
                    // Headroom for processes started between the two calls.
                    let words = (needed as usize).div_ceil(size_of::<u64>()) + 8 * 1024;
                    buf.resize(words, 0);
                    continue;
                }
                status
                    .ok()
                    .context("NtQuerySystemInformation(SystemProcessInformation)")?;
                break;
            }

            let base = buf.as_ptr().cast::<u8>();
            let end = buf.len() * size_of::<u64>();
            let mut processes = Vec::new();
            let mut offset = 0usize;
            loop {
                if offset + size_of::<SystemProcessInfo>() > end {
                    bail!("process list truncated at offset {offset}");
                }
                // SAFETY: the record lies within the buffer (checked above), which the call
                // filled with a chain of SYSTEM_PROCESS_INFORMATION records; read_unaligned
                // has no alignment requirement.
                let info =
                    unsafe { ptr::read_unaligned(base.add(offset).cast::<SystemProcessInfo>()) };
                let pid = info.unique_process_id as u32;
                if pid != 0 {
                    processes.push(ProcessEntry {
                        memory: ProcessMemory {
                            pid,
                            name: image_name(&info.image_name, base, end),
                            private_working_set: info.working_set_private_size.max(0) as u64,
                            working_set: info.working_set_size as u64,
                            private_commit: info.pagefile_usage as u64,
                        },
                        parent_pid: info.inherited_from_unique_process_id as u32,
                        create_time: info.create_time.max(0) as u64,
                        page_faults: info.page_fault_count,
                    });
                }
                if info.next_entry_offset == 0 {
                    break;
                }
                offset += info.next_entry_offset as usize;
            }
            Ok(processes)
        }
    }

    /// Reads an image name that must point into the process-list buffer.
    fn image_name(name: &UnicodeString, base: *const u8, end: usize) -> String {
        let start = (name.buffer as usize).wrapping_sub(base as usize);
        let len = name.length as usize;
        if name.buffer.is_null() || !start.is_multiple_of(2) || start.saturating_add(len) > end {
            return String::from("<unknown>");
        }
        // SAFETY: the string lies entirely within the buffer (checked above) and is
        // 2-byte aligned; the kernel wrote `len` bytes of UTF-16 there.
        let units = unsafe { std::slice::from_raw_parts(name.buffer, len / 2) };
        String::from_utf16_lossy(units)
    }
}
