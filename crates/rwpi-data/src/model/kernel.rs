//! The kernel's own memory, by pool tag and by driver (RAM › Pools and
//! RAM › Drivers).
//!
//! What can be known, and how exactly:
//!
//! - **Pool use by tag** (`SystemPoolTagInformation`, unelevated): bytes
//!   allocated per 4-letter tag, paged and non-paged. Non-paged pool never
//!   leaves RAM, so its bytes are RAM. Paged pool can be paged out: its bytes
//!   are allocated, not resident.
//! - **Who allocates a tag**: Windows does not say. A driver passes its tags to
//!   the allocator as constants, so its file contains them; a tag found in one
//!   driver's file is that driver's (how Microsoft suggests finding owners).
//!   Preferably as the constant of an instruction (`mov r8d, 'tag'`): any four
//!   bytes also occur by chance in large files.
//!   Kernel object types use the first four letters of their type name
//!   (`Thre`ad, `Toke`n), found in many files' strings: those are the kernel's
//!   ([`describe`]).
//! - **Physical pages** (elevated, [`KernelPages`]): what every page of RAM is
//!   used for, which pages hold each driver's image, and which pages of paged
//!   pool belong to each large allocation (a page or more). Small paged
//!   allocations share pages, so their residency is not known per tag.

use std::collections::HashMap;

use super::drivers::{Driver, DriverList};

/// One pool tag's use at one moment.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Default,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct PoolTag {
    /// The four bytes as in memory: `b"Thre"`.
    pub tag: [u8; 4],
    /// Bytes allocated in paged pool.
    pub paged: u64,
    /// Allocations in paged pool not freed yet.
    pub paged_allocations: u64,
    /// Bytes allocated in non-paged pool (in RAM).
    pub nonpaged: u64,
    pub nonpaged_allocations: u64,
}

impl PoolTag {
    pub fn total(&self) -> u64 {
        self.paged + self.nonpaged
    }

    pub fn allocations(&self) -> u64 {
        self.paged_allocations + self.nonpaged_allocations
    }

    /// The tag as text; bytes that are not printable as `?`.
    pub fn name(&self) -> String {
        tag_name(self.tag)
    }
}

/// `tag` as text; bytes that are not printable as `?`.
pub fn tag_name(tag: [u8; 4]) -> String {
    tag.iter()
        .map(|&b| {
            if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '?'
            }
        })
        .collect()
}

/// What a physical page is used for: `MMPFN_IDENTITY`'s use, the order RAMMap
/// lists them in.
pub const PAGE_USES: [&str; 12] = [
    "Process private",
    "Mapped file",
    "Shareable",
    "Page table",
    "Paged pool",
    "Non-paged pool",
    "System PTE",
    "Session private",
    "Metafile",
    "AWE",
    "Driver locked",
    "Kernel stack",
];

/// Index of [`PAGE_USES`]' "Page table".
pub const USE_PAGE_TABLE: u8 = 3;
/// Index of [`PAGE_USES`]' "Paged pool".
pub const USE_PAGED_POOL: u8 = 4;
/// Index of [`PAGE_USES`]' "Non-paged pool".
pub const USE_NONPAGED_POOL: u8 = 5;
/// Index of [`PAGE_USES`]' "System PTE": driver images, kernel stacks of
/// some threads, mappings the kernel makes.
pub const USE_SYSTEM_PTE: u8 = 6;
/// Index of [`PAGE_USES`]' "Driver locked".
pub const USE_DRIVER_LOCKED: u8 = 10;
/// Index of [`PAGE_USES`]' "Kernel stack".
pub const USE_KERNEL_STACK: u8 = 11;

/// Pages of one use, by the list they are on, in bytes.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct UsePages {
    /// Index into [`PAGE_USES`].
    pub page_use: u8,
    /// In a working set or otherwise in use.
    pub active: u64,
    pub standby: u64,
    pub modified: u64,
    /// Transition, free, zeroed, bad.
    pub other: u64,
}

impl UsePages {
    /// Its name; uses past [`PAGE_USES`] have none (RAMMap does not list
    /// them).
    pub fn label(&self) -> &'static str {
        PAGE_USES
            .get(usize::from(self.page_use))
            .copied()
            .unwrap_or("Other")
    }
}

