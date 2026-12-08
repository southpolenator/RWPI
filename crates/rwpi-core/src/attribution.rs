//! Attribution of resident memory, including shared pages, to processes and
//! applications.
//!
//! A shared page is charged fairly: a page resident in N processes charges 1/N of a
//! page to each. File-backed shared pages are identified by (file, page within the
//! mapping), which is the same in every process that maps the file, so N and the
//! sharing applications are known exactly. Shared pages without a backing file
//! cannot be matched across processes; for those the kernel's per-page share count
//! (saturating at 7) is used and the sharers stay unknown.

use std::collections::HashMap;
use std::time::Duration;

use crate::apps::{group_processes, AppKind, ProcessInfo, Service};

/// What a resident page holds, derived from its region type and protection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PageKind {
    /// Executable pages of EXE/DLL images.
    Code,
    /// Non-executable pages of EXE/DLL images: constants, resources, and globals.
    ImageData,
    /// Mapped data files and shared memory sections.
    Mapped,
    /// Private executable memory, normally produced by a JIT compiler.
    Jit,
    /// Heaps, stacks and other private allocations.
    PrivateData,
}

impl PageKind {
    pub const COUNT: usize = 5;
    pub const ALL: [PageKind; PageKind::COUNT] = [
        PageKind::Code,
        PageKind::ImageData,
        PageKind::Mapped,
        PageKind::Jit,
        PageKind::PrivateData,
    ];

    pub fn index(self) -> usize {
        self as usize
    }
}

/// A shared, file-backed page as seen by one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FilePage {
    /// Index into [`WorkingSetScan::files`].
    pub file: u32,
    /// Page index relative to the start of the mapping.
    pub page: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SharedFilePage {
    pub page: FilePage,
    pub kind: PageKind,
}

/// Working-set contents of one process, by page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageScan {
    /// Resident pages that cannot be shared, by [`PageKind::index`].
    pub private_pages: [u64; PageKind::COUNT],
    /// Resident shareable file-backed pages, one entry per distinct `FilePage`.
    pub file_pages: Vec<SharedFilePage>,
    /// Resident shareable pages without a backing file (shared memory sections),
    /// indexed by the kernel's share count (0..=7; 7 means 7 or more).
    pub anonymous_by_share_count: [u64; 8],
}

/// One process in a working-set scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessScan {
    /// Identity and origin, used to group processes into applications.
    pub info: ProcessInfo,
    pub private_commit: u64,
    /// Private working set from the system process list; used when `pages` is `None`.
    pub private_working_set: u64,
    /// `None` when the process could not be opened (protected, or needs elevation).
    pub pages: Option<PageScan>,
}

/// Working sets of all processes, page by page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkingSetScan {
    pub page_size: u64,
    /// Paths of mapped files, indexed by [`FilePage::file`].
    pub files: Vec<String>,
    pub processes: Vec<ProcessScan>,
    /// How long the scan took.
    pub duration: Duration,
}

/// How shared pages are added to totals.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SharedMode {
    /// Each sharer is charged its fair share; totals add up to system-wide use.
    #[default]
    Fair,
    /// Each sharer is charged every shared page it has resident.
    Full,
}

/// An amount of shared memory, both as a fair share and in full.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Shared {
    pub fair: u64,
    pub full: u64,
}

impl Shared {
    pub fn get(self, mode: SharedMode) -> u64 {
        match mode {
            SharedMode::Fair => self.fair,
            SharedMode::Full => self.full,
        }
    }

    fn add(&mut self, other: Shared) {
        self.fair += other.fair;
        self.full += other.full;
    }
}

/// Resident memory of a process or application, broken down two ways: by sharing
/// (`private_*`, `shared_with_other_apps`, `shared_within_app`, `shared_unknown`)
/// and by content (`by_kind`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MemoryUse {
    /// Private pages by [`PageKind::index`].
    pub private: [u64; PageKind::COUNT],
    /// Private working set of processes that could not be scanned; kind unknown.
    pub private_unclassified: u64,
    /// Shared pages by [`PageKind::index`].
    pub shared: [Shared; PageKind::COUNT],
    /// File-backed pages also used by other applications.
    pub shared_with_other_apps: Shared,
    /// Pages used only by this application's processes.
    pub shared_within_app: Shared,
    /// Shared memory without a backing file used by several processes, which may or
    /// may not belong to the same application.
    pub shared_unknown: Shared,
}

