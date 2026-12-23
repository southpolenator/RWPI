//! Attribution of resident memory, including shared pages, to processes and
//! applications.
//!
//! A shared page is charged fairly: a page resident in N processes charges 1/N of a
//! page to each. File-backed pages match by file and page within the mapping.
//! This assumes that the views start at the same offset in the file.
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

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use crate::model::apps::{AppKind, ProcessInfo, Service};
use crate::model::gpu::GpuAllocation;
use crate::model::hash::FastMap;
use crate::model::process_map::{AppMap, ProcessId};

/// A counter recording reported by Windows. Only RWPI's own naming scheme
/// supplies the process instance. Most sessions have no known controller.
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
pub struct CounterSession {
    pub id: u16,
    pub name: Option<String>,
    pub controller: Option<ProcessId>,
}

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
pub enum CacheIssue {
    Busy(Vec<CounterSession>),
    Unsupported,
    Failed(Option<u32>),
}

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
///
/// Pages shared only among one application's processes count once for the
/// application either way; the modes differ for pages it shares with others.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SharedMode {
    /// Each sharing process is charged its fair share, so an application with more
    /// of the sharers takes more of a page; totals add up to system-wide use.
    #[default]
    Fair,
    /// Each sharer is charged every shared page it has resident: a process every
    /// page in its working set, an application every page any of its processes
    /// has, once.
    Full,
}