/// RAM holding one driver's image (its code and data as loaded).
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
pub struct ImagePages {
    /// The module's load order (`Driver::load_order`) and file name, which
    /// together identify it in a driver list read at about the same time.
    pub load_order: u16,
    pub name: String,
    /// Bytes of the image in RAM.
    pub resident: u64,
}

/// One tag's large allocations (a page or more, `SystemBigPoolInformation`)
/// and the RAM their pages are in.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct BigPoolTag {
    pub tag: [u8; 4],
    /// Bytes of large paged allocations, each in whole pages.
    pub paged_allocated: u64,
    /// Of them, bytes in RAM.
    pub paged_resident: u64,
    /// Bytes of large non-paged allocations, each in whole pages (all in RAM).
    pub nonpaged_allocated: u64,
}

/// What the physical page database says about the kernel's RAM (elevated).
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct KernelPages {
    /// Physical pages Windows manages, in bytes.
    pub total: u64,
    /// Every use with pages, in [`PAGE_USES`] order.
    pub uses: Vec<UsePages>,
    /// Every driver image with pages in RAM.
    pub images: Vec<ImagePages>,
    /// Every tag with large allocations.
    pub big_pool: Vec<BigPoolTag>,
    /// How long reading the page database took, in milliseconds.
    pub took_ms: u64,
}

impl KernelPages {
    /// Active bytes of `page_use`.
    pub fn active(&self, page_use: u8) -> u64 {
        self.uses
            .iter()
            .find(|u| u.page_use == page_use)
            .map_or(0, |u| u.active)
    }

    /// Active bytes of uses past the named ones ([`PAGE_USES`]). Measured:
    /// one, ~22 MB, its pages at kernel addresses outside the drivers' images;
    /// what it is is not known.
    pub fn other_active(&self) -> u64 {
        self.uses
            .iter()
            .filter(|u| usize::from(u.page_use) >= PAGE_USES.len())
            .map(|u| u.active)
            .sum()
    }

    /// Bytes of driver images in RAM.
    pub fn images_resident(&self) -> u64 {
        self.images.iter().map(|i| i.resident).sum()
    }
}

/// The kernel's memory at one moment: the drivers, pool use by tag, which
/// drivers' files contain each tag, and (elevated) the physical pages.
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
pub struct KernelMemory {
    pub drivers: DriverList,
    pub tags: Vec<PoolTag>,
    /// For each of `tags`, the load orders of the drivers whose file contains
    /// it as the constant of an instruction (how code passes a tag), or, where
    /// no file does, anywhere; `None` where it was not searched for (no driver
    /// file could be read).
    pub found_in: Vec<Option<Vec<u16>>>,
    /// For each of `tags`, whether `found_in` are files with it in code
    /// (missing: anywhere).
    pub found_in_code: Vec<bool>,
    /// Load orders of the drivers whose file could not be read (endpoint
    /// security may refuse it; crash-dump copies have none): their tags are
    /// not found in them.
    pub unreadable: Vec<u16>,
    /// Windows' own pool totals (`GetPerformanceInfo`): paged pool committed
    /// (in RAM or paged out; more than the tags add up to: pages hold free
    /// space between allocations), non-paged pool, in bytes.
    pub paged_total: u64,
    pub nonpaged_total: u64,
    /// Elevated (or through the service) only.
    pub pages: Option<KernelPages>,
    /// Why there are no `pages`.
    pub pages_missing: Option<String>,
}