impl MemoryUse {
    pub fn private_total(&self) -> u64 {
        self.private.iter().sum::<u64>() + self.private_unclassified
    }

    pub fn shared_total(&self, mode: SharedMode) -> u64 {
        self.shared_with_other_apps.get(mode)
            + self.shared_within_app.get(mode)
            + self.shared_unknown.get(mode)
    }

    pub fn total(&self, mode: SharedMode) -> u64 {
        self.private_total() + self.shared_total(mode)
    }

    /// Private plus shared pages of `kind`.
    pub fn kind(&self, kind: PageKind, mode: SharedMode) -> u64 {
        self.private[kind.index()] + self.shared[kind.index()].get(mode)
    }

    fn add(&mut self, other: &MemoryUse) {
        for i in 0..PageKind::COUNT {
            self.private[i] += other.private[i];
            self.shared[i].add(other.shared[i]);
        }
        self.private_unclassified += other.private_unclassified;
        self.shared_with_other_apps
            .add(other.shared_with_other_apps);
        self.shared_within_app.add(other.shared_within_app);
        self.shared_unknown.add(other.shared_unknown);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessAttribution {
    pub pid: u32,
    pub name: String,
    pub accessible: bool,
    pub usage: MemoryUse,
    pub private_commit: u64,
}

/// One mapped file's use by one application.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AppModule {
    /// Index into [`Attribution::modules`].
    pub module: usize,
    /// The application's fair share of the file's resident pages.
    pub fair: u64,
}

/// An application, service, Windows component or kernel process group; see
/// [`crate::apps`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppAttribution {
    /// Stable across scans; see [`crate::apps::AppGroup::key`].
    pub key: String,
    pub kind: AppKind,
    pub name: String,
    /// Image file name of the main process.
    pub image: String,
    pub path: Option<String>,
    pub services: Vec<Service>,
    /// Indices into [`Attribution::processes`].
    pub processes: Vec<usize>,
    pub inaccessible_processes: usize,
    pub usage: MemoryUse,
    pub private_commit: u64,
    /// Mapped files by this application's fair share, largest first.
    pub modules: Vec<AppModule>,
}

impl AppAttribution {
    pub fn total(&self, mode: SharedMode) -> u64 {
        self.usage.total(mode)
    }

    /// Resident memory released if every process of the application exits: private
    /// pages plus shared pages no other application uses.
    pub fn freed_if_closed(&self) -> u64 {
        self.usage.private_total() + self.usage.shared_within_app.fair
    }

    /// Private commit that is not in the working set: never touched, trimmed to the
    /// standby/modified lists, compressed, or written to the page file. Windows does
    /// not report which.
    pub fn commit_not_resident(&self) -> u64 {
        self.private_commit
            .saturating_sub(self.usage.private_total())
    }
}

/// A mapped file (DLL, EXE, data file) across all processes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModuleUsage {
    pub path: String,
    /// Distinct resident pages of the file (each counted once).
    pub resident: u64,
    /// Number of processes with at least one resident page of the file.
    pub processes: usize,
}

