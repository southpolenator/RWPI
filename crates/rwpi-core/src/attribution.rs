//! Attribution of resident memory, including shared pages, to processes and
//! applications.
//!
//! A shared page is charged fairly: a page resident in N processes charges 1/N of a
//! page to each. File-backed shared pages are identified by (file, page within the
//! mapping), which is the same in every process that maps the file, so N and the
//! sharing applications are known exactly.
//!
//! Shared pages without a backing file (pagefile-backed sections, used for shared
//! memory between processes) have no identity visible from user mode. Their sharers
//! are inferred by matching views: views of the same section have the same size,
//! page offsets and page contents, and every sharer of a page reports the same
//! kernel share count. A
//! page whose share count is matched by enough views, all of one application, is
//! taken as shared within it; such amounts are reported as inferred so the UI can
//! mark them. Windows reports real share counts only to administrators (otherwise
//! always 7); without them the number of matching views is taken as the number of
//! sharers, which also makes fair shares estimates.

use std::time::Duration;

use crate::apps::{group_processes, AppKind, ProcessInfo, Service};
use crate::hash::FastMap;
use crate::roles::process_roles;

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

/// A resident shareable page without a backing file, as seen by one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AnonymousPage {
    /// Size of the mapped view (the whole allocation), in pages.
    pub view_pages: u32,
    /// Page index within the view.
    pub page: u32,
    /// Kernel share count: working sets containing the page; 7 means 7 or more.
    pub share_count: u8,
    /// Hash of the page's contents; views of one section read the same bytes.
    pub content: u64,
}

/// Highest share count the kernel reports.
pub const MAX_SHARE_COUNT: u8 = 7;

/// Working-set contents of one process, by page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageScan {
    /// Resident pages that cannot be shared, by [`PageKind::index`].
    pub private_pages: [u64; PageKind::COUNT],
    /// Resident pages that cannot be shared and were not classified by content
    /// (the collector can skip that to save time); not in `private_pages`.
    pub private_unclassified: u64,
    /// Resident shareable file-backed pages, one entry per distinct `FilePage`.
    pub file_pages: Vec<SharedFilePage>,
    /// Resident shareable pages without a backing file (shared memory sections).
    pub anonymous_pages: Vec<AnonymousPage>,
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
    /// `pages` were classified in an earlier scan and found unchanged (see the
    /// collector); share counts and contents are current either way.
    pub reused: bool,
}

/// Working sets of all processes, page by page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkingSetScan {
    pub page_size: u64,
    /// Paths of mapped files, indexed by [`FilePage::file`].
    pub files: Vec<String>,
    pub processes: Vec<ProcessScan>,
    /// Share counts of pages without a backing file are real. Windows reports them
    /// only to administrators; otherwise they are always 7.
    pub share_counts_exact: bool,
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
    /// Shared memory without a backing file whose sharers could not be inferred.
    pub shared_unknown: Shared,
    /// Shared memory without a backing file that is counted in `shared_within_app`
    /// or `shared_with_other_apps` because matching views were found, not because
    /// the sharers are known.
    pub sharers_inferred: Shared,
    /// Shared pages whose fair share is an estimate, because the number of sharers
    /// is not known exactly.
    pub share_estimated: Shared,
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
        self.sharers_inferred.add(other.sharers_inferred);
        self.share_estimated.add(other.share_estimated);
    }

    /// About how much "freed if closed" and the split into shared within the app,
    /// with other apps and unknown could be off: the fair share of shared memory
    /// whose sharers are inferred or unknown.
    pub fn sharing_uncertainty(&self) -> u64 {
        self.sharers_inferred.fair + self.shared_unknown.fair
    }

    /// About how much fair shared and total figures could be off: the fair share of
    /// pages whose number of sharers is estimated.
    pub fn fair_share_uncertainty(&self) -> u64 {
        self.share_estimated.fair
    }
}

/// When an uncertain part makes a value worth marking. Almost every process maps
/// some shared memory without a file (the window manager and other system
/// components share sections with it), so marking any uncertainty at all would
/// mark every application.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Noticeable {
    /// Smallest uncertain part, as a fraction of the value, that is marked.
    pub fraction: f64,
    /// Smallest uncertain part that is marked, however small the value.
    pub min_bytes: u64,
}

