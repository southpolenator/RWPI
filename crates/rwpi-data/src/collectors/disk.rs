//! Physical disks: activity, description and volumes. Everything works
//! unelevated.
//!
//! Activity comes from the PDH `PhysicalDisk(*)` counters: active time is 100 %
//! minus "% Idle Time", as Task Manager shows it, plus bytes and operations per
//! second, average response time and queue length. Each disk is described once
//! (and again when its PDH instances change, e.g. a USB disk or a new volume):
//! model, bus and removability from `IOCTL_STORAGE_QUERY_PROPERTY`, SSD or HDD
//! from the seek penalty, size from the drive geometry (the handles are opened
//! without access rights, which these queries allow), and its volumes from the
//! volume list and each volume's disk extents. Free space is read with every
//! full sample.

#[cfg(windows)]
pub use imp::DiskCollector;
#[cfg(not(windows))]
pub use stub::DiskCollector;

#[cfg(windows)]
mod imp {
    use std::collections::BTreeMap;
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::time::{Duration, Instant};

    use crate::model::disk::{DiskInfo, DiskKind, DiskSample, DiskUsage, DiskUse, Volume};
    use tracing::debug;
    use windows::core::{w, HSTRING, PCWSTR};
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        BusTypeAta, BusTypeFileBackedVirtual, BusTypeMmc, BusTypeNvme, BusTypeRAID, BusTypeSas,
        BusTypeSata, BusTypeScsi, BusTypeSd, BusTypeUsb, BusTypeVirtual, CreateFileW,
        FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW,
        GetVolumeInformationW, GetVolumePathNamesForVolumeNameW, FILE_FLAGS_AND_ATTRIBUTES,
        FILE_SHARE_READ, FILE_SHARE_WRITE, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
        STORAGE_BUS_TYPE,
    };
    use windows::Win32::System::Ioctl::{
        PropertyStandardQuery, StorageDeviceProperty, StorageDeviceSeekPenaltyProperty,
        DEVICE_SEEK_PENALTY_DESCRIPTOR, DISK_EXTENT, DISK_GEOMETRY_EX,
        IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_DEVICE_DESCRIPTOR,
        STORAGE_PROPERTY_QUERY, VOLUME_DISK_EXTENTS,
    };
    use windows::Win32::System::Performance::{PDH_FMT, PDH_HCOUNTER};
    use windows::Win32::System::IO::DeviceIoControl;

    /// The disk number at the start of a `PhysicalDisk` instance name ("0 C: D:",
    /// "1"); `None` for "_Total" and anything unexpected.
    fn disk_number(instance: &str) -> Option<u32> {
        instance.split_whitespace().next()?.parse().ok()
    }
    use crate::collectors::pdh::{self, read_array};

    const IDLE: PCWSTR = w!(r"\PhysicalDisk(*)\% Idle Time");
    const READ_BYTES: PCWSTR = w!(r"\PhysicalDisk(*)\Disk Read Bytes/sec");
    const WRITE_BYTES: PCWSTR = w!(r"\PhysicalDisk(*)\Disk Write Bytes/sec");
    const READS: PCWSTR = w!(r"\PhysicalDisk(*)\Disk Reads/sec");
    const WRITES: PCWSTR = w!(r"\PhysicalDisk(*)\Disk Writes/sec");
    const RESPONSE: PCWSTR = w!(r"\PhysicalDisk(*)\Avg. Disk sec/Transfer");
    const QUEUE: PCWSTR = w!(r"\PhysicalDisk(*)\Current Disk Queue Length");

    /// Rates over less time than this are mostly noise.
    const MIN_RATE_SPAN: Duration = Duration::from_millis(200);
    /// Rates over more time than this (sampling was paused) would show an average
    /// of the past as current; longer than the slowest update speeds (the
    /// UI's 4 s, the RWPI service's 15 s in the background).
    const MAX_RATE_SPAN: Duration = Duration::from_secs(30);

    struct Counters {
        idle: PDH_HCOUNTER,
        read_bytes: PDH_HCOUNTER,
        write_bytes: PDH_HCOUNTER,
        reads: PDH_HCOUNTER,
        writes: PDH_HCOUNTER,
        response: PDH_HCOUNTER,
        queue: PDH_HCOUNTER,
    }

    pub struct DiskCollector {
        query: pdh::Query,
        counters: Counters,
        collected: Option<Instant>,
        /// The PDH instance names the descriptions were made for, and the
        /// descriptions by disk number.
        described: Vec<String>,
        info: BTreeMap<u32, DiskInfo>,
    }

    impl DiskCollector {
        pub fn new() -> anyhow::Result<Self> {
            let query = pdh::Query::open()?;
            let counters = Counters {
                idle: query.add(IDLE)?,
                read_bytes: query.add(READ_BYTES)?,
                write_bytes: query.add(WRITE_BYTES)?,
                reads: query.add(READS)?,
                writes: query.add(WRITES)?,
                response: query.add(RESPONSE)?,
                queue: query.add(QUEUE)?,
            };
            Ok(Self {
                query,
                counters,
                collected: None,
                described: Vec::new(),
                info: BTreeMap::new(),
            })
        }

        /// Activity since the previous reading (over a fresh 200 ms span the
        /// first time, or after a pause).
        pub fn usage(&mut self) -> anyhow::Result<DiskUsage> {
            Ok(self.read()?.0)
        }

        /// As [`usage`](Self::usage), with each disk's description, volumes and
        /// free space.
        pub fn sample(&mut self) -> anyhow::Result<DiskSample> {
            let (usage, instances) = self.read()?;
            if instances != self.described {
                self.info = describe(&usage);
                self.described = instances;
            }
            for info in self.info.values_mut() {
                for volume in &mut info.volumes {
                    if let Some((size, free)) = space(&volume.path) {
                        volume.size = size;
                        volume.free = free;
                    }
                }
            }
            let disks = usage
                .disks
                .iter()
                .map(|d| (self.info.get(&d.number).cloned(), *d))
                .collect();
            Ok(DiskSample { disks, usage })
        }

        /// The activity and the instance names it came from. A rate PDH could not
        /// compute is measured once more over a fresh span.
        fn read(&mut self) -> anyhow::Result<(DiskUsage, Vec<String>)> {
            match self.try_read() {
                Err(e) if pdh::is_rate_glitch(&e) => {
                    debug!("disk rates not computable, measuring afresh: {e:#}");
                    self.collected = None;
                    self.try_read()
                }
                result => result,
            }
        }

        fn try_read(&mut self) -> anyhow::Result<(DiskUsage, Vec<String>)> {
            let start = match self.collected.filter(|t| t.elapsed() <= MAX_RATE_SPAN) {
                Some(start) => start,
                None => {
                    self.query.collect()?;
                    Instant::now()
                }
            };
            if let Some(left) = MIN_RATE_SPAN.checked_sub(start.elapsed()) {
                std::thread::sleep(left);
            }
            self.query.collect()?;
            self.collected = Some(Instant::now());

            let c = &self.counters;
            let by_disk = |counter| -> anyhow::Result<BTreeMap<u32, f64>> {
                Ok(read_array(counter, PDH_FMT(0))?
                    .into_iter()
                    .filter_map(|(name, value)| Some((disk_number(&name)?, value)))
                    .collect())
            };
            let idle = read_array(c.idle, PDH_FMT(0))?;
            let mut instances: Vec<String> = idle.iter().map(|(name, _)| name.clone()).collect();
            instances.sort();
            let [read_bytes, write_bytes, reads, writes, response, queue] = [
                c.read_bytes,
                c.write_bytes,
                c.reads,
                c.writes,
                c.response,
                c.queue,
            ]
            .map(by_disk);
            let (read_bytes, write_bytes, reads, writes) =
                (read_bytes?, write_bytes?, reads?, writes?);
            let (response, queue) = (response?, queue?);
            let mut disks: Vec<DiskUse> = idle
                .iter()
                .filter_map(|(name, idle)| {
                    let number = disk_number(name)?;
                    let get = |m: &BTreeMap<u32, f64>| m.get(&number).copied().unwrap_or(0.);
                    Some(DiskUse {
                        number,
                        active: (100. - idle).clamp(0., 100.) as f32,
                        read: get(&read_bytes),
                        write: get(&write_bytes),
                        reads: get(&reads),
                        writes: get(&writes),
                        response: get(&response),
                        queue: get(&queue),
                    })
                })
                .collect();
            disks.sort_by_key(|d| d.number);
            Ok((DiskUsage { disks }, instances))
        }
    }

    /// A handle opened without access rights, closed on drop.
    struct Handle(HANDLE);

    impl Handle {
        fn open(path: &str) -> Option<Self> {
            // SAFETY: the path is a valid NUL-terminated string (HSTRING); no
            // security attributes or template.
            let handle = unsafe {
                CreateFileW(
                    &HSTRING::from(path),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            }
            .ok()?;
            Some(Self(handle))
        }

        /// `DeviceIoControl` with `input`, into an 8-byte aligned buffer of
        /// `size` bytes; the bytes returned.
        fn control<I>(&self, code: u32, input: Option<&I>, size: usize) -> Option<Vec<u64>> {
            let mut out = vec![0u64; size.div_ceil(8)];
            let mut returned = 0u32;
            // SAFETY: the handle is open; the input (if any) is a valid `I` and the
            // output buffer holds `out.len() * 8` bytes.
            unsafe {
                DeviceIoControl(
                    self.0,
                    code,
                    input.map(|i| std::ptr::from_ref(i).cast::<c_void>()),
                    input.map_or(0, |_| size_of::<I>() as u32),
                    Some(out.as_mut_ptr().cast()),
                    (out.len() * 8) as u32,
                    Some(&mut returned),
                    None,
                )
            }
            .ok()?;
            Some(out)
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: opened by CreateFileW, closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    fn from_wide(units: &[u16]) -> String {
        let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
        String::from_utf16_lossy(&units[..end])
    }

    /// Describes every disk with activity, and its volumes.
    fn describe(usage: &DiskUsage) -> BTreeMap<u32, DiskInfo> {
        let started = Instant::now();
        let mut info: BTreeMap<u32, DiskInfo> = usage
            .disks
            .iter()
            .map(|d| (d.number, disk_info(d.number)))
            .collect();
        for (disk, volume) in volumes() {
            if let Some(info) = info.get_mut(&disk) {
                info.volumes.push(volume);
            }
        }
        for disk in info.values_mut() {
            disk.volumes.sort_by(|a, b| a.path.cmp(&b.path));
        }
        debug!("described {} disks in {:?}", info.len(), started.elapsed());
        info
    }

    fn disk_info(number: u32) -> DiskInfo {
        let mut info = DiskInfo {
            number,
            ..DiskInfo::default()
        };
        let Some(disk) = Handle::open(&format!(r"\\.\PhysicalDrive{number}")) else {
            return info;
        };
        let query = |property| STORAGE_PROPERTY_QUERY {
            PropertyId: property,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        if let Some(out) = disk.control(
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query(StorageDeviceProperty)),
            1024,
        ) {
            let bytes: Vec<u8> = out.iter().flat_map(|w| w.to_le_bytes()).collect();
            // SAFETY: the buffer is 8-byte aligned and at least as large as the
            // descriptor, which the call filled.
            let d = unsafe { &*out.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
            let text = |offset: u32| -> Option<String> {
                let start = offset as usize;
                if start == 0 || start >= bytes.len() {
                    return None;
                }
                let end = bytes[start..].iter().position(|&b| b == 0)? + start;
                let s = String::from_utf8_lossy(&bytes[start..end])
                    .trim()
                    .to_string();
                (!s.is_empty()).then_some(s)
            };
            info.model = [text(d.VendorIdOffset), text(d.ProductIdOffset)]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            info.bus = bus(d.BusType).map(str::to_string);
            info.removable = d.RemovableMedia;
        }
        if let Some(out) = disk.control(
            IOCTL_STORAGE_QUERY_PROPERTY,
            Some(&query(StorageDeviceSeekPenaltyProperty)),
            size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>(),
        ) {
            // SAFETY: as above.
            let d = unsafe { &*out.as_ptr().cast::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() };
            info.kind = Some(if d.IncursSeekPenalty {
                DiskKind::Hdd
            } else {
                DiskKind::Ssd
            });
        }
        if let Some(out) = disk.control::<()>(
            IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
            None,
            size_of::<DISK_GEOMETRY_EX>() + 256,
        ) {
            // SAFETY: as above.
            let g = unsafe { &*out.as_ptr().cast::<DISK_GEOMETRY_EX>() };
            info.size = g.DiskSize.max(0) as u64;
        }
        info
    }

    fn bus(bus: STORAGE_BUS_TYPE) -> Option<&'static str> {
        [
            (BusTypeNvme, "NVMe"),
            (BusTypeSata, "SATA"),
            (BusTypeAta, "ATA"),
            (BusTypeUsb, "USB"),
            (BusTypeScsi, "SCSI"),
            (BusTypeSas, "SAS"),
            (BusTypeRAID, "RAID"),
            (BusTypeSd, "SD"),
            (BusTypeMmc, "MMC"),
            (BusTypeVirtual, "Virtual"),
            (BusTypeFileBackedVirtual, "Virtual"),
        ]
        .into_iter()
        .find(|(b, _)| *b == bus)
        .map(|(_, name)| name)
    }

    /// Total and free bytes of the volume at `path`.
    fn space(path: &str) -> Option<(u64, u64)> {
        let (mut total, mut free) = (0u64, 0u64);
        // SAFETY: the path is a valid NUL-terminated string; the out-pointers are
        // valid.
        unsafe {
            GetDiskFreeSpaceExW(
                &HSTRING::from(path),
                None,
                Some(&mut total),
                Some(&mut free),
            )
        }
        .ok()?;
        Some((total, free))
    }

    /// Every volume with a drive letter or mount point, with the disk it is on
    /// (the first extent's: volumes spanning disks are rare).
    fn volumes() -> Vec<(u32, Volume)> {
        let mut found = Vec::new();
        let mut name = [0u16; 260];
        // SAFETY: the buffer is writable for its length.
        let Ok(find) = (unsafe { FindFirstVolumeW(&mut name) }) else {
            return found;
        };
        loop {
            let guid = from_wide(&name);
            if let Some(entry) = volume(&guid) {
                found.push(entry);
            }
            // SAFETY: `find` is open; the buffer is writable for its length.
            if unsafe { FindNextVolumeW(find, &mut name) }.is_err() {
                break;
            }
        }
        // SAFETY: opened by FindFirstVolumeW, closed once.
        let _ = unsafe { FindVolumeClose(find) };
        found
    }

    /// `guid` is `\\?\Volume{…}\`.
    fn volume(guid: &str) -> Option<(u32, Volume)> {
        let mut paths = [0u16; 1024];
        let mut length = 0u32;
        // SAFETY: the name is NUL-terminated; the buffer is writable for its
        // length and `length` is a valid out-pointer.
        unsafe {
            GetVolumePathNamesForVolumeNameW(&HSTRING::from(guid), Some(&mut paths), &mut length)
        }
        .ok()?;
        // A list of NUL-terminated paths; the first one names the volume.
        let path = from_wide(&paths);
        if path.is_empty() {
            return None;
        }
        // The volume device itself has no trailing backslash.
        let device = Handle::open(guid.trim_end_matches('\\'))?;
        let out = device.control::<()>(
            IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
            None,
            size_of::<VOLUME_DISK_EXTENTS>() + 8 * size_of::<DISK_EXTENT>(),
        )?;
        // SAFETY: the buffer is 8-byte aligned and holds the structure.
        let extents = unsafe { &*out.as_ptr().cast::<VOLUME_DISK_EXTENTS>() };
        if extents.NumberOfDiskExtents == 0 {
            return None;
        }
        let disk = extents.Extents[0].DiskNumber;
        let (mut label, mut file_system) = ([0u16; 261], [0u16; 261]);
        // SAFETY: the path is NUL-terminated; the buffers are writable for their
        // lengths.
        let _ = unsafe {
            GetVolumeInformationW(
                &HSTRING::from(path.as_str()),
                Some(&mut label),
                None,
                None,
                None,
                Some(&mut file_system),
            )
        };
        let (size, free) = space(&path).unwrap_or_default();
        Some((
            disk,
            Volume {
                path,
                label: from_wide(&label),
                file_system: from_wide(&file_system),
                size,
                free,
            },
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn samples_every_physical_disk_with_its_volumes() {
            let mut collector = DiskCollector::new().expect("collector");
            let started = Instant::now();
            let first = collector.sample().expect("sample");
            eprintln!("first sample {:?}", started.elapsed());
            std::thread::sleep(Duration::from_millis(500));
            let started = Instant::now();
            let usage = collector.usage().expect("usage");
            eprintln!("usage {:?}", started.elapsed());
            std::thread::sleep(Duration::from_millis(500));
            let started = Instant::now();
            let second = collector.sample().expect("sample");
            eprintln!("second sample {:?}", started.elapsed());
            for (info, d) in &second.disks {
                eprintln!("{d:?}\n  {info:?}");
            }
            assert!(!first.disks.is_empty(), "at least the system disk");
            assert_eq!(usage.disks.len(), second.disks.len());
            let windows = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".into());
            assert!(
                second
                    .disks
                    .iter()
                    .any(|(info, _)| info.as_ref().is_some_and(|i| i
                        .volumes
                        .iter()
                        .any(|v| v.path.starts_with(&windows) && v.size > 0))),
                "the system drive is on a listed disk"
            );
        }

        #[test]
        fn parses_instance_names() {
            assert_eq!(disk_number("0 C: D:"), Some(0));
            assert_eq!(disk_number("12"), Some(12));
            assert_eq!(disk_number("_Total"), None);
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::disk::{DiskSample, DiskUsage};

    pub struct DiskCollector;

    impl DiskCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("the disk collector is only available on Windows")
        }

        pub fn usage(&mut self) -> anyhow::Result<DiskUsage> {
            anyhow::bail!("the disk collector is only available on Windows")
        }

        pub fn sample(&mut self) -> anyhow::Result<DiskSample> {
            anyhow::bail!("the disk collector is only available on Windows")
        }
    }
}