impl ModuleUsage {
    /// File name without the directory.
    pub fn file_name(&self) -> &str {
        self.path.rsplit(['\\', '/']).next().unwrap_or(&self.path)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attribution {
    pub processes: Vec<ProcessAttribution>,
    /// Largest fair total first.
    pub apps: Vec<AppAttribution>,
    pub modules: Vec<ModuleUsage>,
    pub inaccessible_processes: usize,
    pub scan_duration: Duration,
}

/// Sharers of one file-backed page across processes.
#[derive(Clone, Copy)]
struct Sharers {
    count: u32,
    /// Application index, or `MIXED` when more than one application uses the page.
    app: usize,
}

const MIXED: usize = usize::MAX;

/// Shared amounts in pages, with fair shares kept fractional until the end.
#[derive(Default)]
struct SharedPages {
    fair: f64,
    full: u64,
}

impl SharedPages {
    fn add(&mut self, share: f64, pages: u64) {
        self.fair += share;
        self.full += pages;
    }

    fn to_bytes(&self, page: u64) -> Shared {
        Shared {
            fair: (self.fair * page as f64).round() as u64,
            full: self.full * page,
        }
    }
}

/// Distributes every process's resident pages over processes and applications.
pub fn attribute(scan: &WorkingSetScan) -> Attribution {
    let page = scan.page_size;

    // Group processes into applications.
    let infos: Vec<ProcessInfo> = scan.processes.iter().map(|p| p.info.clone()).collect();
    let grouping = group_processes(&infos);
    let app_of = grouping.group_of;
    let mut apps: Vec<AppAttribution> = grouping
        .groups
        .into_iter()
        .map(|g| AppAttribution {
            key: g.key,
            kind: g.kind,
            name: g.name,
            image: g.image,
            path: g.path,
            services: g.services,
            processes: g.processes,
            ..Default::default()
        })
        .collect();

    // Count sharers of every file-backed page.
    let mut sharers: HashMap<FilePage, Sharers> = HashMap::new();
    for (i, p) in scan.processes.iter().enumerate() {
        let Some(pages) = &p.pages else { continue };
        for sp in &pages.file_pages {
            sharers
                .entry(sp.page)
                .and_modify(|s| {
                    s.count += 1;
                    if s.app != app_of[i] {
                        s.app = MIXED;
                    }
                })
                .or_insert(Sharers {
                    count: 1,
                    app: app_of[i],
                });
        }
    }

    let mut modules: Vec<ModuleUsage> = scan
        .files
        .iter()
        .map(|path| ModuleUsage {
            path: path.clone(),
            ..Default::default()
        })
        .collect();
    for fp in sharers.keys() {
        if let Some(m) = modules.get_mut(fp.file as usize) {
            m.resident += page;
        }
    }

    // Charge every process its pages.
    let mut app_module_fair: Vec<HashMap<usize, f64>> = vec![HashMap::new(); apps.len()];
    let mut processes = Vec::with_capacity(scan.processes.len());
    let mut inaccessible = 0;
    for (i, p) in scan.processes.iter().enumerate() {
        let app = app_of[i];
        let mut usage = MemoryUse::default();
        match &p.pages {
            None => {
                usage.private_unclassified = p.private_working_set;
                inaccessible += 1;
                apps[app].inaccessible_processes += 1;
            }
            Some(pages) => {
                for (bytes, &n) in usage.private.iter_mut().zip(&pages.private_pages) {
                    *bytes = n * page;
                }
                let mut by_kind: [SharedPages; PageKind::COUNT] = Default::default();
                let mut with_others = SharedPages::default();
                let mut within_app = SharedPages::default();
                let mut unknown = SharedPages::default();
                let mut files_seen: Vec<u32> = Vec::new();

                for sp in &pages.file_pages {
                    let s = sharers[&sp.page];
                    let share = 1.0 / f64::from(s.count);
                    by_kind[sp.kind.index()].add(share, 1);
                    if s.app == app {
                        within_app.add(share, 1);
                    } else {
                        with_others.add(share, 1);
                    }
                    *app_module_fair[app]
                        .entry(sp.page.file as usize)
                        .or_default() += share;
                    files_seen.push(sp.page.file);
                }
                files_seen.sort_unstable();
                files_seen.dedup();
                for f in files_seen {
                    if let Some(m) = modules.get_mut(f as usize) {
                        m.processes += 1;
                    }
                }

                for (count, &n) in pages.anonymous_by_share_count.iter().enumerate() {
                    let share = n as f64 / count.max(1) as f64;
                    by_kind[PageKind::Mapped.index()].add(share, n);
                    // A share count of 1 means no other process has the page.
                    if count <= 1 {
                        within_app.add(share, n);
                    } else {
                        unknown.add(share, n);
                    }
                }

                for (out, acc) in usage.shared.iter_mut().zip(&by_kind) {
                    *out = acc.to_bytes(page);
                }
                usage.shared_with_other_apps = with_others.to_bytes(page);
                usage.shared_within_app = within_app.to_bytes(page);
                usage.shared_unknown = unknown.to_bytes(page);
            }
        }
        apps[app].usage.add(&usage);
        apps[app].private_commit += p.private_commit;
        processes.push(ProcessAttribution {
            pid: p.info.pid,
            name: p.info.name.clone(),
            accessible: p.pages.is_some(),
            usage,
            private_commit: p.private_commit,
        });
    }

    for (app, fair) in apps.iter_mut().zip(app_module_fair) {
        app.modules = fair
            .into_iter()
            .map(|(module, pages)| AppModule {
                module,
                fair: (pages * page as f64).round() as u64,
            })
            .collect();
        app.modules
            .sort_by(|a, b| b.fair.cmp(&a.fair).then(a.module.cmp(&b.module)));
    }
    apps.sort_by(|a, b| {
        b.total(SharedMode::Fair)
            .cmp(&a.total(SharedMode::Fair))
            .then_with(|| a.name.cmp(&b.name))
    });

    Attribution {
        processes,
        apps,
        modules,
        inaccessible_processes: inaccessible,
        scan_duration: scan.duration,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: u64 = 4096;

    fn code(file: u32, page: u32) -> SharedFilePage {
        SharedFilePage {
            page: FilePage { file, page },
            kind: PageKind::Code,
        }
    }

    fn proc(
        pid: u32,
        name: &str,
        private_pages: u64,
        file_pages: Vec<SharedFilePage>,
    ) -> ProcessScan {
        let mut private = [0; PageKind::COUNT];
        private[PageKind::PrivateData.index()] = private_pages;
        ProcessScan {
            info: ProcessInfo {
                pid,
                name: name.into(),
                ..Default::default()
            },
            private_commit: 0,
            private_working_set: 0,
            pages: Some(PageScan {
                private_pages: private,
                file_pages,
                anonymous_by_share_count: [0; 8],
            }),
        }
    }

    fn scan(processes: Vec<ProcessScan>) -> WorkingSetScan {
        WorkingSetScan {
            page_size: PAGE,
            files: vec!["C:\\Windows\\ntdll.dll".into(), "C:\\app\\a.dll".into()],
            processes,
            duration: Duration::ZERO,
        }
    }

    fn app<'a>(a: &'a Attribution, image: &str) -> &'a AppAttribution {
        a.apps
            .iter()
            .find(|x| x.image == image)
            .expect("app present")
    }

    #[test]
    fn commit_not_resident_is_commit_minus_private_working_set() {
        let mut a = proc(1, "a.exe", 10, vec![code(0, 0)]);
        a.private_commit = 25 * PAGE;
        let mut b = proc(2, "a.exe", 5, vec![]);
        b.private_commit = 5 * PAGE;
        // Counters are read at different moments, so the working set can exceed commit.
        let mut c = proc(3, "c.exe", 8, vec![]);
        c.private_commit = 6 * PAGE;
        let result = attribute(&scan(vec![a, b, c]));
        assert_eq!(app(&result, "a.exe").commit_not_resident(), 15 * PAGE);
        assert_eq!(app(&result, "c.exe").commit_not_resident(), 0);
    }

    #[test]
    fn shared_page_is_split_between_apps() {
        let a = attribute(&scan(vec![
            proc(1, "a.exe", 10, vec![code(0, 0), code(0, 1)]),
            proc(2, "b.exe", 5, vec![code(0, 0)]),
        ]));
        let pa = &a.processes[0].usage;
        assert_eq!(pa.private_total(), 10 * PAGE);
        assert_eq!(pa.shared_total(SharedMode::Full), 2 * PAGE);
        // Page 0 is shared with b.exe, page 1 is used by a.exe alone.
        assert_eq!(
            pa.shared_with_other_apps,
            Shared {
                fair: PAGE / 2,
                full: PAGE
            }
        );
        assert_eq!(
            pa.shared_within_app,
            Shared {
                fair: PAGE,
                full: PAGE
            }
        );
        assert_eq!(pa.kind(PageKind::Code, SharedMode::Fair), PAGE + PAGE / 2);
        // Fair shares add up to the distinct resident pages.
        let fair: u64 = a
            .processes
            .iter()
            .map(|p| p.usage.shared_total(SharedMode::Fair))
            .sum();
        assert_eq!(fair, a.modules[0].resident);
        assert_eq!(a.modules[0].resident, 2 * PAGE);
        assert_eq!(a.modules[0].processes, 2);
        assert_eq!(app(&a, "a.exe").freed_if_closed(), 11 * PAGE);
        assert_eq!(app(&a, "b.exe").freed_if_closed(), 5 * PAGE);
    }

    #[test]
    fn pages_shared_within_one_app_are_freed_with_it() {
        let a = attribute(&scan(vec![
            proc(1, "chrome.exe", 4, vec![code(1, 0), code(1, 1)]),
            proc(2, "Chrome.exe", 6, vec![code(1, 0), code(1, 1)]),
            proc(3, "other.exe", 1, vec![]),
        ]));
        let chrome = &a.apps[0];
        assert_eq!(chrome.processes.len(), 2);
        assert_eq!(chrome.usage.private_total(), 10 * PAGE);
        assert_eq!(
            chrome.usage.shared_within_app,
            Shared {
                fair: 2 * PAGE,
                full: 4 * PAGE
            }
        );
        assert_eq!(chrome.usage.shared_with_other_apps, Shared::default());
        assert_eq!(chrome.freed_if_closed(), 12 * PAGE);
        assert_eq!(chrome.total(SharedMode::Full), 14 * PAGE);
        assert_eq!(
            chrome.modules,
            [AppModule {
                module: 1,
                fair: 2 * PAGE
            }]
        );
    }

    #[test]
    fn child_processes_belong_to_their_application() {
        let parent = proc(10, "Code.exe", 2, vec![code(1, 0)]);
        let mut child = proc(11, "node.exe", 3, vec![code(1, 0)]);
        child.info.parent_pid = 10;
        let a = attribute(&scan(vec![parent, child]));
        assert_eq!(a.apps.len(), 1);
        let code = &a.apps[0];
        assert_eq!(code.image, "Code.exe");
        assert_eq!(code.processes, [0, 1]);
        // The page both processes use is not shared with any other application.
        assert_eq!(code.usage.shared_within_app.fair, PAGE);
        assert_eq!(code.freed_if_closed(), 6 * PAGE);
    }

    #[test]
    fn anonymous_shared_pages_use_share_count() {
        let mut p = proc(1, "a.exe", 0, vec![]);
        let pages = p.pages.as_mut().expect("accessible");
        pages.anonymous_by_share_count[1] = 3;
        pages.anonymous_by_share_count[4] = 8;
        let a = attribute(&scan(vec![p]));
        let usage = &a.processes[0].usage;
        assert_eq!(usage.shared_total(SharedMode::Full), 11 * PAGE);
        assert_eq!(usage.shared_total(SharedMode::Fair), 5 * PAGE);
        assert_eq!(usage.shared_within_app.fair, 3 * PAGE);
        assert_eq!(
            usage.shared_unknown,
            Shared {
                fair: 2 * PAGE,
                full: 8 * PAGE
            }
        );
        assert_eq!(usage.kind(PageKind::Mapped, SharedMode::Fair), 5 * PAGE);
    }

    #[test]
    fn breakdowns_by_sharing_and_by_kind_agree() {
        let mut p = proc(1, "a.exe", 7, vec![code(0, 0), code(1, 3)]);
        let pages = p.pages.as_mut().expect("accessible");
        pages.private_pages[PageKind::Jit.index()] = 2;
        pages.file_pages[1].kind = PageKind::ImageData;
        pages.anonymous_by_share_count[3] = 3;
        let a = attribute(&scan(vec![p, proc(2, "b.exe", 1, vec![code(0, 0)])]));
        for p in &a.processes {
            for mode in [SharedMode::Fair, SharedMode::Full] {
                let by_kind: u64 = PageKind::ALL.iter().map(|&k| p.usage.kind(k, mode)).sum();
                assert_eq!(by_kind, p.usage.total(mode), "pid {} {mode:?}", p.pid);
            }
        }
    }

    #[test]
    fn inaccessible_process_falls_back_to_private_working_set() {
        let mut p = proc(7, "MsMpEng.exe", 0, vec![]);
        p.pages = None;
        p.private_working_set = 300 * PAGE;
        let a = attribute(&scan(vec![p]));
        assert_eq!(a.inaccessible_processes, 1);
        assert!(!a.processes[0].accessible);
        assert_eq!(a.processes[0].usage.private_unclassified, 300 * PAGE);
        assert_eq!(a.processes[0].usage.private_total(), 300 * PAGE);
        assert_eq!(a.apps[0].inaccessible_processes, 1);
    }

    #[test]
    fn apps_sorted_by_fair_total() {
        let a = attribute(&scan(vec![
            proc(1, "small.exe", 1, vec![]),
            proc(2, "big.exe", 9, vec![]),
        ]));
        let images: Vec<_> = a.apps.iter().map(|x| x.image.as_str()).collect();
        assert_eq!(images, ["big.exe", "small.exe"]);
    }

    #[test]
    fn module_file_name() {
        let m = ModuleUsage {
            path: "\\Device\\HarddiskVolume3\\Windows\\System32\\ntdll.dll".into(),
            ..Default::default()
        };
        assert_eq!(m.file_name(), "ntdll.dll");
    }
}