impl Default for Noticeable {
    fn default() -> Self {
        Self {
            fraction: 0.10,
            min_bytes: 1 << 20,
        }
    }
}

impl Noticeable {
    /// Whether `uncertainty` (see [`MemoryUse::sharing_uncertainty`]) could change
    /// `value` noticeably.
    pub fn uncertain(&self, uncertainty: u64, value: u64) -> bool {
        uncertainty > 0
            && uncertainty >= self.min_bytes
            && uncertainty as f64 >= self.fraction * value as f64
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProcessAttribution {
    pub pid: u32,
    pub name: String,
    /// What the process does in its application; see [`crate::roles`].
    pub role: Option<String>,
    /// Titles of its top-level windows, front-most first.
    pub window_titles: Vec<String>,
    pub command_line: Option<String>,
    pub accessible: bool,
    pub usage: MemoryUse,
    pub private_commit: u64,
    /// Shared pages resident in no other process. Pages without a file count only
    /// when no other view of them was found either.
    pub exclusive_shared: u64,
}

impl ProcessAttribution {
    /// Resident memory released if only this process exits: its private pages and
    /// the shared pages no other process has resident.
    pub fn freed_if_ended(&self) -> u64 {
        self.usage.private_total() + self.exclusive_shared
    }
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
    /// Processes whose pages were reused from an earlier scan; see
    /// [`ProcessScan::reused`].
    pub reused_processes: usize,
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

/// Identifies a page without a backing file as well as possible: views of one
/// section have the same size, offsets and contents, and with exact share counts
/// all sharers of a page report the same count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct AnonymousKey {
    view_pages: u32,
    page: u32,
    content: u64,
    /// Only when share counts are exact.
    share_count: Option<u8>,
}

impl AnonymousKey {
    fn of(p: &AnonymousPage, share_counts_exact: bool) -> Self {
        Self {
            view_pages: p.view_pages,
            page: p.page,
            content: p.content,
            share_count: share_counts_exact.then_some(p.share_count),
        }
    }
}

/// Matching views of every page without a backing file.
fn anonymous_sharers(scan: &WorkingSetScan, app_of: &[usize]) -> FastMap<AnonymousKey, Sharers> {
    let mut sharers = FastMap::default();
    for (i, p) in scan.processes.iter().enumerate() {
        let Some(pages) = &p.pages else { continue };
        for ap in &pages.anonymous_pages {
            count_sharer(
                &mut sharers,
                AnonymousKey::of(ap, scan.share_counts_exact),
                app_of[i],
            );
        }
    }
    sharers
}

/// Pages without a backing file whose matching views are in more than one
/// application, by process: indices into each process's `anonymous_pages`.
///
/// Page contents are only needed to tell such views apart; within one application
/// they do not change the outcome. Reading contents is costly, so the collector
/// first scans without them and then hashes only these pages.
pub fn pages_shared_across_apps(scan: &WorkingSetScan) -> Vec<Vec<usize>> {
    let infos: Vec<ProcessInfo> = scan.processes.iter().map(|p| p.info.clone()).collect();
    let app_of = group_processes(&infos).group_of;
    let sharers = anonymous_sharers(scan, &app_of);
    scan.processes
        .iter()
        .map(|p| {
            p.pages.as_ref().map_or_else(Vec::new, |pages| {
                pages
                    .anonymous_pages
                    .iter()
                    .enumerate()
                    .filter(|(_, ap)| {
                        sharers[&AnonymousKey::of(ap, scan.share_counts_exact)].app == MIXED
                    })
                    .map(|(i, _)| i)
                    .collect()
            })
        })
        .collect()
}

fn count_sharer<K: std::hash::Hash + Eq>(sharers: &mut FastMap<K, Sharers>, key: K, app: usize) {
    sharers
        .entry(key)
        .and_modify(|s| {
            s.count += 1;
            if s.app != app {
                s.app = MIXED;
            }
        })
        .or_insert(Sharers { count: 1, app });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sharing {
    WithinApp,
    WithOtherApps,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct AnonymousClass {
    sharing: Sharing,
    /// Number of processes the page is split between.
    sharers: f64,
    /// `sharing` comes from matching views, not from knowing the sharers.
    inferred: bool,
    /// `sharers` is an estimate.
    estimated: bool,
}

/// Classifies a page without a backing file of a process in application `app`.
/// `share_count` is the kernel's count when it is exact; `matching` counts the views
/// (in all processes, this one included) with the same key.
fn classify_anonymous(share_count: Option<u8>, matching: Sharers, app: usize) -> AnonymousClass {
    let views = matching.count;
    let all_in_app = matching.app == app;
    match share_count {
        // In no other working set: certainly used by this application alone.
        Some(0 | 1) => AnonymousClass {
            sharing: Sharing::WithinApp,
            sharers: 1.0,
            inferred: false,
            estimated: false,
        },
        Some(count) if count < MAX_SHARE_COUNT => {
            let count = u32::from(count);
            // Every sharer is one of the matching views. When the views are all in
            // this application, so are the sharers; across applications, they are
            // only identified when there are no more views than sharers.
            let sharing = if views >= count && all_in_app {
                Sharing::WithinApp
            } else if views == count {
                Sharing::WithOtherApps
            } else {
                Sharing::Unknown
            };
            AnonymousClass {
                sharing,
                sharers: f64::from(count),
                inferred: true,
                estimated: false,
            }
        }
        // Saturated: seven or more sharers.
        Some(count) => {
            let enough = views >= u32::from(count);
            AnonymousClass {
                sharing: match (enough, all_in_app) {
                    (true, true) => Sharing::WithinApp,
                    (true, false) => Sharing::WithOtherApps,
                    (false, _) => Sharing::Unknown,
                },
                sharers: f64::from(views.max(u32::from(count))),
                inferred: true,
                estimated: true,
            }
        }
        // No share count: the matching views are taken to be the sharers.
        None => AnonymousClass {
            sharing: if all_in_app {
                Sharing::WithinApp
            } else {
                Sharing::WithOtherApps
            },
            sharers: f64::from(views),
            inferred: true,
            estimated: true,
        },
    }
}

/// Distributes every process's resident pages over processes and applications.
pub fn attribute(scan: &WorkingSetScan) -> Attribution {
    let page = scan.page_size;

    // Group processes into applications.
    let infos: Vec<ProcessInfo> = scan.processes.iter().map(|p| p.info.clone()).collect();
    let grouping = group_processes(&infos);
    let mut roles = process_roles(&infos, &grouping);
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
    let mut sharers: FastMap<FilePage, Sharers> = FastMap::default();
    for (i, p) in scan.processes.iter().enumerate() {
        let Some(pages) = &p.pages else { continue };
        for sp in &pages.file_pages {
            count_sharer(&mut sharers, sp.page, app_of[i]);
        }
    }

    let anonymous_key = |p: &AnonymousPage| AnonymousKey::of(p, scan.share_counts_exact);
    let anonymous_sharers = anonymous_sharers(scan, &app_of);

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
    let mut app_module_fair: Vec<FastMap<usize, f64>> = vec![FastMap::default(); apps.len()];
    let mut processes = Vec::with_capacity(scan.processes.len());
    let mut inaccessible = 0;
    for (i, p) in scan.processes.iter().enumerate() {
        let app = app_of[i];
        let mut usage = MemoryUse::default();
        let mut exclusive_pages = 0u64;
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
                usage.private_unclassified = pages.private_unclassified * page;
                let mut by_kind: [SharedPages; PageKind::COUNT] = Default::default();
                let mut with_others = SharedPages::default();
                let mut within_app = SharedPages::default();
                let mut unknown = SharedPages::default();
                let mut inferred = SharedPages::default();
                let mut estimated = SharedPages::default();
                let mut files_seen: Vec<u32> = Vec::new();

                for sp in &pages.file_pages {
                    let s = sharers[&sp.page];
                    if s.count == 1 {
                        exclusive_pages += 1;
                    }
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

                for ap in &pages.anonymous_pages {
                    let known = scan.share_counts_exact.then_some(ap.share_count);
                    let c = classify_anonymous(known, anonymous_sharers[&anonymous_key(ap)], app);
                    if c.sharing == Sharing::WithinApp && c.sharers == 1.0 {
                        exclusive_pages += 1;
                    }
                    let share = 1.0 / c.sharers;
                    by_kind[PageKind::Mapped.index()].add(share, 1);
                    match c.sharing {
                        Sharing::WithinApp => within_app.add(share, 1),
                        Sharing::WithOtherApps => with_others.add(share, 1),
                        Sharing::Unknown => unknown.add(share, 1),
                    }
                    if c.inferred && c.sharing != Sharing::Unknown {
                        inferred.add(share, 1);
                    }
                    if c.estimated {
                        estimated.add(share, 1);
                    }
                }
                usage.sharers_inferred = inferred.to_bytes(page);
                usage.share_estimated = estimated.to_bytes(page);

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
            role: roles[i].take(),
            window_titles: p.info.window_titles.clone(),
            command_line: p.info.command_line.clone(),
            accessible: p.pages.is_some(),
            usage,
            private_commit: p.private_commit,
            exclusive_shared: exclusive_pages * page,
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
        reused_processes: scan.processes.iter().filter(|p| p.reused).count(),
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
            reused: false,
            pages: Some(PageScan {
                private_pages: private,
                private_unclassified: 0,
                file_pages,
                anonymous_pages: Vec::new(),
            }),
        }
    }

    fn scan(processes: Vec<ProcessScan>) -> WorkingSetScan {
        WorkingSetScan {
            page_size: PAGE,
            files: vec!["C:\\Windows\\ntdll.dll".into(), "C:\\app\\a.dll".into()],
            processes,
            share_counts_exact: true,
            duration: Duration::ZERO,
        }
    }

    /// Adds `pages` pages of a view of `view_pages` pages, all with `share_count`.
    fn with_anonymous(
        mut p: ProcessScan,
        view_pages: u32,
        pages: u32,
        share_count: u8,
    ) -> ProcessScan {
        let scan = p.pages.as_mut().expect("accessible");
        scan.anonymous_pages
            .extend((0..pages).map(|page| AnonymousPage {
                view_pages,
                page,
                share_count,
                content: 0,
            }));
        p
    }

    fn child_of(mut p: ProcessScan, parent: u32) -> ProcessScan {
        p.info.parent_pid = parent;
        p.info.create_time = u64::from(p.info.pid);
        p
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
    fn unclassified_private_pages_count_like_classified_ones() {
        let mut p = proc(1, "a.exe", 3, vec![code(1, 0)]);
        p.pages.as_mut().expect("accessible").private_unclassified = 7;
        let a = attribute(&scan(vec![p]));
        let usage = &a.processes[0].usage;
        assert_eq!(usage.private_total(), 10 * PAGE);
        assert_eq!(usage.private_unclassified, 7 * PAGE);
        assert_eq!(
            usage.kind(PageKind::PrivateData, SharedMode::Fair),
            3 * PAGE
        );
        assert_eq!(app(&a, "a.exe").freed_if_closed(), 11 * PAGE);
        assert_eq!(a.processes[0].freed_if_ended(), 11 * PAGE);
    }

    #[test]
    fn freed_if_ended_counts_pages_no_other_process_has() {
        let parent = with_anonymous(
            proc(1, "a.exe", 10, vec![code(0, 0), code(1, 0), code(1, 1)]),
            4,
            1,
            1,
        );
        // Shares a.dll page 0 with its parent: the app's own, but not one process's.
        let child = child_of(proc(2, "a.exe", 3, vec![code(1, 0)]), 1);
        let a = attribute(&scan(vec![
            parent,
            child,
            proc(3, "b.exe", 0, vec![code(0, 0)]),
        ]));
        // Private, a.dll page 1 and the section page in no other working set.
        assert_eq!(a.processes[0].freed_if_ended(), 12 * PAGE);
        assert_eq!(a.processes[1].freed_if_ended(), 3 * PAGE);
        // Both processes together free what the app does, except the page they share.
        assert_eq!(app(&a, "a.exe").freed_if_closed(), 16 * PAGE);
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
    fn anonymous_page_in_one_working_set_is_certainly_within_app() {
        let p = with_anonymous(proc(1, "a.exe", 0, vec![]), 8, 8, 1);
        let a = attribute(&scan(vec![p]));
        let app = &a.apps[0];
        assert_eq!(
            app.usage.shared_within_app,
            Shared {
                fair: 8 * PAGE,
                full: 8 * PAGE
            }
        );
        assert_eq!(app.freed_if_closed(), 8 * PAGE);
        assert_eq!(app.usage.sharing_uncertainty(), 0);
        assert_eq!(app.usage.fair_share_uncertainty(), 0);
        assert_eq!(app.usage.kind(PageKind::Mapped, SharedMode::Fair), 8 * PAGE);
    }

    #[test]
    fn anonymous_views_matched_within_app_are_inferred_within_app() {
        let parent = with_anonymous(proc(1, "a.exe", 0, vec![]), 8, 8, 2);
        let child = child_of(with_anonymous(proc(2, "w.exe", 0, vec![]), 8, 8, 2), 1);
        let a = attribute(&scan(vec![parent, child]));
        let app = &a.apps[0];
        assert_eq!(app.processes.len(), 2);
        assert_eq!(
            app.usage.shared_within_app,
            Shared {
                fair: 8 * PAGE,
                full: 16 * PAGE
            }
        );
        assert_eq!(app.freed_if_closed(), 8 * PAGE);
        assert_eq!(
            app.usage.sharers_inferred,
            Shared {
                fair: 8 * PAGE,
                full: 16 * PAGE
            }
        );
        assert!(app.usage.sharing_uncertainty() > 0);
        // The share count is exact, so the fair split is not an estimate.
        assert_eq!(app.usage.fair_share_uncertainty(), 0);
    }

    #[test]
    fn anonymous_views_matched_across_apps_are_shared_with_others() {
        let a = attribute(&scan(vec![
            with_anonymous(proc(1, "a.exe", 0, vec![]), 8, 8, 2),
            with_anonymous(proc(2, "b.exe", 0, vec![]), 8, 8, 2),
            // Same view size, but a different share count: another section.
            with_anonymous(proc(3, "c.exe", 0, vec![]), 8, 8, 1),
        ]));
        for image in ["a.exe", "b.exe"] {
            let usage = &app(&a, image).usage;
            assert_eq!(
                usage.shared_with_other_apps,
                Shared {
                    fair: 4 * PAGE,
                    full: 8 * PAGE
                }
            );
            assert_eq!(app(&a, image).freed_if_closed(), 0);
        }
        assert_eq!(app(&a, "c.exe").freed_if_closed(), 8 * PAGE);
    }

    #[test]
    fn anonymous_page_with_unmatched_sharers_stays_unknown() {
        // Three sharers, two views found: the third sharer could be anything.
        let parent = with_anonymous(proc(1, "a.exe", 0, vec![]), 4, 4, 3);
        let child = child_of(with_anonymous(proc(2, "a.exe", 0, vec![]), 4, 4, 3), 1);
        let a = attribute(&scan(vec![parent, child]));
        let app = &a.apps[0];
        assert_eq!(
            app.usage.shared_unknown,
            Shared {
                fair: 8 * PAGE / 3,
                full: 8 * PAGE
            }
        );
        assert_eq!(app.freed_if_closed(), 0);
        assert_eq!(app.usage.sharers_inferred, Shared::default());
        assert!(app.usage.sharing_uncertainty() > 0);
    }

    #[test]
    fn anonymous_views_with_different_contents_do_not_match() {
        let a = with_anonymous(proc(1, "a.exe", 0, vec![]), 8, 8, 2);
        let mut b = with_anonymous(proc(2, "b.exe", 0, vec![]), 8, 8, 2);
        for page in &mut b.pages.as_mut().expect("accessible").anonymous_pages {
            page.content = 1;
        }
        let a = attribute(&scan(vec![a, b]));
        // Each has a second sharer that is not the other one.
        for image in ["a.exe", "b.exe"] {
            assert_eq!(app(&a, image).usage.shared_unknown.full, 8 * PAGE);
            assert_eq!(
                app(&a, image).usage.shared_with_other_apps,
                Shared::default()
            );
        }
    }

    #[test]
    fn only_pages_matched_across_apps_need_contents() {
        let parent = with_anonymous(proc(1, "a.exe", 0, vec![]), 4, 4, 2);
        let parent = with_anonymous(parent, 8, 2, 2);
        let child = child_of(with_anonymous(proc(2, "w.exe", 0, vec![]), 4, 4, 2), 1);
        let other = with_anonymous(proc(3, "b.exe", 0, vec![]), 8, 2, 2);
        let needed = pages_shared_across_apps(&scan(vec![parent, child, other]));
        // The 4-page views are all in one app; the 8-page views span two.
        assert_eq!(needed, [vec![4, 5], vec![], vec![0, 1]]);
    }

    #[test]
    fn saturated_share_count_needs_seven_views() {
        let mut procs: Vec<_> = (11..=18)
            .map(|pid| with_anonymous(proc(pid, "a.exe", 0, vec![]), 2, 2, MAX_SHARE_COUNT))
            .collect();
        let a = attribute(&scan(procs.clone()));
        // Eight instances of one program: one application, split eight ways.
        assert_eq!(
            a.apps[0].usage.shared_within_app,
            Shared {
                fair: 2 * PAGE,
                full: 16 * PAGE
            }
        );
        assert!(a.apps[0].usage.fair_share_uncertainty() > 0);

        procs.truncate(3);
        let a = attribute(&scan(procs));
        assert_eq!(a.apps[0].usage.shared_unknown.full, 6 * PAGE);
        assert_eq!(a.apps[0].freed_if_closed(), 0);
    }

    #[test]
    fn without_exact_share_counts_matching_views_are_the_sharers() {
        let mut s = scan(vec![
            with_anonymous(proc(1, "a.exe", 0, vec![]), 8, 8, MAX_SHARE_COUNT),
            child_of(
                with_anonymous(proc(2, "w.exe", 0, vec![]), 8, 8, MAX_SHARE_COUNT),
                1,
            ),
            with_anonymous(proc(3, "b.exe", 0, vec![]), 4, 4, MAX_SHARE_COUNT),
        ]);
        s.share_counts_exact = false;
        let a = attribute(&s);
        let parent = app(&a, "a.exe");
        assert_eq!(
            parent.usage.shared_within_app,
            Shared {
                fair: 8 * PAGE,
                full: 16 * PAGE
            }
        );
        assert!(parent.usage.fair_share_uncertainty() > 0);
        assert!(parent.usage.sharing_uncertainty() > 0);
        assert_eq!(app(&a, "b.exe").freed_if_closed(), 4 * PAGE);
    }

    #[test]
    fn only_noticeable_uncertainty_is_marked() {
        const MIB: u64 = 1 << 20;
        let n = Noticeable::default();
        // A little inferred memory in a big app is not worth a mark.
        assert!(!n.uncertain(5 * MIB, 3000 * MIB));
        assert!(n.uncertain(35 * MIB, 196 * MIB));
        assert!(n.uncertain(10 * MIB, 100 * MIB));
        // Tiny amounts never are, even in tiny apps.
        assert!(!n.uncertain(MIB / 2, 2 * MIB));
        assert!(!n.uncertain(0, 0));

        // Without thresholds, any uncertainty is marked, but no uncertainty is not.
        let any = Noticeable {
            fraction: 0.0,
            min_bytes: 0,
        };
        assert!(any.uncertain(1, 3000 * MIB));
        assert!(!any.uncertain(0, 3000 * MIB));
    }

    #[test]
    fn breakdowns_by_sharing_and_by_kind_agree() {
        let mut p = proc(1, "a.exe", 7, vec![code(0, 0), code(1, 3)]);
        let pages = p.pages.as_mut().expect("accessible");
        pages.private_pages[PageKind::Jit.index()] = 2;
        pages.file_pages[1].kind = PageKind::ImageData;
        let p = with_anonymous(p, 3, 3, 3);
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