/// An amount of shared memory, both as a fair share and in full.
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
///
/// An application's fair amounts are the sum of its processes'; its full amounts
/// count each page once, however many of its processes have it (see
/// [`SharedMode::Full`]).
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
    /// RAM held for GPU and NPU work (from the graphics kernel: NPUs' counters, or
    /// elevated, the fair share of resident allocations of integrated GPUs and
    /// NPUs, whose memory is RAM). Working sets can include mapped files,
    /// anonymous shared pages and private buffers used by the NPU.
    pub device: u64,
    /// Estimated share outside working sets. Included in totals even if shared.
    pub device_unmapped: u64,
    /// Unmapped allocations with no users outside this process or application.
    /// Computed by the UI worker after the service returns the working-set scan.
    #[rkyv(with = rkyv::with::Skip)]
    pub device_freed: u64,
    /// How much more exclusive device memory might be outside the working sets.
    pub device_uncertain: u64,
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
        self.private_total() + self.shared_total(mode) + self.device_unmapped
    }

    /// Private plus shared pages of `kind`.
    pub fn kind(&self, kind: PageKind, mode: SharedMode) -> u64 {
        self.private[kind.index()] + self.shared[kind.index()].get(mode)
    }

    /// Add another row's figures. Full shares can count a shared page once
    /// per row, whereas fair shares divide it among its users.
    pub fn add(&mut self, other: &MemoryUse) {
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
        self.device += other.device;
        self.device_unmapped += other.device_unmapped;
        self.device_freed += other.device_freed;
        self.device_uncertain += other.device_uncertain;
    }

    /// About how much "freed if closed" and the split into shared within the app,
    /// with other apps and unknown could be off: the fair share of shared memory
    /// whose sharers are inferred or unknown, and exclusive device memory that may or may not
    /// be in the working sets.
    pub fn sharing_uncertainty(&self) -> u64 {
        self.sharers_inferred.fair + self.shared_unknown.fair + self.device_uncertain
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
pub struct ProcessAttribution {
    /// Observed last-level cache misses per second between memory refreshes.
    /// None without a usable interval for this process instance.
    pub cache_misses_per_sec: Option<u64>,
    pub pid: u32,
    pub parent_pid: u32,
    /// With `pid`, identifies the process instance (PIDs are reused).
    pub create_time: u64,
    pub name: String,
    /// What the process does in its application; see [`crate::model::roles`].
    pub role: Option<String>,
    /// Titles of its top-level windows, front-most first.
    pub window_titles: Vec<String>,
    pub path: Option<String>,
    pub services: Option<Vec<Service>>,
    pub command_line: Option<String>,
    pub accessible: bool,
    pub usage: MemoryUse,
    pub private_commit: u64,
    /// Shared pages resident in no other process. Pages without a file count only
    /// when no other view of them was found either.
    pub exclusive_shared: u64,
    /// Shared memory without a file in its working set.
    pub anonymous: u64,
}

impl ProcessAttribution {
    /// Estimated RAM released when this process exits, including device memory
    /// outside working sets only when this process is the last user.
    pub fn freed_if_ended(&self) -> u64 {
        self.usage.private_total() + self.exclusive_shared + self.usage.device_freed
    }
}

/// One mapped file's use by one application.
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
pub struct AppModule {
    /// Index into [`Attribution::modules`].
    pub module: usize,
    /// The application's fair share of the file's resident pages.
    pub fair: u64,
}

/// An application, service, Windows component or kernel process group; see
/// [`crate::model::apps`].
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
pub struct AppAttribution {
    /// Stable across scans; see [`crate::model::apps::AppGroup::key`].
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

    /// Estimated RAM released when all the application's processes exit,
    /// including device memory outside working sets only if no other app uses it.
    pub fn freed_if_closed(&self) -> u64 {
        self.usage.private_total() + self.usage.shared_within_app.fair + self.usage.device_freed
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
pub struct Attribution {
    pub cache_issue: Option<CacheIssue>,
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

impl Attribution {
    /// Charge each user its fair share, but only release an allocation when
    /// its last user exits. A user missing from the scan can still keep it alive.
    pub fn add_device_allocations(
        &mut self,
        allocations: &[GpuAllocation],
        integrated_gpus: &[u64],
        npus: &[u64],
    ) {
        let mut owners = HashMap::new();
        for (app, row) in self.apps.iter().enumerate() {
            for &i in &row.processes {
                owners.insert(self.processes[i].pid, (app, i));
            }
        }

        // Combine allocations with identical users before matching possible
        // mappings. The trace order varies. Consider allocations released by
        // a process first, then by an app, then those kept by another app.
        let mut exclusive = HashMap::<u32, (u64, u64)>::new();
        let mut shared = BTreeMap::new();
        for a in allocations.iter().filter(|a| a.resident) {
            let npu = npus.contains(&a.adapter);
            if !npu && !integrated_gpus.contains(&a.adapter) {
                continue;
            }
            if a.users.len() <= 1 {
                let pid = a.users.first().copied().unwrap_or(a.creator);
                let (gpu_bytes, npu_bytes) = exclusive.entry(pid).or_default();
                if npu {
                    *npu_bytes += a.size;
                } else {
                    *gpu_bytes += a.size;
                }
                continue;
            }
            let app = owners.get(&a.users[0]).map(|&(app, _)| app).filter(|app| {
                a.users
                    .iter()
                    .all(|pid| owners.get(pid).is_some_and(|(other, _)| other == app))
            });
            let shares = shared
                .entry((Reverse(app), a.users.as_slice()))
                .or_insert_with(|| vec![0u64; a.users.len()]);
            for (bytes, (_, fair)) in shares.iter_mut().zip(a.fair_shares()) {
                *bytes += fair;
            }
        }
        let mut mapped = self
            .set_exclusive_device_memory(|pid| exclusive.get(&pid).copied().unwrap_or_default());
        for ((Reverse(app), users), mut shares) in shared {
            let size: u64 = shares.iter().sum();
            for (&pid, bytes) in users.iter().zip(&mut shares) {
                let Some(&(owner, i)) = owners.get(&pid) else {
                    continue;
                };
                self.processes[i].usage.device += *bytes;
                self.apps[owner].usage.device += *bytes;
                let overlap = mapped[i].min(*bytes);
                mapped[i] -= overlap;
                *bytes -= overlap;
            }

            // A single process can map more than its fair share, even the
            // entire surface. Spend its remaining mapped bytes only once.
            let mut left: u64 = shares.iter().sum();
            let mut unmapped = left;
            for pid in users {
                if let Some(&(_, i)) = owners.get(pid) {
                    let overlap = mapped[i].min(unmapped);
                    mapped[i] -= overlap;
                    unmapped -= overlap;
                }
            }
            if let Some(app) = app {
                self.apps[app].usage.device_freed += unmapped;
                self.apps[app].usage.device_uncertain += size - unmapped;
            }
            // Split any reduction proportionally among the remaining shares.
            for (&pid, bytes) in users.iter().zip(shares) {
                if bytes == 0 {
                    continue;
                }
                let extra = (u128::from(unmapped) * u128::from(bytes) / u128::from(left)) as u64;
                unmapped -= extra;
                left -= bytes;
                if let Some(&(owner, i)) = owners.get(&pid) {
                    self.processes[i].usage.device_unmapped += extra;
                    self.apps[owner].usage.device_unmapped += extra;
                }
            }
        }
    }

    /// The NPU counters are additive on the adapters tested. GPU counters
    /// count shared surfaces multiple times and cannot be used here.
    pub fn add_device_memory(&mut self, by_pid: &HashMap<u32, u64>) {
        self.set_exclusive_device_memory(|pid| (0, by_pid.get(&pid).copied().unwrap_or(0)));
    }

    /// Return the mapped bytes still available to cover shared allocations.
    fn set_exclusive_device_memory(&mut self, bytes: impl Fn(u32) -> (u64, u64)) -> Vec<u64> {
        let mut remaining = Vec::with_capacity(self.processes.len());
        for p in &mut self.processes {
            let (gpu, npu) = bytes(p.pid);
            // OpenVINO can run a compiled model from private RAM. Allow
            // for those buffers only up to the NPU charge, even when the
            // process also uses a GPU. See tests/npu_memory.rs.
            let private = npu.min(
                p.usage.private[PageKind::PrivateData.index()]
                    + p.usage.private[PageKind::Mapped.index()]
                    + p.usage.private_unclassified,
            );
            let mapped = p.usage.shared[PageKind::Mapped.index()].full;
            let overlap = mapped.min(gpu + npu - private);
            remaining.push(mapped - overlap);
            p.usage.device = gpu + npu;
            p.usage.device_uncertain = private + overlap;
            p.usage.device_unmapped = p.usage.device - p.usage.device_uncertain;
            p.usage.device_freed = p.usage.device_unmapped;
        }
        for app in &mut self.apps {
            let sum = |f: fn(&MemoryUse) -> u64| -> u64 {
                app.processes
                    .iter()
                    .map(|&i| f(&self.processes[i].usage))
                    .sum()
            };
            app.usage.device = sum(|u| u.device);
            app.usage.device_unmapped = sum(|u| u.device_unmapped);
            app.usage.device_freed = app.usage.device_unmapped;
            app.usage.device_uncertain = sum(|u| u.device_uncertain);
        }
        remaining
    }
}

/// Sharers of one file-backed page across processes. Application indices are
/// kept as `u32`, so the many of these in a scan take 16 bytes each.
#[derive(Clone, Copy, Default)]
struct Sharers {
    /// 0 only in an unused slot of [`FileSharers`].
    count: u32,
    /// Application index, or `MIXED` when more than one application uses the page.
    app: u32,
    /// Views of the page charged so far to application `charged_app`. Processes
    /// are charged application by application, so this counts each application's
    /// views without a map per application.
    charged: u32,
    charged_app: u32,
}

impl Sharers {
    fn first(app: usize) -> Self {
        Self {
            count: 1,
            app: app_index(app),
            charged: 0,
            charged_app: NO_APP,
        }
    }

    /// Counts one more view of the page, in `app`.
    fn add(&mut self, app: usize) {
        if self.count == 0 {
            *self = Self::first(app);
            return;
        }
        self.count += 1;
        if self.app != app_index(app) {
            self.app = MIXED;
        }
    }

    /// Whether every view of the page is in `app`.
    fn only_in(&self, app: usize) -> bool {
        self.app == app_index(app)
    }

    fn mixed(&self) -> bool {
        self.app == MIXED
    }

    /// Charges one more view of the page to `app`; returns how many views of it
    /// `app` has been charged, this one included.
    fn charge(&mut self, app: usize) -> u32 {
        let app = app_index(app);
        if self.charged_app != app {
            self.charged_app = app;
            self.charged = 0;
        }
        self.charged += 1;
        self.charged
    }
}

fn app_index(app: usize) -> u32 {
    u32::try_from(app).expect("fewer than 2^32 applications")
}

const MIXED: u32 = u32::MAX;
const NO_APP: u32 = u32::MAX;

/// Sharers of every file-backed page in a scan. A file's pages are numbered
/// from the start of its mapping, mostly densely, so those of most files are in
/// one array, indexed by file and page, which is faster to count and look up
/// than a map; files whose pages are spread out (a large file with a few pages
/// resident) are in a map, so the array stays no larger than the number of
/// file pages scanned.
struct FileSharers {
    /// Per file, where its pages start in `dense` and how many slots it has, or
    /// `None`: in `sparse`.
    start: Vec<Option<(usize, usize)>>,
    dense: Vec<Sharers>,
    sparse: FastMap<FilePage, Sharers>,
}

impl FileSharers {
    fn of(scan: &WorkingSetScan, app_of: &[usize]) -> Self {
        // Pages and the highest page number, per file.
        let mut extent = vec![(0usize, 0usize); scan.files.len()];
        for p in &scan.processes {
            let Some(pages) = &p.pages else { continue };
            for sp in &pages.file_pages {
                if let Some((count, end)) = extent.get_mut(sp.page.file as usize) {
                    *count += 1;
                    *end = (*end).max(sp.page.page as usize + 1);
                }
            }
        }
        let mut len = 0;
        let start = extent
            .iter()
            .map(|&(count, end)| {
                (end <= count + 64).then(|| {
                    len += end;
                    (len - end, end)
                })
            })
            .collect();
        let mut sharers = Self {
            start,
            dense: vec![Sharers::default(); len],
            sparse: FastMap::default(),
        };
        for (i, p) in scan.processes.iter().enumerate() {
            let Some(pages) = &p.pages else { continue };
            for sp in &pages.file_pages {
                sharers.get_mut(sp.page).add(app_of[i]);
            }
        }
        sharers
    }

    fn get_mut(&mut self, page: FilePage) -> &mut Sharers {
        match self.start.get(page.file as usize).copied().flatten() {
            Some((start, _)) => &mut self.dense[start + page.page as usize],
            None => self.sparse.entry(page).or_default(),
        }
    }

    /// Distinct pages resident, per file.
    fn pages_per_file(&self) -> Vec<u64> {
        let mut pages = vec![0u64; self.start.len()];
        for (file, range) in self.start.iter().enumerate() {
            if let Some((start, len)) = *range {
                pages[file] = self.dense[start..start + len]
                    .iter()
                    .filter(|s| s.count > 0)
                    .count() as u64;
            }
        }
        for page in self.sparse.keys() {
            if let Some(n) = pages.get_mut(page.file as usize) {
                *n += 1;
            }
        }
        pages
    }
}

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
pub fn pages_shared_across_apps(scan: &WorkingSetScan, apps: &AppMap) -> Vec<Vec<usize>> {
    let infos: Vec<ProcessInfo> = scan.processes.iter().map(|p| p.info.clone()).collect();
    let app_of = apps.membership(&infos).group_of;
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
                        sharers[&AnonymousKey::of(ap, scan.share_counts_exact)].mixed()
                    })
                    .map(|(i, _)| i)
                    .collect()
            })
        })
        .collect()
}