/// Who allocates a pool tag, as far as can be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Owner<'a> {
    /// Found in this driver's file only, as an instruction's constant; or a
    /// kernel object type's.
    Driver(&'a Driver),
    /// Found in this driver's file only, and only as bytes, not as an
    /// instruction's constant: a table of tags, or chance. Not charged to it.
    Likely(&'a Driver),
    /// Found in several drivers' files, all of one company's (not Microsoft:
    /// Windows' drivers share generic tags).
    Company {
        company: &'a str,
        drivers: Vec<&'a Driver>,
    },
    /// Found in several drivers' files of different companies.
    Several(Vec<&'a Driver>),
    /// In no loaded driver's file (made up at run time, or the owner's file
    /// could not be read).
    NotFound,
    /// Not searched for.
    Unknown,
}

impl Owner<'_> {
    /// The single driver it is charged to on the Drivers page.
    pub fn driver(&self) -> Option<&Driver> {
        match self {
            Owner::Driver(d) => Some(d),
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Owner::Driver(d) => d.name.clone(),
            Owner::Likely(d) => format!("{}?", d.name),
            Owner::Company { company, drivers } => {
                format!("{company} ({} drivers)", drivers.len())
            }
            Owner::Several(drivers) if drivers.len() <= 3 => {
                let names: Vec<&str> = drivers.iter().map(|d| d.name.as_str()).collect();
                match names.split_last() {
                    Some((last, [])) => (*last).to_string(),
                    Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
                    None => String::new(),
                }
            }
            Owner::Several(drivers) => format!("{} drivers", drivers.len()),
            Owner::NotFound => "Not found".into(),
            Owner::Unknown => "Not searched".into(),
        }
    }
}

/// A tag as the Pools page shows it.
#[derive(Debug, Clone)]
pub struct TagRow<'a> {
    pub tag: &'a PoolTag,
    pub owner: Owner<'a>,
    pub description: Option<&'static str>,
    /// The owner was found from the tag as an instruction's constant, not
    /// just as bytes somewhere in a file.
    pub in_code: bool,
    /// Large paged allocations (`None` unelevated).
    pub big: Option<BigPoolTag>,
}

impl TagRow<'_> {
    /// Bytes certainly in RAM: non-paged pool, and (elevated) the resident
    /// pages of large paged allocations.
    pub fn in_ram(&self) -> u64 {
        self.tag.nonpaged + self.big.map_or(0, |b| b.paged_resident)
    }

    /// Paged bytes whose residency is not known: all paged pool unelevated,
    /// the small allocations elevated.
    pub fn paged_unknown(&self) -> u64 {
        self.tag
            .paged
            .saturating_sub(self.big.map_or(0, |b| b.paged_allocated))
    }
}

/// A driver as the Drivers page shows it: what it holds in RAM.
#[derive(Debug, Clone, Copy)]
pub struct DriverRow<'a> {
    pub driver: &'a Driver,
    /// Its image's bytes in RAM (`None` unelevated).
    pub image_resident: Option<u64>,
    /// Pool of the tags charged to it.
    pub nonpaged: u64,
    pub paged: u64,
    /// Of `paged`, large allocations in RAM (`None` unelevated).
    pub paged_resident: Option<u64>,
    /// Large paged allocations (`None` unelevated).
    pub paged_big: Option<u64>,
    pub tags: usize,
}

impl DriverRow<'_> {
    /// Bytes certainly in RAM: non-paged pool, and elevated its image and the
    /// resident pages of its large paged allocations.
    pub fn in_ram(&self) -> u64 {
        self.nonpaged + self.image_resident.unwrap_or(0) + self.paged_resident.unwrap_or(0)
    }

    /// Paged bytes whose residency is not known.
    pub fn paged_unknown(&self) -> u64 {
        self.paged.saturating_sub(self.paged_big.unwrap_or(0))
    }
}

/// Pool not charged to a single driver (tags in several drivers' files, or in
/// none).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unattributed {
    pub nonpaged: u64,
    pub paged: u64,
    pub tags: usize,
}

impl KernelMemory {
    /// The kernel image (loaded first).
    fn kernel(&self) -> Option<&Driver> {
        self.drivers.drivers.iter().find(|d| d.load_order == 0)
    }

    fn by_load_order(&self) -> HashMap<u16, &Driver> {
        self.drivers
            .drivers
            .iter()
            .map(|d| (d.load_order, d))
            .collect()
    }

    fn big_by_tag(&self) -> Option<HashMap<[u8; 4], BigPoolTag>> {
        self.pages
            .as_ref()
            .map(|p| p.big_pool.iter().map(|b| (b.tag, *b)).collect())
    }