fn count_sharer<K: std::hash::Hash + Eq>(sharers: &mut FastMap<K, Sharers>, key: K, app: usize) {
    sharers.entry(key).or_default().add(app);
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
    let all_in_app = matching.only_in(app);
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

/// An application's shared pages, each counted once: its full amounts, in pages.
#[derive(Default)]
struct AppFull {
    by_kind: [f64; PageKind::COUNT],
    within_app: f64,
    with_other_apps: f64,
    unknown: f64,
    inferred: f64,
    estimated: f64,
}

impl AppFull {
    fn add(&mut self, kind: PageKind, sharing: Sharing, pages: f64) {
        self.by_kind[kind.index()] += pages;
        match sharing {
            Sharing::WithinApp => self.within_app += pages,
            Sharing::WithOtherApps => self.with_other_apps += pages,
            Sharing::Unknown => self.unknown += pages,
        }
    }

    /// Replaces the full amounts of `usage`, which are summed over processes.
    fn apply(&self, usage: &mut MemoryUse, page: u64) {
        let bytes = |pages: f64| (pages * page as f64).round() as u64;
        for (shared, &pages) in usage.shared.iter_mut().zip(&self.by_kind) {
            shared.full = bytes(pages);
        }
        usage.shared_within_app.full = bytes(self.within_app);
        usage.shared_with_other_apps.full = bytes(self.with_other_apps);
        usage.shared_unknown.full = bytes(self.unknown);
        usage.sharers_inferred.full = bytes(self.inferred);
        usage.share_estimated.full = bytes(self.estimated);
    }
}

/// What the `nth` view (from 1) of a page without a backing file adds to its
/// application's full amount. Matching views can belong to several sections with
/// the same contents, about views / sharers of them, and an application has at
/// most one per view it holds; so its views add up to
/// `min(views in app, max(1, views / sharers))`. For pages shared within the
/// application that is what their fair shares add up to.
fn anonymous_full(nth: u32, matching: Sharers, class: &AnonymousClass) -> f64 {
    let sections = (f64::from(matching.count) / class.sharers).max(1.0);
    (sections - f64::from(nth - 1)).clamp(0.0, 1.0)
}

/// Distributes every process's resident pages over processes and applications,
/// grouped by `apps` (which should know every scanned process).
pub fn attribute(scan: &WorkingSetScan, apps: &AppMap) -> Attribution {
    let page = scan.page_size;

    // Group processes into applications.
    let infos: Vec<ProcessInfo> = scan.processes.iter().map(|p| p.info.clone()).collect();
    let membership = apps.membership(&infos);
    let mut roles = membership.roles;
    let app_of = membership.group_of;
    let mut apps: Vec<AppAttribution> = membership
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
    let mut sharers = FileSharers::of(scan, &app_of);
    let anonymous_key = |p: &AnonymousPage| AnonymousKey::of(p, scan.share_counts_exact);
    let mut anonymous_sharers = anonymous_sharers(scan, &app_of);

    let mut modules: Vec<ModuleUsage> = scan
        .files
        .iter()
        .zip(sharers.pages_per_file())
        .map(|(path, pages)| ModuleUsage {
            path: path.clone(),
            resident: pages * page,
            ..Default::default()
        })
        .collect();
    // The latest process counted in each module.
    let mut module_counted: Vec<Option<usize>> = vec![None; modules.len()];

    // Charge every process its pages, application by application (see
    // `Sharers::charge`).
    let mut app_module_fair: Vec<FastMap<usize, f64>> = vec![FastMap::default(); apps.len()];
    let mut app_full: Vec<AppFull> = (0..apps.len()).map(|_| AppFull::default()).collect();
    let mut processes = vec![ProcessAttribution::default(); scan.processes.len()];
    let mut inaccessible = 0;
    let mut by_app: Vec<usize> = (0..scan.processes.len()).collect();
    by_app.sort_by_key(|&i| app_of[i]);
    for i in by_app {
        let p = &scan.processes[i];
        let app = app_of[i];
        let full = &mut app_full[app];
        let mut usage = MemoryUse::default();
        let mut exclusive_pages = 0u64;
        let anonymous_pages = p
            .pages
            .as_ref()
            .map_or(0, |s| s.anonymous_pages.len() as u64);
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
                // A run of pages of one file (the scan sorts them by file) adds
                // its shares to the application's map at once.
                let mut file_share: Option<(u32, f64)> = None;
                let mut end_file = |(file, share): (u32, f64)| {
                    *app_module_fair[app].entry(file as usize).or_default() += share;
                    let counted = module_counted.get_mut(file as usize);
                    if let (Some(m), Some(counted)) = (modules.get_mut(file as usize), counted) {
                        if *counted != Some(i) {
                            *counted = Some(i);
                            m.processes += 1;
                        }
                    }
                };

                for sp in &pages.file_pages {
                    let s = sharers.get_mut(sp.page);
                    debug_assert!(s.count > 0, "every file page was counted");
                    if s.count == 1 {
                        exclusive_pages += 1;
                    }
                    let share = 1.0 / f64::from(s.count);
                    by_kind[sp.kind.index()].add(share, 1);
                    let sharing = if s.only_in(app) {
                        within_app.add(share, 1);
                        Sharing::WithinApp
                    } else {
                        with_others.add(share, 1);
                        Sharing::WithOtherApps
                    };
                    // A file page is the same page in every process.
                    if s.charge(app) == 1 {
                        full.add(sp.kind, sharing, 1.0);
                    }
                    match &mut file_share {
                        Some((file, sum)) if *file == sp.page.file => *sum += share,
                        _ => {
                            if let Some(done) = file_share.replace((sp.page.file, share)) {
                                end_file(done);
                            }
                        }
                    }
                }
                if let Some(done) = file_share {
                    end_file(done);
                }

                for ap in &pages.anonymous_pages {
                    let known = scan.share_counts_exact.then_some(ap.share_count);
                    let s = anonymous_sharers
                        .get_mut(&anonymous_key(ap))
                        .expect("every view was counted");
                    let c = classify_anonymous(known, *s, app);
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
                    let app_pages = anonymous_full(s.charge(app), *s, &c);
                    full.add(PageKind::Mapped, c.sharing, app_pages);
                    if c.inferred && c.sharing != Sharing::Unknown {
                        inferred.add(share, 1);
                        full.inferred += app_pages;
                    }
                    if c.estimated {
                        estimated.add(share, 1);
                        full.estimated += app_pages;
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
        processes[i] = ProcessAttribution {
            cache_misses_per_sec: None,
            pid: p.info.pid,
            parent_pid: p.info.parent_pid,
            create_time: p.info.create_time,
            name: p.info.name.clone(),
            role: roles[i].take(),
            window_titles: p.info.window_titles.clone(),
            path: p.info.path.clone(),
            services: p.info.services.clone(),
            command_line: p.info.command_line.clone(),
            accessible: p.pages.is_some(),
            usage,
            private_commit: p.private_commit,
            exclusive_shared: exclusive_pages * page,
            anonymous: anonymous_pages * page,
        };
    }

    for (app, full) in apps.iter_mut().zip(&app_full) {
        full.apply(&mut app.usage, page);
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
        cache_issue: None,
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

    fn infos(scan: &WorkingSetScan) -> Vec<ProcessInfo> {
        scan.processes.iter().map(|p| p.info.clone()).collect()
    }

    /// [`super::attribute`] grouped by a map of exactly the scanned processes.
    fn attribute(scan: &WorkingSetScan) -> Attribution {
        super::attribute(scan, &AppMap::of(&infos(scan)))
    }

    fn pages_shared_across_apps(scan: &WorkingSetScan) -> Vec<Vec<usize>> {
        super::pages_shared_across_apps(scan, &AppMap::of(&infos(scan)))
    }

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
    fn memory_keeps_each_image_path_and_distinguishes_unknown_services_from_none() {
        let mut parent = proc(10, "app.exe", 1, vec![]);
        parent.info.path = Some(r"C:\Main\app.exe".into());
        let mut helper = child_of(proc(11, "helper.exe", 1, vec![]), 10);
        helper.info.path = Some(r"D:\Tools\helper.exe".into());
        helper.info.services = Some(vec![]);
        let result = attribute(&scan(vec![parent, helper]));
        assert_eq!(result.processes[0].services, None);
        assert_eq!(result.processes[1].services, Some(vec![]));
        assert_eq!(
            result.processes[1].path.as_deref(),
            Some(r"D:\Tools\helper.exe")
        );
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

    fn allocation(pages: u64, users: &[u32]) -> GpuAllocation {
        GpuAllocation {
            adapter: 1,
            resident: true,
            creator: 1,
            size: pages * PAGE,
            users: users.to_vec(),
            ..Default::default()
        }
    }

    #[test]
    fn device_allocations_are_freed_only_with_the_last_user() {
        let mut a = attribute(&scan(vec![
            proc(1, "a.exe", 1, vec![]),
            proc(2, "a.exe", 2, vec![]),
            proc(3, "b.exe", 3, vec![]),
        ]));
        let allocations = [
            allocation(5, &[]), // creator only
            allocation(12, &[1, 2]),
            allocation(30, &[1, 2, 3]),
            allocation(8, &[1, 99]), // an unscanned user
            GpuAllocation {
                resident: false,
                ..allocation(50, &[1])
            },
            GpuAllocation {
                adapter: 2,
                ..allocation(50, &[2])
            },
        ];
        for _ in 0..2 {
            a.add_device_allocations(&allocations, &[1], &[]);
            let first = app(&a, "a.exe");
            assert_eq!(first.usage.device, (5 + 12 + 20 + 4) * PAGE);
            assert_eq!(first.total(SharedMode::Fair), 44 * PAGE);
            assert_eq!(first.freed_if_closed(), (3 + 5 + 12) * PAGE);
            assert_eq!(a.processes[0].freed_if_ended(), 6 * PAGE);
            assert_eq!(a.processes[1].freed_if_ended(), 2 * PAGE);
            assert_eq!(app(&a, "b.exe").freed_if_closed(), 3 * PAGE);
            assert_eq!(app(&a, "b.exe").usage.device_unmapped, 10 * PAGE);
        }
        a.add_device_memory(&HashMap::new());
        assert_eq!(app(&a, "a.exe").freed_if_closed(), 3 * PAGE);
    }

    #[test]
    fn mapped_device_pages_are_deducted_before_estimating_release() {
        let mut a = attribute(&scan(vec![
            with_anonymous(proc(1, "a.exe", 0, vec![]), 12, 12, 1),
            proc(2, "a.exe", 0, vec![]),
            proc(3, "b.exe", 0, vec![]),
        ]));
        a.add_device_allocations(
            &[
                allocation(2, &[1]),
                allocation(10, &[1, 2]),
                allocation(30, &[1, 3]),
            ],
            &[1],
            &[],
        );
        // One process may map the entire allocation shared with its sibling.
        assert_eq!(a.processes[0].freed_if_ended(), 12 * PAGE);
        assert_eq!(a.processes[0].usage.device_uncertain, 2 * PAGE);
        let first = app(&a, "a.exe");
        assert_eq!(first.freed_if_closed(), 12 * PAGE);
        assert_eq!(first.usage.device_uncertain, 12 * PAGE);
        assert_eq!(first.total(SharedMode::Fair), 27 * PAGE);
    }

    #[test]
    fn one_user_mapping_a_shared_surface_covers_the_other_users_too() {
        let mut a = attribute(&scan(vec![
            with_anonymous(proc(1, "a.exe", 0, vec![]), 12, 12, 1),
            proc(2, "b.exe", 0, vec![]),
            proc(3, "c.exe", 0, vec![]),
        ]));
        for pages in [12, 15] {
            a.add_device_allocations(&[allocation(pages, &[1, 2, 3])], &[1], &[]);
            assert_eq!(a.processes[0].usage.device_unmapped, 0);
            assert_eq!(
                a.processes[1].usage.device_unmapped,
                (pages - 12) * PAGE / 2
            );
            assert_eq!(
                a.processes[2].usage.device_unmapped,
                (pages - 12) * PAGE / 2
            );
            assert_eq!(
                a.apps
                    .iter()
                    .map(|a| a.total(SharedMode::Fair))
                    .sum::<u64>(),
                pages * PAGE
            );
            for app in &a.apps {
                assert_eq!(app.usage.device, pages * PAGE / 3);
                assert_eq!(app.usage.device_freed, 0);
                assert_eq!(app.usage.device_uncertain, 0);
            }
        }
    }

    #[test]
    fn device_memory_in_no_working_set_is_added_as_a_lower_bound() {
        // A process with 10 pages of shared memory without a file (its own: share
        // count 1), 2 private and 30 NPU pages. At most 12 are already counted.
        let mapped = with_anonymous(proc(1, "ai.exe", 2, vec![]), 10, 10, 1);
        let mut unreadable = proc(2, "other.exe", 4, vec![]);
        unreadable.pages = None;
        unreadable.private_working_set = 4 * PAGE;
        let mut a = attribute(&scan(vec![mapped, unreadable]));
        let before = app(&a, "ai.exe").freed_if_closed();
        assert_eq!(before, 12 * PAGE);
        let by_pid: HashMap<u32, u64> = [(1, 30 * PAGE), (2, 5 * PAGE)].into();
        a.add_device_memory(&by_pid);
        // Added twice, counted once.
        a.add_device_memory(&by_pid);

        let ai = app(&a, "ai.exe");
        assert_eq!(ai.usage.device, 30 * PAGE);
        assert_eq!(ai.usage.device_unmapped, 18 * PAGE);
        assert_eq!(ai.usage.device_uncertain, 12 * PAGE);
        assert_eq!(ai.freed_if_closed(), before + 18 * PAGE);
        assert_eq!(ai.total(SharedMode::Fair), 30 * PAGE);
        assert_eq!(ai.usage.sharing_uncertainty(), 12 * PAGE);
        let p = a.processes.iter().find(|p| p.pid == 1).expect("listed");
        assert_eq!(p.freed_if_ended(), 30 * PAGE);
        // The private working set is known even for an unreadable process.
        let other = app(&a, "other.exe");
        assert_eq!(other.usage.device_unmapped, PAGE);
        assert_eq!(other.usage.device_uncertain, 4 * PAGE);
        assert_eq!(other.freed_if_closed(), 5 * PAGE);
    }

    #[test]
    fn private_npu_buffers_do_not_hide_gpu_allocations() {
        let mut a = attribute(&scan(vec![proc(1, "ai.exe", 143, vec![])]));
        let model = allocation(128, &[1]);
        let gpu = GpuAllocation {
            adapter: 2,
            ..allocation(32, &[1])
        };
        a.add_device_allocations(&[model, gpu], &[2], &[1]);
        let ai = app(&a, "ai.exe");
        assert_eq!(ai.usage.device, 160 * PAGE);
        assert_eq!(ai.usage.device_uncertain, 128 * PAGE);
        assert_eq!(ai.usage.device_unmapped, 32 * PAGE);
        assert_eq!(ai.total(SharedMode::Fair), 175 * PAGE);
        assert_eq!(ai.freed_if_closed(), 175 * PAGE);
        assert_eq!(a.processes[0].freed_if_ended(), 175 * PAGE);
    }

    #[test]
    fn device_memory_mapped_from_a_file_is_not_counted_twice() {
        // The Intel NPU driver runs a compiled model from its cache file, mapped
        // into the process: the NPU's memory is those file pages (measured with
        // tests/npu_memory.rs). Here 20 pages of a mapped file and 30 of NPU
        // memory plus 2 private pages. At most 22 are already counted.
        let model: Vec<SharedFilePage> = (0..20)
            .map(|page| SharedFilePage {
                page: FilePage { file: 1, page },
                kind: PageKind::Mapped,
            })
            .collect();
        let mut code_pages = vec![code(0, 0)];
        code_pages.extend(model);
        let mut a = attribute(&scan(vec![proc(1, "ai.exe", 2, code_pages)]));
        let before = app(&a, "ai.exe").freed_if_closed();
        assert_eq!(before, 23 * PAGE);
        a.add_device_memory(&[(1, 30 * PAGE)].into());

        let ai = app(&a, "ai.exe");
        assert_eq!(ai.usage.device_unmapped, 8 * PAGE);
        assert_eq!(ai.usage.device_uncertain, 22 * PAGE);
        assert_eq!(ai.freed_if_closed(), before + 8 * PAGE);
        // Code pages cannot hold device memory.
        assert_eq!(ai.usage.sharing_uncertainty(), 22 * PAGE);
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
        // Both processes have both pages, but they are two pages in either mode.
        assert_eq!(
            chrome.usage.shared_within_app,
            Shared {
                fair: 2 * PAGE,
                full: 2 * PAGE
            }
        );
        assert_eq!(chrome.usage.shared_with_other_apps, Shared::default());
        assert_eq!(chrome.freed_if_closed(), 12 * PAGE);
        assert_eq!(chrome.total(SharedMode::Fair), 12 * PAGE);
        assert_eq!(chrome.total(SharedMode::Full), 12 * PAGE);
        // Each process on its own is still charged its whole working set in full.
        assert_eq!(a.processes[0].usage.shared_within_app.full, 2 * PAGE);
        assert_eq!(a.processes[1].usage.shared_within_app.full, 2 * PAGE);
        assert_eq!(
            chrome.modules,
            [AppModule {
                module: 1,
                fair: 2 * PAGE
            }]
        );
    }

    #[test]
    fn page_shared_with_other_apps_is_split_by_process_and_charged_once_per_app() {
        // a.exe has three of the four processes with ntdll page 0; its a.dll page is
        // shared only among its own processes.
        let parent = proc(1, "a.exe", 2, vec![code(0, 0), code(1, 0)]);
        let child = child_of(proc(2, "a.exe", 1, vec![code(0, 0), code(1, 0)]), 1);
        let grandchild = child_of(proc(3, "a.exe", 1, vec![code(0, 0)]), 2);
        let a = attribute(&scan(vec![
            parent,
            child,
            grandchild,
            proc(4, "b.exe", 3, vec![code(0, 0)]),
        ]));
        let (app_a, app_b) = (app(&a, "a.exe"), app(&a, "b.exe"));
        assert_eq!(app_a.processes.len(), 3);

        // Fair: by process, so a.exe takes three quarters of the page.
        assert_eq!(app_a.usage.shared_with_other_apps.fair, 3 * PAGE / 4);
        assert_eq!(app_b.usage.shared_with_other_apps.fair, PAGE / 4);
        // Full: once for each application that has it.
        assert_eq!(app_a.usage.shared_with_other_apps.full, PAGE);
        assert_eq!(app_b.usage.shared_with_other_apps.full, PAGE);
        // Pages shared within a.exe count once in both modes.
        assert_eq!(
            app_a.usage.shared_within_app,
            Shared {
                fair: PAGE,
                full: PAGE
            }
        );
        assert_eq!(
            app_a.total(SharedMode::Fair),
            4 * PAGE + PAGE + 3 * PAGE / 4
        );
        assert_eq!(app_a.total(SharedMode::Full), 4 * PAGE + 2 * PAGE);

        // Fair totals still add up to the distinct resident pages.
        let fair: u64 = a
            .apps
            .iter()
            .map(|x| x.usage.shared_total(SharedMode::Fair))
            .sum();
        assert_eq!(fair, 2 * PAGE);
        // Freed: private and the pages shared only within the app.
        assert_eq!(app_a.freed_if_closed(), 5 * PAGE);
        assert_eq!(app_b.freed_if_closed(), 3 * PAGE);
    }

    #[test]
    fn app_counts_a_page_once_when_its_processes_are_apart_in_the_scan() {
        let a = attribute(&scan(vec![
            with_anonymous(proc(11, "a.exe", 0, vec![code(0, 0)]), 2, 2, 3),
            with_anonymous(proc(12, "b.exe", 0, vec![code(0, 0)]), 2, 2, 3),
            with_anonymous(proc(13, "a.exe", 0, vec![code(0, 0)]), 2, 2, 3),
        ]));
        let pids: Vec<_> = a.processes.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [11, 12, 13]);
        for image in ["a.exe", "b.exe"] {
            // One ntdll page and one two-page section, shared by all three.
            assert_eq!(
                app(&a, image).usage.shared_with_other_apps.full,
                3 * PAGE,
                "{image}"
            );
        }
        assert_eq!(app(&a, "a.exe").usage.shared_with_other_apps.fair, 2 * PAGE);
    }

    #[test]
    fn app_full_and_fair_amounts_shared_within_it_agree() {
        // Four views with the same contents and two sharers each: two sections of
        // four pages, all in one application.
        // Instances of one program are one application.
        let procs: Vec<_> = (11..=14)
            .map(|pid| with_anonymous(proc(pid, "a.exe", 0, vec![code(1, pid)]), 4, 4, 2))
            .collect();
        let a = attribute(&scan(procs));
        let app = &a.apps[0];
        assert_eq!(app.processes.len(), 4);
        // Four own a.dll pages and eight section pages.
        assert_eq!(
            app.usage.shared_within_app,
            Shared {
                fair: 12 * PAGE,
                full: 12 * PAGE
            }
        );
        assert_eq!(app.freed_if_closed(), 12 * PAGE);
        assert_eq!(app.total(SharedMode::Full), app.total(SharedMode::Fair));
    }

    #[test]
    fn cpu_and_memory_agree_on_applications_through_one_map() {
        use crate::model::app_cpu::{app_cpu, CpuReading, ProcessReading};
        use crate::model::process_map::ProcessMap;

        let parent = child_of(proc(10, "Code.exe", 2, vec![]), 1);
        let child = child_of(proc(11, "node.exe", 3, vec![]), 10);
        let mut map = ProcessMap::new();

        // The CPU sample sees both processes.
        let both = CpuReading {
            processes: [&parent, &child]
                .iter()
                .map(|p| ProcessReading {
                    info: p.info.clone(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        map.update(&[parent.info.clone(), child.info.clone()], 100);
        let cpu = app_cpu(&both, &both, &[], Duration::from_secs(1), 1, map.apps());
        let cpu_key = |pid: u32| {
            cpu.apps
                .iter()
                .find(|a| a.processes.iter().any(|&p| cpu.processes[p].pid == pid))
                .map(|a| a.key.as_str())
        };
        assert_eq!(cpu_key(11), Some("app:code.exe"));

        // The parent exits before the scan, which sees only the child.
        map.update(std::slice::from_ref(&child.info), 200);
        let memory = super::attribute(&scan(vec![child.clone()]), map.apps());
        assert_eq!(memory.apps[0].key, "app:code.exe", "as on the CPU page");
        // Grouped by its own list alone, the scan would have made it an application.
        assert_eq!(attribute(&scan(vec![child])).apps[0].key, "app:node.exe");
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
                full: 8 * PAGE
            }
        );
        assert_eq!(app.freed_if_closed(), 8 * PAGE);
        assert_eq!(
            app.usage.sharers_inferred,
            Shared {
                fair: 8 * PAGE,
                full: 8 * PAGE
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
        // Both views are of one section: four pages in full, not eight.
        assert_eq!(
            app.usage.shared_unknown,
            Shared {
                fair: 8 * PAGE / 3,
                full: 4 * PAGE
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
                full: 2 * PAGE
            }
        );
        assert!(a.apps[0].usage.fair_share_uncertainty() > 0);

        procs.truncate(3);
        let a = attribute(&scan(procs));
        assert_eq!(a.apps[0].usage.shared_unknown.full, 2 * PAGE);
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
                full: 8 * PAGE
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
        let mut child = with_anonymous(proc(3, "a.exe", 1, vec![code(0, 0), code(1, 3)]), 3, 3, 3);
        child.pages.as_mut().expect("accessible").file_pages[1].kind = PageKind::ImageData;
        let a = attribute(&scan(vec![
            p,
            proc(2, "b.exe", 1, vec![code(0, 0)]),
            child_of(child, 1),
        ]));
        assert_eq!(app(&a, "a.exe").processes.len(), 2);
        let usages = a
            .processes
            .iter()
            .map(|p| (format!("pid {}", p.pid), &p.usage))
            .chain(a.apps.iter().map(|x| (x.image.clone(), &x.usage)));
        for (name, usage) in usages {
            for mode in [SharedMode::Fair, SharedMode::Full] {
                let by_kind: u64 = PageKind::ALL.iter().map(|&k| usage.kind(k, mode)).sum();
                assert_eq!(by_kind, usage.total(mode), "{name} {mode:?}");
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