    /// Every tag with its owner and description, in `tags` order.
    pub fn tag_rows(&self) -> Vec<TagRow<'_>> {
        let drivers = self.by_load_order();
        let kernel = self.kernel();
        let big = self.big_by_tag();
        self.tags
            .iter()
            .enumerate()
            .map(|(i, tag)| {
                let known = describe(tag.tag);
                let found = self.found_in.get(i).and_then(Option::as_deref);
                let owner = match (known, kernel) {
                    (Some(k), Some(kernel)) if k.kernel => Owner::Driver(kernel),
                    _ => match owner(found, &drivers) {
                        // Bytes anywhere in one file: not enough to charge it.
                        Owner::Driver(d)
                            if !self.found_in_code.get(i).copied().unwrap_or(false) =>
                        {
                            Owner::Likely(d)
                        }
                        owner => owner,
                    },
                };
                TagRow {
                    tag,
                    owner,
                    description: known.map(|k| k.description),
                    in_code: self.found_in_code.get(i).copied().unwrap_or(false),
                    big: big
                        .as_ref()
                        .map(|b| b.get(&tag.tag).copied().unwrap_or_default()),
                }
            })
            .collect()
    }

    /// Every driver with the pool of the tags charged to it alone and
    /// (elevated) its image in RAM, in load order; and the pool charged to no
    /// single driver.
    pub fn driver_rows(&self) -> (Vec<DriverRow<'_>>, Unattributed) {
        let elevated = self.pages.is_some();
        let images: HashMap<(u16, &str), u64> = self
            .pages
            .iter()
            .flat_map(|p| &p.images)
            .map(|i| ((i.load_order, i.name.as_str()), i.resident))
            .collect();
        let mut rows: Vec<DriverRow<'_>> = self
            .drivers
            .drivers
            .iter()
            .map(|driver| DriverRow {
                driver,
                image_resident: elevated.then(|| {
                    images
                        .get(&(driver.load_order, driver.name.as_str()))
                        .copied()
                        .unwrap_or(0)
                }),
                nonpaged: 0,
                paged: 0,
                paged_resident: elevated.then_some(0),
                paged_big: elevated.then_some(0),
                tags: 0,
            })
            .collect();
        let index: HashMap<u16, usize> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| (r.driver.load_order, i))
            .collect();
        let mut rest = Unattributed::default();
        for tag in self.tag_rows() {
            let row = tag
                .owner
                .driver()
                .and_then(|d| index.get(&d.load_order))
                .map(|&i| &mut rows[i]);
            match row {
                Some(row) => {
                    row.nonpaged += tag.tag.nonpaged;
                    row.paged += tag.tag.paged;
                    if let (Some(r), Some(b)) = (row.paged_resident.as_mut(), tag.big) {
                        *r += b.paged_resident;
                    }
                    if let (Some(a), Some(b)) = (row.paged_big.as_mut(), tag.big) {
                        *a += b.paged_allocated;
                    }
                    row.tags += 1;
                }
                None => {
                    rest.nonpaged += tag.tag.nonpaged;
                    rest.paged += tag.tag.paged;
                    rest.tags += 1;
                }
            }
        }
        (rows, rest)
    }

    /// Names of the drivers whose file could not be read.
    pub fn unreadable_names(&self) -> Vec<&str> {
        self.drivers
            .drivers
            .iter()
            .filter(|d| self.unreadable.contains(&d.load_order))
            .map(|d| d.name.as_str())
            .collect()
    }

    /// The tags' bytes added up: paged, non-paged.
    pub fn tag_totals(&self) -> (u64, u64) {
        self.tags
            .iter()
            .fold((0, 0), |(p, n), t| (p + t.paged, n + t.nonpaged))
    }
}

/// The owner of a tag found in the files of `found` (load orders).
fn owner<'a>(found: Option<&[u16]>, drivers: &HashMap<u16, &'a Driver>) -> Owner<'a> {
    let Some(found) = found else {
        return Owner::Unknown;
    };
    let files: Vec<&Driver> = found
        .iter()
        .filter_map(|o| drivers.get(o).copied())
        .collect();
    let (first, rest) = match files.as_slice() {
        [] => return Owner::NotFound,
        [one] => return Owner::Driver(one),
        [first, rest @ ..] => (*first, rest),
    };
    let company = first.company.as_deref().filter(|_| !first.is_microsoft());
    match company {
        Some(c) if rest.iter().all(|d| d.company.as_deref() == Some(c)) => Owner::Company {
            company: c,
            drivers: files,
        },
        _ => Owner::Several(files),
    }
}

/// What is known about a tag without looking at files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownTag {
    pub description: &'static str,
    /// Allocated by the kernel itself (`ntoskrnl.exe`), whatever files contain
    /// the bytes.
    pub kernel: bool,
}

/// A description of well-known tags. Windows ships none (the WDK's
/// `pooltag.txt` has them); these are the kernel's object types, whose tag is
/// the first four letters of the type's name, and a few of the kernel's
/// largest allocators.
pub fn describe(tag: [u8; 4]) -> Option<KnownTag> {
    let kernel = |description| {
        Some(KnownTag {
            description,
            kernel: true,
        })
    };
    match &tag {
        // Object types: the type name's first four letters.
        b"Thre" => kernel("Thread objects"),
        b"Proc" => kernel("Process objects"),
        b"Toke" => kernel("Security token objects"),
        b"File" => kernel("File objects"),
        b"Even" => kernel("Event objects"),
        b"Muta" => kernel("Mutex (mutant) objects"),
        b"Sema" => kernel("Semaphore objects"),
        b"Time" => kernel("Timer objects"),
        b"Key " => kernel("Registry key objects"),
        b"Sect" => kernel("Section objects"),
        b"Driv" => kernel("Driver objects"),
        b"Devi" => kernel("Device objects"),
        b"Job " => kernel("Job objects"),
        b"Symb" => kernel("Symbolic link objects"),
        b"Dire" => kernel("Object directory objects"),
        b"Desk" => kernel("Desktop objects"),
        b"Wind" => kernel("Window station objects"),
        b"IoCo" => kernel("I/O completion objects"),
        b"Wait" => kernel("Wait completion packet objects"),
        // The memory manager, object manager, I/O and cache manager.
        b"MmSt" => kernel("Prototype page tables of mapped files"),
        b"MmCa" => kernel("Control areas of mapped files"),
        b"ObNm" => kernel("Object names"),
        b"Vad " | b"VadS" | b"VadF" => {
            kernel("Virtual address descriptors (process address space)")
        }
        b"Irp " => kernel("I/O request packets"),
        b"Mdl " => kernel("Memory descriptor lists"),
        b"CcSc" => kernel("Cache manager: shared cache maps"),
        b"EtwB" => kernel("Event tracing buffers"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn driver(name: &str, load_order: u16, company: Option<&str>) -> Driver {
        Driver {
            name: name.into(),
            path: format!(r"C:\{name}"),
            image_size: 4096,
            load_order,
            base: None,
            description: None,
            company: company.map(str::to_string),
            version: None,
        }
    }

    fn tag(tag: &[u8; 4], paged: u64, nonpaged: u64) -> PoolTag {
        PoolTag {
            tag: *tag,
            paged,
            nonpaged,
            ..Default::default()
        }
    }

    fn memory() -> KernelMemory {
        KernelMemory {
            drivers: DriverList {
                drivers: vec![
                    driver("ntoskrnl.exe", 0, Some("Microsoft Corporation")),
                    driver("Ntfs.sys", 1, Some("Microsoft Corporation")),
                    driver("csagent.sys", 2, Some("CrowdStrike, Inc.")),
                    driver("csfirmware.sys", 3, Some("CrowdStrike, Inc.")),
                    driver("acpi.sys", 4, Some("Microsoft Corporation")),
                ],
            },
            tags: vec![
                tag(b"NtfF", 100, 10),
                tag(b"ST00", 50, 0),
                tag(b"Thre", 0, 40),
                tag(b"Gen ", 7, 3),
                tag(b"Zzzz", 1, 1),
                tag(b"Unkn", 2, 2),
            ],
            found_in: vec![
                Some(vec![1]),
                Some(vec![2, 3]),
                // A kernel object type: in many files, the kernel's.
                Some(vec![1, 2, 4]),
                Some(vec![0, 1, 2]),
                Some(vec![]),
                None,
            ],
            found_in_code: vec![true, true, false, true, false, false],
            ..Default::default()
        }
    }

    #[test]
    fn owners_from_the_files_that_contain_a_tag() {
        let m = memory();
        let rows = m.tag_rows();
        let labels: Vec<String> = rows.iter().map(|r| r.owner.label()).collect();
        assert_eq!(
            labels,
            [
                "Ntfs.sys",
                "CrowdStrike, Inc. (2 drivers)",
                "ntoskrnl.exe",
                "ntoskrnl.exe, Ntfs.sys or csagent.sys",
                "Not found",
                "Not searched"
            ]
        );
        assert_eq!(rows[2].description, Some("Thread objects"));
    }

    #[test]
    fn a_tag_found_only_as_bytes_is_not_charged() {
        let m = KernelMemory {
            found_in_code: vec![false, true, false, true, false, false],
            ..memory()
        };
        let rows = m.tag_rows();
        assert_eq!(rows[0].owner, Owner::Likely(&m.drivers.drivers[1]));
        assert_eq!(rows[0].owner.label(), "Ntfs.sys?");
        // The kernel's object types need no code evidence.
        assert_eq!(rows[2].owner.label(), "ntoskrnl.exe");
        let (drivers, rest) = m.driver_rows();
        assert_eq!(drivers[1].tags, 0);
        assert_eq!(rest.paged, 160);
    }

    #[test]
    fn microsoft_drivers_sharing_a_tag_are_not_a_company() {
        let m = KernelMemory {
            found_in: vec![Some(vec![1, 4])],
            found_in_code: vec![true],
            tags: vec![tag(b"Gen2", 1, 1)],
            ..memory()
        };
        let rows = m.tag_rows();
        assert!(matches!(&rows[0].owner, Owner::Several(d) if d.len() == 2));
        assert_eq!(rows[0].owner.label(), "Ntfs.sys or acpi.sys");
    }

    #[test]
    fn drivers_get_only_the_tags_they_alone_contain() {
        let m = memory();
        let (rows, rest) = m.driver_rows();
        let ntfs = rows.iter().find(|r| r.driver.name == "Ntfs.sys").unwrap();
        assert_eq!((ntfs.paged, ntfs.nonpaged, ntfs.tags), (100, 10, 1));
        let kernel = &rows[0];
        assert_eq!((kernel.paged, kernel.nonpaged), (0, 40));
        // Unelevated: no image or residency figures, only non-paged is RAM.
        assert_eq!(kernel.image_resident, None);
        assert_eq!(ntfs.in_ram(), 10);
        assert_eq!(ntfs.paged_unknown(), 100);
        // CrowdStrike's two-driver tag, the generic one, the one not found and
        // the one not searched.
        assert_eq!(
            rest,
            Unattributed {
                nonpaged: 6,
                paged: 60,
                tags: 4
            }
        );
        // Everything is counted once.
        let (paged, nonpaged) = m.tag_totals();
        let rows_paged: u64 = rows.iter().map(|r| r.paged).sum();
        let rows_nonpaged: u64 = rows.iter().map(|r| r.nonpaged).sum();
        assert_eq!(rows_paged + rest.paged, paged);
        assert_eq!(rows_nonpaged + rest.nonpaged, nonpaged);
    }

    #[test]
    fn elevated_adds_images_and_resident_large_allocations() {
        let m = KernelMemory {
            pages: Some(KernelPages {
                images: vec![
                    ImagePages {
                        load_order: 1,
                        name: "Ntfs.sys".into(),
                        resident: 3000,
                    },
                    // Another module at that place in the order: not Ntfs.
                    ImagePages {
                        load_order: 4,
                        name: "other.sys".into(),
                        resident: 99,
                    },
                ],
                big_pool: vec![BigPoolTag {
                    tag: *b"NtfF",
                    paged_allocated: 80,
                    paged_resident: 30,
                    nonpaged_allocated: 0,
                }],
                ..Default::default()
            }),
            ..memory()
        };
        let (rows, _) = m.driver_rows();
        let ntfs = &rows[1];
        assert_eq!(ntfs.image_resident, Some(3000));
        assert_eq!(ntfs.paged_resident, Some(30));
        assert_eq!(ntfs.in_ram(), 3000 + 10 + 30);
        assert_eq!(ntfs.paged_unknown(), 20);
        assert_eq!(rows[4].image_resident, Some(0));
        let tags = m.tag_rows();
        assert_eq!(tags[0].in_ram(), 10 + 30);
        assert_eq!(tags[0].paged_unknown(), 20);
        // A tag without large allocations: all its paged pool is unknown.
        assert_eq!(tags[1].big, Some(BigPoolTag::default()));
        assert_eq!(tags[1].paged_unknown(), 50);
    }

    #[test]
    fn tag_names_show_unprintable_bytes() {
        assert_eq!(tag_name(*b"Key "), "Key ");
        assert_eq!(tag_name([b'A', 0, 0xFF, b'z']), "A??z");
    }
}
