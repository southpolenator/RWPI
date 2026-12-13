//! Page-level working-set scan of all processes.
//!
//! For each process, `QueryWorkingSet` lists its resident pages with a "shareable"
//! flag and the kernel's share count. Shareable pages in file-backed regions
//! (`MEM_IMAGE`, `MEM_MAPPED`) are identified by mapped file and page offset, so
//! sharers can be counted exactly across processes; see `crate::model::attribution`.
//!
//! Needs `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`. Without elevation only the
//! user's own processes can be opened; elevated, `SeDebugPrivilege` is enabled so
//! everything except protected processes can be.

#[cfg(windows)]
pub use imp::WorkingSetCollector;
#[cfg(not(windows))]
pub use stub::WorkingSetCollector;

/// Optional parts of a scan, which cost time but do not change private, total or
/// "freed" figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanDetail {
    /// Read the contents of shared memory without a file whose matching views are
    /// in different applications, so views of different sections of the same size
    /// are told apart. Off, such views are matched by size and position only: more
    /// sharers are estimates, and unrelated sections of one size can be taken as
    /// shared.
    pub match_contents: bool,
    /// Classify private pages by content (code, image data, JIT, heap), which
    /// needs a region query for every region holding only private pages. Off,
    /// they are counted as `PageScan::private_unclassified`.
    pub classify_private: bool,
}

impl Default for ScanDetail {
    fn default() -> Self {
        Self {
            match_contents: true,
            classify_private: true,
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::c_void;
    use std::hash::Hasher;
    use std::mem::size_of;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use crate::model::apps::ProcessInfo;
    use crate::model::attribution::{
        pages_shared_across_apps, AnonymousPage, FilePage, PageKind, PageScan, ProcessScan,
        SharedFilePage, WorkingSetScan,
    };
    use crate::model::hash::{FastHasher, FastMap};
    use crate::model::process_map::{AppMap, ProcessId, ProcessMap};
    use anyhow::Context;
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_BAD_LENGTH, ERROR_NOT_ALL_ASSIGNED, HANDLE, LUID,
    };
    use windows::Win32::Security::{
        AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_DEBUG_NAME,
        SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY,
    };
    use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows::Win32::System::Memory::{
        MemoryRegionInfo, QueryVirtualMemoryInformation, VirtualQueryEx, MEMORY_BASIC_INFORMATION,
        MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, PAGE_TYPE, WIN32_MEMORY_REGION_INFORMATION,
    };
    use windows::Win32::System::ProcessStatus::{
        GetMappedFileNameW, QueryWorkingSet, QueryWorkingSetEx,
    };
    use windows::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_INFORMATION,
        PROCESS_VM_READ,
    };

    use super::ScanDetail;
    use crate::collectors::identity::IdentityResolver;
    use crate::collectors::process::{ProcessEntry, ProcessLister};

    /// `PSAPI_WORKING_SET_BLOCK` bit fields.
    const SHARE_COUNT_SHIFT: usize = 5;
    const SHARE_COUNT_MASK: usize = 0b111;
    const SHARED_BIT: usize = 1 << 8;

    /// Most scanning threads.
    const MAX_THREADS: usize = 4;

    /// Working buffers of one scanning thread.
    #[derive(Default)]
    struct Buffers {
        /// `PSAPI_WORKING_SET_INFORMATION`: entry count followed by the entries.
        ws: Vec<usize>,
        names: Vec<u16>,
        /// Pages read for hashing their contents.
        read: Vec<u64>,
        /// Pages whose share counts are queried (`QueryWorkingSetEx`).
        ex: Vec<WorkingSetExEntry>,
    }

    /// A process's working set as classified in an earlier scan.
    struct Cached {
        create_time: u64,
        page_faults: u32,
        /// Bytes, from the process list.
        working_set: u64,
        /// Processor cycles of its threads, from the process list.
        cycles: u64,
        entries: EntriesKey,
        /// File indices refer to the collector's `files`; contents are not read
        /// (all 0), share counts are those of the latest scan.
        pages: PageScan,
        /// Addresses of `pages.anonymous_pages`, ascending.
        anonymous_vas: Vec<usize>,
        /// Hashes of `pages.anonymous_pages` as of the latest scan, where known.
        contents: Vec<Option<u64>>,
    }

    impl Cached {
        /// Whether the process's working set cannot have changed since it was
        /// cached: the same instance, no page fault (a page enters a working set
        /// only through one), the same size (pages leave it only by shrinking it)
        /// and no processor time (nothing of it ran to change a page's protection,
        /// which `QueryWorkingSet` reports and classification uses).
        fn unchanged(&self, entry: &ProcessEntry) -> bool {
            self.create_time == entry.create_time
                && self.page_faults == entry.page_faults
                && self.working_set == entry.memory.working_set
                && self.cycles == entry.cpu.cycles
        }
    }

    /// Identifies a working set's entries, ignoring share counts (which change when
    /// other processes map or unmap a page).
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct EntriesKey {
        len: usize,
        hash: u64,
    }

    /// The outcome of scanning one process.
    struct Scanned {
        pages: PageScan,
        anonymous_vas: Vec<usize>,
        /// Hashes of `pages.anonymous_pages` known from earlier scans.
        contents: Vec<Option<u64>>,
        cached: Cached,
        reused: bool,
        /// Reused without reading the working set ([`Cached::unchanged`]).
        skipped: bool,
        /// Verification only: the reused classification differed from a fresh one.
        mismatch: bool,
    }

    pub struct WorkingSetCollector {
        lister: ProcessLister,
        identity: IdentityResolver,
        page_size: u64,
        /// See [`WorkingSetScan::share_counts_exact`].
        share_counts_exact: bool,
        /// One per scanning thread.
        buffers: Vec<Buffers>,
        /// Paths of mapped files; kept across scans so cached classifications stay
        /// valid. Pruned when mostly unused (see `prune_files`).
        files: FileTable,
        /// By PID, of the processes read in the last scan.
        cache: HashMap<u32, Cached>,
        /// See [`set_recheck_interval`](Self::set_recheck_interval).
        recheck: Option<Duration>,
        detail: ScanDetail,
        /// When every process was last classified afresh; `None` forces it.
        last_full: Option<Instant>,
        /// Classify reused processes afresh too and count differences.
        #[cfg(test)]
        verify_reuse: bool,
        #[cfg(test)]
        reuse_mismatches: usize,
        /// Verification: groups whose reused contents split views differently
        /// from contents read afresh.
        #[cfg(test)]
        content_mismatches: usize,
        #[cfg(test)]
        last_stats: ScanStats,
    }

    /// Pages that can match each other: view size, page in the view and, when
    /// exact, share count; see [`WorkingSetCollector::hash_contents`].
    type ContentGroup = (u32, u32, Option<u8>);

    /// What the latest scan reused.
    #[cfg(test)]
    #[derive(Debug, Default, Clone, Copy)]
    struct ScanStats {
        skipped: usize,
        contents_read: usize,
        contents_reused: usize,
    }

    /// How [`scan_process`] scans.
    #[derive(Clone, Copy)]
    struct ProcessOptions {
        /// Classify reused processes afresh too and compare.
        verify: bool,
        page_size: u64,
        classify_private: bool,
        share_counts_exact: bool,
    }

    impl WorkingSetCollector {
        pub fn new() -> anyhow::Result<Self> {
            // The kernel reports real share counts of pagefile-backed pages only to
            // callers that can enable SeDebugPrivilege (administrators).
            let elevated = enable_debug_privilege();
            if elevated {
                tracing::info!("SeDebugPrivilege enabled; scanning all processes");
            } else {
                tracing::info!("not elevated; only the current user's processes are scanned");
            }
            let mut info = SYSTEM_INFO::default();
            // SAFETY: `info` is a valid, writable SYSTEM_INFO.
            unsafe { GetSystemInfo(&mut info) };
            // The work is system calls into other processes, which run in parallel;
            // half the logical processors keeps the monitor from loading the whole
            // machine every refresh.
            let threads = std::thread::available_parallelism()
                .map_or(1, |n| (n.get() / 2).clamp(1, MAX_THREADS));
            Ok(Self {
                lister: ProcessLister::default(),
                identity: IdentityResolver::new(),
                page_size: u64::from(info.dwPageSize),
                share_counts_exact: elevated,
                buffers: (0..threads).map(|_| Buffers::default()).collect(),
                files: FileTable::default(),
                cache: HashMap::new(),
                recheck: None,
                detail: ScanDetail::default(),
                last_full: None,
                #[cfg(test)]
                verify_reuse: false,
                #[cfg(test)]
                reuse_mismatches: 0,
                #[cfg(test)]
                content_mismatches: 0,
                #[cfg(test)]
                last_stats: ScanStats::default(),
            })
        }

        /// How often every process is classified afresh, reused or not; `None`:
        /// only in the first scan (and after the file table is pruned).
        ///
        /// Reuse is exact except in one case: a mapped file renamed while mapped (as
        /// updaters do with in-use DLLs) keeps its old name in a reused process.
        /// That lasts only while the process stays completely idle, since any page
        /// fault has it classified afresh; a periodic recheck bounds it for good.
        /// How much detail scans collect; see [`ScanDetail`]. Changing whether
        /// private pages are classified makes the next scan classify everything
        /// afresh, since reused classifications were made the other way.
        pub fn set_detail(&mut self, detail: ScanDetail) {
            if detail.classify_private != self.detail.classify_private {
                self.cache.clear();
                self.last_full = None;
            }
            self.detail = detail;
        }

        pub fn set_recheck_interval(&mut self, every: Option<Duration>) {
            self.recheck = every;
        }

        /// Scans every process's working set. The process list it reads updates
        /// `map`, which tells which views are shared across applications.
        pub fn scan(&mut self, map: &mut ProcessMap) -> anyhow::Result<WorkingSetScan> {
            let start = Instant::now();
            let entries = self.lister.entries()?;
            let infos = self.identity.identify(&entries, None);
            map.update(&infos, crate::collectors::power::filetime_now());
            self.scan_listed(start, &entries, infos, map.apps())
        }

        /// Scans every process's working set, grouped by `known` (a caller's
        /// [`ProcessMap::known`]): processes it lists take its identity, others
        /// are grouped on their own. Returns the scan and the grouping.
        pub fn scan_for(
            &mut self,
            known: &[ProcessInfo],
        ) -> anyhow::Result<(WorkingSetScan, AppMap)> {
            let start = Instant::now();
            let entries = self.lister.entries()?;
            let by_id: HashMap<ProcessId, &ProcessInfo> = known
                .iter()
                .map(|info| (ProcessId::of(info), info))
                .collect();
            let infos = self
                .identity
                .identify(&entries, None)
                .into_iter()
                .map(|own| {
                    by_id
                        .get(&ProcessId::of(&own))
                        .map_or(own, |&info| info.clone())
                })
                .collect();
            let apps = AppMap::of(known);
            let scan = self.scan_listed(start, &entries, infos, &apps)?;
            Ok((scan, apps))
        }

        fn scan_listed(
            &mut self,
            start: Instant,
            entries: &[ProcessEntry],
            infos: Vec<ProcessInfo>,
            apps: &AppMap,
        ) -> anyhow::Result<WorkingSetScan> {
            let full = match (self.last_full, self.recheck) {
                (None, _) => true,
                (Some(last), Some(every)) => last.elapsed() >= every,
                (Some(_), None) => false,
            };
            if full {
                self.last_full = Some(start);
            }
            #[cfg(test)]
            let verify = self.verify_reuse;
            #[cfg(not(test))]
            let verify = false;

            let options = ProcessOptions {
                verify,
                page_size: self.page_size,
                classify_private: self.detail.classify_private,
                share_counts_exact: self.share_counts_exact,
            };
            let cache = &self.cache;
            let files = Mutex::new(std::mem::take(&mut self.files));
            let entries_ref = entries;
            let results = parallel(&mut self.buffers, entries.len(), |i, buffers| {
                let entry = &entries_ref[i];
                let previous = cache.get(&entry.memory.pid).filter(|_| !full);
                scan_process(entry, previous, options, buffers, &files)
            });
            self.files = files
                .into_inner()
                .expect("a scanning thread panicked holding the file table");

            let mut processes = Vec::with_capacity(entries.len());
            let mut anonymous_vas = Vec::with_capacity(entries.len());
            let mut known_contents = Vec::with_capacity(entries.len());
            let mut cache = HashMap::with_capacity(entries.len());
            let mut skipped = 0;
            for ((entry, info), result) in entries.iter().zip(infos).zip(results) {
                let (pages, reused) = match result {
                    Ok(scanned) => {
                        if scanned.mismatch {
                            tracing::warn!(
                                "reused classification of {} ({}) differs from a fresh one",
                                info.name,
                                info.pid
                            );
                            #[cfg(test)]
                            {
                                self.reuse_mismatches += 1;
                            }
                        }
                        skipped += usize::from(scanned.skipped);
                        cache.insert(entry.memory.pid, scanned.cached);
                        anonymous_vas.push(scanned.anonymous_vas);
                        known_contents.push(scanned.contents);
                        (Some(scanned.pages), scanned.reused)
                    }
                    Err(e) => {
                        tracing::trace!("cannot scan {} ({}): {e:#}", info.name, info.pid);
                        anonymous_vas.push(Vec::new());
                        known_contents.push(Vec::new());
                        (None, false)
                    }
                };
                processes.push(ProcessScan {
                    info,
                    private_commit: entry.memory.private_commit,
                    private_working_set: entry.memory.private_working_set,
                    pages,
                    reused,
                });
            }
            self.cache = cache;
            self.prune_files();

            let mut scan = WorkingSetScan {
                page_size: self.page_size,
                files: self.files.paths.clone(),
                processes,
                share_counts_exact: self.share_counts_exact,
                duration: Default::default(),
            };
            let (contents_read, contents_reused) = if self.detail.match_contents {
                self.hash_contents(&mut scan, &anonymous_vas, known_contents, apps)
            } else {
                (0, 0)
            };
            scan.duration = start.elapsed();
            tracing::debug!(
                "working sets: {} processes, {} read, {} skipped (unchanged); contents of {} \
                 pages read, {} reused; {:?}",
                scan.processes.len(),
                scan.processes.iter().filter(|p| p.pages.is_some()).count() - skipped,
                skipped,
                contents_read,
                contents_reused,
                scan.duration
            );
            #[cfg(test)]
            {
                self.last_stats = ScanStats {
                    skipped,
                    contents_read,
                    contents_reused,
                };
            }
            Ok(scan)
        }

        /// Fills in the contents of the pages that need them (see
        /// [`pages_shared_across_apps`]); returns how many pages were read and
        /// how many hashes were reused.
        ///
        /// Pages can only match within a group of one view size, page offset and
        /// (when exact) share count, and contents only tell views of different
        /// sections in such a group apart. A group whose every page is known from
        /// the previous scan (its process reused, its share count unchanged) is
        /// one where no view was mapped or dropped since: which views belong to
        /// one section cannot have changed, so its hashes are reused, all of
        /// them, so they stay comparable. Any other group is read afresh, all of
        /// it. Contents written since do not change the outcome unless they made
        /// two sections' pages read alike or one section's pages differ, which
        /// reading them afresh would have taken for a change of sections.
        fn hash_contents(
            &mut self,
            scan: &mut WorkingSetScan,
            anonymous_vas: &[Vec<usize>],
            known: Vec<Vec<Option<u64>>>,
            apps: &AppMap,
        ) -> (usize, usize) {
            let needed = pages_shared_across_apps(scan, apps);
            let exact = scan.share_counts_exact;
            let group = |page: &AnonymousPage| {
                (
                    page.view_pages,
                    page.page,
                    exact.then_some(page.share_count),
                )
            };
            let mut reusable: FastMap<ContentGroup, bool> = FastMap::default();
            for (i, indices) in needed.iter().enumerate() {
                let Some(pages) = &scan.processes[i].pages else {
                    continue;
                };
                for &k in indices {
                    let known = known[i].get(k).copied().flatten().is_some();
                    *reusable
                        .entry(group(&pages.anonymous_pages[k]))
                        .or_insert(true) &= known;
                }
            }
            #[cfg(test)]
            let verify = self.verify_reuse;
            #[cfg(not(test))]
            let verify = false;
            // Per process, the pages to read: those of groups read afresh (in
            // verification, all of them).
            let mut work: Vec<(usize, Vec<usize>)> = Vec::new();
            let mut reused = 0;
            for (i, indices) in needed.iter().enumerate() {
                let Some(pages) = &scan.processes[i].pages else {
                    continue;
                };
                let reuse = |k: usize| reusable[&group(&pages.anonymous_pages[k])];
                reused += indices.iter().filter(|&&k| reuse(k)).count();
                let read: Vec<usize> = indices
                    .iter()
                    .copied()
                    .filter(|&k| verify || !reuse(k))
                    .collect();
                if !read.is_empty() {
                    work.push((i, read));
                }
            }
            let read = work.iter().map(|(_, indices)| indices.len()).sum::<usize>();
            let page_size = self.page_size as usize;
            let processes = &scan.processes;
            let hashes = parallel(&mut self.buffers, work.len(), |w, buffers| {
                let (i, indices) = &work[w];
                let pid = processes[*i].info.pid;
                // SAFETY: OpenProcess has no memory-safety preconditions.
                let handle = OwnedHandle(unsafe { OpenProcess(PROCESS_VM_READ, false, pid) }.ok()?);
                let vas: Vec<usize> = indices.iter().map(|&k| anonymous_vas[*i][k]).collect();
                Some(hash_pages(handle.0, page_size, &vas, &mut buffers.read))
            });

            // What the next scan may reuse: every hash known now.
            let mut contents = known;
            #[cfg(test)]
            let mut fresh_of_reused: Vec<(ContentGroup, u64, u64)> = Vec::new();
            for ((i, indices), hashes) in work.into_iter().zip(hashes) {
                let Some(pages) = scan.processes[i].pages.as_ref() else {
                    continue;
                };
                for (n, &k) in indices.iter().enumerate() {
                    let hash = hashes.as_ref().map(|h| h[n]);
                    let group = group(&pages.anonymous_pages[k]);
                    if reusable[&group] {
                        // Verification only: the reused hash stays.
                        #[cfg(test)]
                        if let (Some(fresh), Some(old)) = (hash, contents[i][k]) {
                            fresh_of_reused.push((group, old, fresh));
                        }
                        continue;
                    }
                    contents[i][k] = hash;
                }
            }
            #[cfg(test)]
            {
                self.content_mismatches += partition_mismatches(fresh_of_reused);
            }
            for (i, indices) in needed.iter().enumerate() {
                let Some(pages) = scan.processes[i].pages.as_mut() else {
                    continue;
                };
                for &k in indices {
                    pages.anonymous_pages[k].content = contents[i][k].unwrap_or(0);
                }
            }
            for (process, contents) in scan.processes.iter().zip(contents) {
                if let Some(cached) = self.cache.get_mut(&process.info.pid) {
                    if cached.create_time == process.info.create_time {
                        cached.contents = contents;
                    }
                }
            }
            (read, reused)
        }

        /// Drops the file table and the cache when most paths are no longer mapped
        /// (files mapped once, e.g. temporary files), so the table cannot grow
        /// without bound; the next scan then classifies everything afresh.
        fn prune_files(&mut self) {
            const SLACK: usize = 4096;
            if self.files.paths.len() <= SLACK {
                return;
            }
            let mut used = vec![false; self.files.paths.len()];
            for cached in self.cache.values() {
                for page in &cached.pages.file_pages {
                    used[page.page.file as usize] = true;
                }
            }
            let used = used.iter().filter(|&&u| u).count();
            if self.files.paths.len() > 2 * used + SLACK {
                tracing::debug!(
                    "pruning the mapped-file table ({} paths, {used} in use)",
                    self.files.paths.len()
                );
                self.files = FileTable::default();
                self.cache.clear();
                self.last_full = None;
            }
        }
    }

    /// Verification: of `(group, reused hash, fresh hash)` triples, the number of
    /// groups where the reused hashes split pages differently than the fresh
    /// ones would (hashes need not be equal, only pair up one to one).
    #[cfg(test)]
    fn partition_mismatches<G: std::hash::Hash + Eq>(pages: Vec<(G, u64, u64)>) -> usize {
        let mut fresh_of: HashMap<&G, HashMap<u64, u64>> = HashMap::new();
        let mut reused_of: HashMap<&G, HashMap<u64, u64>> = HashMap::new();
        let mut bad: std::collections::HashSet<&G> = std::collections::HashSet::new();
        for (group, reused, fresh) in &pages {
            let f = *fresh_of
                .entry(group)
                .or_default()
                .entry(*reused)
                .or_insert(*fresh);
            let r = *reused_of
                .entry(group)
                .or_default()
                .entry(*fresh)
                .or_insert(*reused);
            if f != *fresh || r != *reused {
                bad.insert(group);
            }
        }
        bad.len()
    }

    /// Runs `work(i, buffers)` for `i` in `0..count` on one thread per element of
    /// `buffers`; returns the results in order of `i`.
    fn parallel<T: Send>(
        buffers: &mut [Buffers],
        count: usize,
        work: impl Fn(usize, &mut Buffers) -> T + Sync,
    ) -> Vec<T> {
        let next = AtomicUsize::new(0);
        let mut results: Vec<(usize, T)> = std::thread::scope(|s| {
            let threads: Vec<_> = buffers
                .iter_mut()
                .map(|buffers| {
                    let (next, work) = (&next, &work);
                    s.spawn(move || {
                        let mut done = Vec::new();
                        loop {
                            let i = next.fetch_add(1, Ordering::Relaxed);
                            if i >= count {
                                return done;
                            }
                            done.push((i, work(i, buffers)));
                        }
                    })
                })
                .collect();
            threads
                .into_iter()
                .flat_map(|t| t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)))
                .collect()
        });
        results.sort_unstable_by_key(|&(i, _)| i);
        results.into_iter().map(|(_, r)| r).collect()
    }

    /// Reads one process's working set and classifies its pages, reusing
    /// `previous` when nothing can have changed.
    ///
    /// When the process list shows the working set unchanged
    /// ([`Cached::unchanged`]), it is not read at all; only exact share counts
    /// are, for the pages without a file. Otherwise it is read, and the
    /// classification reused when the process took no page fault since (a page
    /// enters a working set only through a fault, so no view was replaced) and
    /// the entries (addresses, protection, shared bit) are the same. Share counts
    /// are current either way.
    fn scan_process(
        entry: &ProcessEntry,
        previous: Option<&Cached>,
        options: ProcessOptions,
        buffers: &mut Buffers,
        files: &Mutex<FileTable>,
    ) -> anyhow::Result<Scanned> {
        let ProcessOptions {
            verify,
            page_size,
            classify_private,
            share_counts_exact,
        } = options;
        let pid = entry.memory.pid;
        if let Some(previous) = previous.filter(|p| p.unchanged(entry)) {
            // Exact share counts can change without this process doing anything
            // (another one maps or drops a page it shares); they are the only part
            // that needs reading, and only for its pages without a file.
            let counts = if share_counts_exact {
                // SAFETY: OpenProcess has no memory-safety preconditions.
                unsafe { OpenProcess(PROCESS_QUERY_INFORMATION, false, pid) }
                    .ok()
                    .map(OwnedHandle)
                    .and_then(|handle| {
                        query_share_counts(handle.0, &previous.anonymous_vas, &mut buffers.ex)
                    })
            } else {
                Some(Vec::new())
            };
            if let Some(counts) = counts {
                let mut pages = previous.pages.clone();
                for (page, &count) in pages.anonymous_pages.iter_mut().zip(&counts) {
                    page.share_count = count;
                }
                let mismatch =
                    verify && skipped_differs(entry, previous, &pages, options, buffers, files)?;
                let contents = known_contents(previous, &pages);
                return Ok(Scanned {
                    cached: Cached {
                        create_time: previous.create_time,
                        page_faults: previous.page_faults,
                        working_set: previous.working_set,
                        cycles: previous.cycles,
                        entries: previous.entries,
                        pages: pages.clone(),
                        anonymous_vas: previous.anonymous_vas.clone(),
                        contents: Vec::new(),
                    },
                    pages,
                    anonymous_vas: previous.anonymous_vas.clone(),
                    contents,
                    reused: true,
                    skipped: true,
                    mismatch,
                });
            }
        }
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let handle =
            unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
                .context("OpenProcess")?;
        let handle = OwnedHandle(handle);
        let Buffers { ws, names, .. } = buffers;
        let entries = query_working_set(handle.0, ws)?;
        // Entries hold the page address in their high bits; sorting by entry sorts
        // by address, so the pages of one region are visited consecutively and
        // each region is queried once.
        entries.sort_unstable();
        let key = entries_key(entries);
        let page_mask = !(page_size as usize - 1);

        let reusable = previous.filter(|p| {
            p.create_time == entry.create_time
                && p.page_faults == entry.page_faults
                && p.entries == key
        });
        let (pages, anonymous_vas, contents, reused, mismatch) = match reusable {
            Some(previous) => {
                let mut pages = previous.pages.clone();
                refresh_share_counts(&mut pages, &previous.anonymous_vas, entries, page_mask);
                let mismatch = verify && {
                    let (fresh, fresh_vas) =
                        classify(handle.0, entries, page_size, names, files, classify_private);
                    fresh != pages || fresh_vas != previous.anonymous_vas
                };
                let contents = known_contents(previous, &pages);
                (
                    pages,
                    previous.anonymous_vas.clone(),
                    contents,
                    true,
                    mismatch,
                )
            }
            None => {
                let (pages, vas) =
                    classify(handle.0, entries, page_size, names, files, classify_private);
                let contents = vec![None; vas.len()];
                (pages, vas, contents, false, false)
            }
        };
        Ok(Scanned {
            cached: Cached {
                create_time: entry.create_time,
                page_faults: entry.page_faults,
                working_set: entry.memory.working_set,
                cycles: entry.cpu.cycles,
                entries: key,
                pages: pages.clone(),
                anonymous_vas: anonymous_vas.clone(),
                contents: Vec::new(),
            },
            pages,
            anonymous_vas,
            contents,
            reused,
            skipped: false,
            mismatch,
        })
    }

    /// Verification: whether a skipped process's `pages` differ from its
    /// working set read and classified afresh. The skip was decided on the
    /// process list, which is older than that read; a process that changed in
    /// between (the list says so when read again) is not counted.
    fn skipped_differs(
        entry: &ProcessEntry,
        previous: &Cached,
        pages: &PageScan,
        options: ProcessOptions,
        buffers: &mut Buffers,
        files: &Mutex<FileTable>,
    ) -> anyhow::Result<bool> {
        let pid = entry.memory.pid;
        // SAFETY: OpenProcess has no memory-safety preconditions.
        let handle = OwnedHandle(
            unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
                .context("OpenProcess")?,
        );
        let entries = query_working_set(handle.0, &mut buffers.ws)?;
        entries.sort_unstable();
        let (fresh, fresh_vas) = classify(
            handle.0,
            entries,
            options.page_size,
            &mut buffers.names,
            files,
            options.classify_private,
        );
        let differs = entries_key(entries) != previous.entries
            || fresh != *pages
            || fresh_vas != previous.anonymous_vas;
        if !differs {
            return Ok(false);
        }
        let now = ProcessLister::default().entries()?;
        Ok(now
            .iter()
            .find(|e| e.memory.pid == pid)
            .is_some_and(|now| previous.unchanged(now)))
    }

    /// The contents of `pages.anonymous_pages` (reused from `previous`) known
    /// from earlier scans: those whose share count is unchanged. See
    /// [`WorkingSetCollector::hash_contents`] for why they may be reused.
    fn known_contents(previous: &Cached, pages: &PageScan) -> Vec<Option<u64>> {
        if previous.contents.len() != pages.anonymous_pages.len() {
            return vec![None; pages.anonymous_pages.len()];
        }
        pages
            .anonymous_pages
            .iter()
            .zip(&previous.pages.anonymous_pages)
            .zip(&previous.contents)
            .map(|((now, before), &content)| {
                content.filter(|_| now.share_count == before.share_count)
            })
            .collect()
    }

    /// `PSAPI_WORKING_SET_EX_INFORMATION` (an address and a pointer-sized
    /// `PSAPI_WORKING_SET_EX_BLOCK`), as plain words so buffers can move between
    /// threads.
    type WorkingSetExEntry = [usize; 2];
    const _: () = assert!(
        size_of::<WorkingSetExEntry>()
            == size_of::<windows::Win32::System::ProcessStatus::PSAPI_WORKING_SET_EX_INFORMATION>()
    );
    /// `PSAPI_WORKING_SET_EX_BLOCK` bit fields.
    const EX_VALID_BIT: usize = 1;
    const EX_SHARE_COUNT_SHIFT: usize = 1;
    const EX_SHARED_BIT: usize = 1 << 15;

    /// Share counts of the pages at `vas`, which were resident and shareable when
    /// last scanned; `None` if one of them no longer is (the working set changed
    /// after all) or the query fails.
    fn query_share_counts(
        process: HANDLE,
        vas: &[usize],
        buf: &mut Vec<WorkingSetExEntry>,
    ) -> Option<Vec<u8>> {
        if vas.is_empty() {
            return Some(Vec::new());
        }
        buf.clear();
        buf.extend(vas.iter().map(|&va| [va, 0]));
        let bytes = u32::try_from(size_of_val(buf.as_slice())).ok()?;
        // SAFETY: `buf` holds `vas.len()` PSAPI_WORKING_SET_EX_INFORMATION records
        // (same size and layout, asserted above) with their addresses filled in;
        // the call writes only their attribute words.
        unsafe { QueryWorkingSetEx(process, buf.as_mut_ptr().cast(), bytes) }.ok()?;
        buf.iter()
            .map(|&[_, attributes]| {
                (attributes & EX_VALID_BIT != 0 && attributes & EX_SHARED_BIT != 0)
                    .then_some(((attributes >> EX_SHARE_COUNT_SHIFT) & SHARE_COUNT_MASK) as u8)
            })
            .collect()
    }

    fn entries_key(entries: &[usize]) -> EntriesKey {
        const SHARE_COUNT_BITS: usize = SHARE_COUNT_MASK << SHARE_COUNT_SHIFT;
        let mut hasher = FastHasher::default();
        for &e in entries {
            hasher.write_usize(e & !SHARE_COUNT_BITS);
        }
        EntriesKey {
            len: entries.len(),
            hash: hasher.finish(),
        }
    }

    /// Sets the share counts of `pages.anonymous_pages` (at `vas`, ascending) from
    /// `entries` (sorted).
    fn refresh_share_counts(
        pages: &mut PageScan,
        vas: &[usize],
        entries: &[usize],
        page_mask: usize,
    ) {
        let mut shared = entries.iter().filter(|&&e| e & SHARED_BIT != 0);
        for (page, &va) in pages.anonymous_pages.iter_mut().zip(vas) {
            if let Some(&e) = shared.find(|&&e| e & page_mask == va) {
                page.share_count = ((e >> SHARE_COUNT_SHIFT) & SHARE_COUNT_MASK) as u8;
            }
        }
    }

    /// Classifies a process's resident pages (`entries`, sorted); also returns the
    /// addresses of its `anonymous_pages`, whose contents are not read yet.
    fn classify(
        process: HANDLE,
        entries: &[usize],
        page_size: u64,
        name_buf: &mut Vec<u16>,
        files: &Mutex<FileTable>,
        classify_private: bool,
    ) -> (PageScan, Vec<usize>) {
        if name_buf.is_empty() {
            name_buf.resize(1024, 0);
        }
        let page_mask = !(page_size as usize - 1);
        let mut scan = PageScan::default();
        let mut region: Option<Region> = None;
        let mut mapped_names: HashMap<usize, Option<u32>> = HashMap::new();
        let mut view_sizes: HashMap<usize, usize> = HashMap::new();
        let mut anonymous_vas: Vec<usize> = Vec::new();
        for &e in entries {
            let va = e & page_mask;
            if !classify_private && e & SHARED_BIT == 0 {
                scan.private_unclassified += 1;
                continue;
            }
            if !region.is_some_and(|r| r.contains(va)) {
                region = query_allocation(process, va).map(|mut r| {
                    if r.region_type == MEM_IMAGE || r.region_type == MEM_MAPPED {
                        r.file = *mapped_names.entry(r.alloc).or_insert_with(|| {
                            let name = mapped_file_name(process, r.alloc, name_buf)?;
                            Some(
                                files
                                    .lock()
                                    .expect("a scanning thread panicked holding the file table")
                                    .intern(name),
                            )
                        });
                    }
                    r
                });
            }
            let kind = page_kind(region.map(|r| r.region_type), is_executable(e));
            if e & SHARED_BIT == 0 {
                scan.private_pages[kind.index()] += 1;
                continue;
            }
            let file_page = region.and_then(|r| {
                let page = u32::try_from((va - r.alloc) as u64 / page_size).ok()?;
                Some(FilePage {
                    file: r.file?,
                    page,
                })
            });
            match file_page {
                Some(page) => scan.file_pages.push(SharedFilePage { page, kind }),
                None => {
                    // Pages of an unqueryable region get view size 0; they only
                    // match each other.
                    let (view_pages, page) = region.map_or((0, 0), |r| {
                        let size = r.alloc_size.unwrap_or_else(|| {
                            *view_sizes
                                .entry(r.alloc)
                                .or_insert_with(|| allocation_size(process, r.alloc))
                        });
                        (
                            size / page_size as usize,
                            (va - r.alloc) / page_size as usize,
                        )
                    });
                    anonymous_vas.push(va);
                    scan.anonymous_pages.push(AnonymousPage {
                        view_pages: u32::try_from(view_pages).unwrap_or(u32::MAX),
                        page: u32::try_from(page).unwrap_or(u32::MAX),
                        share_count: ((e >> SHARE_COUNT_SHIFT) & SHARE_COUNT_MASK) as u8,
                        // Read later, and only where needed; see `hash_contents`.
                        content: 0,
                    });
                }
            }
        }
        // A file mapped twice at the same offset is one set of physical pages.
        scan.file_pages.sort_unstable_by_key(|p| p.page);
        scan.file_pages.dedup_by_key(|p| p.page);
        (scan, anonymous_vas)
    }

    /// Classifies a page by the type of its region and whether it is executable.
    fn page_kind(region_type: Option<PAGE_TYPE>, executable: bool) -> PageKind {
        match region_type {
            Some(t) if t == MEM_IMAGE && executable => PageKind::Code,
            Some(t) if t == MEM_IMAGE => PageKind::ImageData,
            Some(t) if t == MEM_MAPPED => PageKind::Mapped,
            _ if executable => PageKind::Jit,
            _ => PageKind::PrivateData,
        }
    }

    /// Whether a working-set entry's protection allows execution. The low three bits
    /// of the protection field are the memory manager's protection code:
    /// 2 = execute, 3 = execute/read, 6 = execute/read/write, 7 = execute/copy-on-write.
    fn is_executable(entry: usize) -> bool {
        matches!(entry & 0b111, 2 | 3 | 6 | 7)
    }

    /// Addresses that share an allocation base and type: a whole allocation, or
    /// where that cannot be queried, one region of it.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Region {
        start: usize,
        end: usize,
        alloc: usize,
        /// Size of the whole allocation, when known.
        alloc_size: Option<usize>,
        region_type: PAGE_TYPE,
        file: Option<u32>,
    }

    impl Region {
        fn contains(&self, va: usize) -> bool {
            (self.start..self.end).contains(&va)
        }
    }

    /// The allocation holding `va`: one `QueryVirtualMemoryInformation` call
    /// for the whole allocation, where `VirtualQueryEx` answers for one region
    /// (a run of one protection) and its size takes a walk over all of them.
    /// Falls back to the region on Windows before 10 1803.
    fn query_allocation(process: HANDLE, va: usize) -> Option<Region> {
        let mut info = WIN32_MEMORY_REGION_INFORMATION::default();
        // SAFETY: `info` is a valid, writable WIN32_MEMORY_REGION_INFORMATION of
        // the given size; the address is only used as a lookup key in the target.
        let queried = unsafe {
            QueryVirtualMemoryInformation(
                process,
                va as *const c_void,
                MemoryRegionInfo,
                (&raw mut info).cast(),
                size_of::<WIN32_MEMORY_REGION_INFORMATION>(),
                None,
            )
        };
        if queried.is_err() {
            return query_region(process, va).map(|mbi| Region {
                start: mbi.BaseAddress as usize,
                end: mbi.BaseAddress as usize + mbi.RegionSize,
                alloc: mbi.AllocationBase as usize,
                alloc_size: None,
                region_type: mbi.Type,
                file: None,
            });
        }
        let alloc = info.AllocationBase as usize;
        // SAFETY: every variant of the union is a u32 of flag bits.
        let flags = unsafe { info.Anonymous.Flags };
        let region_type = if flags & REGION_MAPPED_IMAGE != 0 {
            MEM_IMAGE
        } else if flags & REGION_PRIVATE != 0 {
            MEM_PRIVATE
        } else {
            MEM_MAPPED
        };
        Some(Region {
            start: alloc,
            end: alloc + info.RegionSize,
            alloc,
            alloc_size: Some(info.RegionSize),
            region_type,
            file: None,
        })
    }

    /// `WIN32_MEMORY_REGION_INFORMATION` flag bits.
    const REGION_PRIVATE: u32 = 1;
    const REGION_MAPPED_IMAGE: u32 = 1 << 2;

    /// Interns mapped-file paths into indices.
    #[derive(Default)]
    struct FileTable {
        paths: Vec<String>,
        index: HashMap<String, u32>,
    }

    impl FileTable {
        fn intern(&mut self, path: String) -> u32 {
            if let Some(&i) = self.index.get(&path) {
                return i;
            }
            let i = self.paths.len() as u32;
            self.paths.push(path.clone());
            self.index.insert(path, i);
            i
        }
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            // SAFETY: the handle was returned by OpenProcess and is closed only here.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// Fills `buf` with the process's working set and returns the entries.
    fn query_working_set(process: HANDLE, buf: &mut Vec<usize>) -> anyhow::Result<&mut [usize]> {
        if buf.len() < 2 {
            buf.resize(64 * 1024, 0);
        }
        loop {
            let bytes =
                u32::try_from(buf.len() * size_of::<usize>()).context("buffer too large")?;
            // SAFETY: `buf` is writable for `bytes` bytes and suitably aligned for
            // PSAPI_WORKING_SET_INFORMATION (a usize count followed by usize entries).
            match unsafe { QueryWorkingSet(process, buf.as_mut_ptr().cast(), bytes) } {
                Ok(()) => {
                    let n = buf[0].min(buf.len() - 1);
                    return Ok(&mut buf[1..1 + n]);
                }
                Err(e) if e.code() == ERROR_BAD_LENGTH.to_hresult() => {
                    // The count of entries is reported in the first word; leave
                    // headroom for pages faulted in before the next call.
                    let needed = buf[0];
                    buf.resize(needed + needed / 8 + 1024 + 1, 0);
                }
                Err(e) => return Err(e).context("QueryWorkingSet"),
            }
        }
    }

    fn query_region(process: HANDLE, va: usize) -> Option<MEMORY_BASIC_INFORMATION> {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `mbi` is a valid, writable MEMORY_BASIC_INFORMATION of the given size;
        // the address is only used as a lookup key in the target process.
        let written = unsafe {
            VirtualQueryEx(
                process,
                Some(va as *const c_void),
                &mut mbi,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        (written != 0).then_some(mbi)
    }

    /// Most pages read with one `ReadProcessMemory` call. Each call has a high fixed
    /// cost (attaching to the target's address space), so consecutive pages are read
    /// together.
    const READ_RUN_PAGES: usize = 256;

    /// Hashes of the pages at `vas` (ascending), to tell views of different sections
    /// of the same size apart. Unreadable pages hash to 0.
    fn hash_pages(
        process: HANDLE,
        page_size: usize,
        vas: &[usize],
        buf: &mut Vec<u64>,
    ) -> Vec<u64> {
        let words = page_size / size_of::<u64>();
        let mut hashes = vec![0; vas.len()];
        let mut start = 0;
        while start < vas.len() {
            let mut end = start + 1;
            while end < vas.len()
                && end - start < READ_RUN_PAGES
                && vas[end] == vas[end - 1] + page_size
            {
                end += 1;
            }
            let run = &mut hashes[start..end];
            if read_memory(process, vas[start], run.len() * words, buf) {
                for (hash, data) in run.iter_mut().zip(buf.chunks_exact(words)) {
                    *hash = content_hash(data);
                }
            } else {
                // Part of the run may have left the working set; read page by page.
                for (hash, &va) in run.iter_mut().zip(&vas[start..end]) {
                    if read_memory(process, va, words, buf) {
                        *hash = content_hash(buf);
                    }
                }
            }
            start = end;
        }
        hashes
    }

    /// Reads `words` 64-bit words at `va` in `process` into `buf`.
    fn read_memory(process: HANDLE, va: usize, words: usize, buf: &mut Vec<u64>) -> bool {
        buf.resize(words, 0);
        // SAFETY: `buf` is writable for `words` words; the address is only read in
        // the target process, and a failed or partial read is reported as an error.
        unsafe {
            ReadProcessMemory(
                process,
                va as *const c_void,
                buf.as_mut_ptr().cast(),
                words * size_of::<u64>(),
                None,
            )
        }
        .is_ok()
    }

    /// Not cryptographic: a collision only makes two views look alike. Four
    /// independent FNV-1a lanes, so the multiplications do not wait on each other.
    fn content_hash(words: &[u64]) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut lanes = [0xcbf2_9ce4_8422_2325u64; 4];
        for chunk in words.as_chunks::<4>().0 {
            for (lane, &w) in lanes.iter_mut().zip(chunk) {
                *lane = (*lane ^ w).wrapping_mul(PRIME);
            }
        }
        lanes
            .iter()
            .fold(0, |h: u64, &lane| {
                (h.rotate_left(17) ^ lane).wrapping_mul(PRIME)
            })
            // 0 stands for unreadable.
            .max(1)
    }

    /// Size of the allocation (for a mapped view, the whole view) starting at `base`.
    fn allocation_size(process: HANDLE, base: usize) -> usize {
        let mut size = 0;
        while let Some(mbi) = query_region(process, base + size) {
            if mbi.AllocationBase as usize != base || mbi.RegionSize == 0 {
                break;
            }
            size += mbi.RegionSize;
        }
        size
    }

    fn mapped_file_name(process: HANDLE, address: usize, buf: &mut [u16]) -> Option<String> {
        // SAFETY: `buf` is a valid writable slice; the address is only used as a lookup
        // key in the target process.
        let len = unsafe { GetMappedFileNameW(process, address as *const c_void, buf) } as usize;
        (len != 0).then(|| String::from_utf16_lossy(&buf[..len.min(buf.len())]))
    }

    /// Enables SeDebugPrivilege if the token has it (elevated administrators).
    fn enable_debug_privilege() -> bool {
        let mut token = HANDLE::default();
        // SAFETY: GetCurrentProcess returns a pseudo-handle; `token` is a valid out-pointer.
        if unsafe {
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY,
                &mut token,
            )
        }
        .is_err()
        {
            return false;
        }
        let token = OwnedHandle(token);
        let mut luid = LUID::default();
        // SAFETY: SE_DEBUG_NAME is a static NUL-terminated string; `luid` is a valid
        // out-pointer.
        if unsafe { LookupPrivilegeValueW(None, SE_DEBUG_NAME, &mut luid) }.is_err() {
            return false;
        }
        let privileges = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [LUID_AND_ATTRIBUTES {
                Luid: luid,
                Attributes: SE_PRIVILEGE_ENABLED,
            }],
        };
        // SAFETY: `token` is open with TOKEN_ADJUST_PRIVILEGES and `privileges` is a
        // valid TOKEN_PRIVILEGES; no previous state is requested.
        let adjusted =
            unsafe { AdjustTokenPrivileges(token.0, false, Some(&privileges), 0, None, None) };
        // AdjustTokenPrivileges succeeds even when the token lacks the privilege; that
        // case is only reported through the last error.
        // SAFETY: GetLastError has no preconditions.
        adjusted.is_ok() && unsafe { GetLastError() } != ERROR_NOT_ALL_ASSIGNED
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn classifies_pages() {
            assert_eq!(page_kind(Some(MEM_IMAGE), true), PageKind::Code);
            assert_eq!(page_kind(Some(MEM_IMAGE), false), PageKind::ImageData);
            assert_eq!(page_kind(Some(MEM_MAPPED), false), PageKind::Mapped);
            assert_eq!(page_kind(Some(MEM_PRIVATE), true), PageKind::Jit);
            assert_eq!(page_kind(Some(MEM_PRIVATE), false), PageKind::PrivateData);
            assert_eq!(page_kind(None, false), PageKind::PrivateData);
        }

        #[test]
        fn decodes_executable_protection() {
            // Bits 0..=4 are the protection; higher bits must not matter.
            assert!(is_executable(0x7ff0_1000 | 3));
            assert!(is_executable(6));
            assert!(!is_executable(0x7ff0_1000 | 4));
            assert!(!is_executable(1));
        }

        #[test]
        fn scans_own_process() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let mut map = ProcessMap::new();
            let scan = collector.scan(&mut map).expect("scan");
            let me = scan
                .processes
                .iter()
                .find(|p| p.info.pid == std::process::id())
                .expect("own process listed");
            let pages = me.pages.as_ref().expect("own process is accessible");
            assert!(pages.private_pages[PageKind::PrivateData.index()] > 0);
            assert!(pages.file_pages.iter().any(|p| p.kind == PageKind::Code));
            // Every process maps ntdll.dll and has some of it resident.
            assert!(pages
                .file_pages
                .iter()
                .any(|p| scan.files[p.page.file as usize]
                    .to_lowercase()
                    .ends_with("\\ntdll.dll")));
        }

        fn reused(scan: &WorkingSetScan) -> usize {
            scan.processes.iter().filter(|p| p.reused).count()
        }

        /// The claim reuse rests on: when a process took no page fault and its
        /// entries are unchanged, classifying its pages afresh gives the same result.
        /// Checked on the live system: every reused process is also classified
        /// afresh and compared.
        #[test]
        fn reused_classification_equals_a_fresh_one() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let mut map = ProcessMap::new();
            collector.verify_reuse = true;
            let first = collector.scan(&mut map).expect("scan");
            assert_eq!(reused(&first), 0, "nothing to reuse in the first scan");
            let (mut reused, mut skipped, mut readable) = (0, 0, 0);
            let (mut contents_read, mut contents_reused) = (0, 0);
            for _ in 0..3 {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let scan = collector.scan(&mut map).expect("scan");
                reused += self::reused(&scan);
                readable += scan.processes.iter().filter(|p| p.pages.is_some()).count();
                skipped += collector.last_stats.skipped;
                contents_read += collector.last_stats.contents_read;
                contents_reused += collector.last_stats.contents_reused;
            }
            println!(
                "verified {reused} reused of {readable} readable processes, {skipped} of them \
                 skipped; {contents_reused} contents reused, {contents_read} read"
            );
            // Many processes sit idle for a second and a half (services, tray apps).
            assert!(reused > 0, "no process was reused");
            assert!(skipped > 0, "no process was skipped");
            assert!(contents_reused > 0, "no contents were reused");
            assert_eq!(
                collector.reuse_mismatches, 0,
                "of {reused} reused processes"
            );
            // Reused contents split views as contents read afresh do.
            assert_eq!(collector.content_mismatches, 0);
        }

        #[test]
        fn partition_mismatches_compare_groupings_not_values() {
            // Other values, same grouping: (1, 1, 2) as (7, 7, 9).
            assert_eq!(
                partition_mismatches(vec![("a", 1, 7), ("a", 1, 7), ("a", 2, 9)]),
                0
            );
            // Reused alike, fresh different; reused different, fresh alike.
            assert_eq!(partition_mismatches(vec![("a", 1, 7), ("a", 1, 8)]), 1);
            assert_eq!(partition_mismatches(vec![("b", 1, 7), ("b", 2, 7)]), 1);
            // Groups are separate: equal values in two groups mean nothing.
            assert_eq!(partition_mismatches(vec![("a", 1, 7), ("b", 1, 8)]), 0);
        }

        #[test]
        fn contents_are_known_only_where_share_counts_are_unchanged() {
            let page = |share_count| AnonymousPage {
                view_pages: 4,
                page: 0,
                share_count,
                content: 0,
            };
            let previous = Cached {
                create_time: 1,
                page_faults: 0,
                working_set: 0,
                cycles: 0,
                entries: EntriesKey { len: 0, hash: 0 },
                pages: PageScan {
                    anonymous_pages: vec![page(2), page(3), page(4)],
                    ..Default::default()
                },
                anonymous_vas: vec![0x1000, 0x2000, 0x3000],
                contents: vec![Some(10), None, Some(30)],
            };
            let now = PageScan {
                anonymous_pages: vec![page(2), page(3), page(5)],
                ..Default::default()
            };
            assert_eq!(known_contents(&previous, &now), [Some(10), None, None]);
            // Contents never stored (matching was off): none known.
            let unread = Cached {
                contents: Vec::new(),
                ..previous
            };
            assert_eq!(known_contents(&unread, &now), [None, None, None]);
        }

        #[test]
        fn recheck_interval_controls_full_scans() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let mut map = ProcessMap::new();
            collector.scan(&mut map).expect("scan");
            assert!(reused(&collector.scan(&mut map).expect("scan")) > 0);
            collector.set_recheck_interval(Some(Duration::ZERO));
            assert_eq!(reused(&collector.scan(&mut map).expect("scan")), 0);
            assert_eq!(reused(&collector.scan(&mut map).expect("scan")), 0);
            collector.set_recheck_interval(None);
            assert!(reused(&collector.scan(&mut map).expect("scan")) > 0);
        }

        #[test]
        fn entries_key_ignores_share_counts_only() {
            let entries = [0x1000 | SHARED_BIT | 3 << SHARE_COUNT_SHIFT | 1, 0x2000 | 4];
            let mut recounted = entries;
            recounted[0] = 0x1000 | SHARED_BIT | 7 << SHARE_COUNT_SHIFT | 1;
            assert_eq!(entries_key(&entries), entries_key(&recounted));
            let mut reprotected = entries;
            reprotected[1] = 0x2000 | 1;
            assert_ne!(entries_key(&entries), entries_key(&reprotected));
            let mut unshared = entries;
            unshared[0] &= !SHARED_BIT;
            assert_ne!(entries_key(&entries), entries_key(&unshared));
            assert_ne!(entries_key(&entries), entries_key(&entries[..1]));
        }

        #[test]
        fn share_counts_are_taken_from_fresh_entries() {
            let page = |share_count| AnonymousPage {
                view_pages: 4,
                page: 0,
                share_count,
                content: 0,
            };
            let mut pages = PageScan {
                anonymous_pages: vec![page(2), page(2)],
                ..Default::default()
            };
            let shared = |va: usize, count: usize| va | SHARED_BIT | count << SHARE_COUNT_SHIFT;
            // A private page and a shared file page in between are skipped.
            let entries = [
                shared(0x1000, 5),
                0x2000,
                shared(0x3000, 1),
                shared(0x4000, 6),
            ];
            refresh_share_counts(&mut pages, &[0x1000, 0x4000], &entries, !0xfff);
            let counts: Vec<u8> = pages
                .anonymous_pages
                .iter()
                .map(|p| p.share_count)
                .collect();
            assert_eq!(counts, [5, 6]);
        }

        /// Classifies one snapshot of a working set both ways. The process is an
        /// idle child (this one maps and unmaps memory while other tests run, which
        /// would change regions between the two passes).
        #[test]
        fn skipping_private_classification_keeps_sharing_and_totals() {
            // Waits for input that never comes.
            let mut child = std::process::Command::new("cmd.exe")
                .arg("/q")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("start cmd.exe");
            std::thread::sleep(std::time::Duration::from_millis(500));
            // SAFETY: OpenProcess has no memory-safety preconditions.
            let handle = OwnedHandle(
                unsafe {
                    OpenProcess(
                        PROCESS_QUERY_INFORMATION | PROCESS_VM_READ,
                        false,
                        child.id(),
                    )
                }
                .expect("child process"),
            );
            let mut ws = Vec::new();
            let mut entries = query_working_set(handle.0, &mut ws)
                .expect("child working set")
                .to_vec();
            entries.sort_unstable();
            let files = Mutex::new(FileTable::default());
            let mut names = Vec::new();
            let page = 4096;
            let (full, full_vas) = classify(handle.0, &entries, page, &mut names, &files, true);
            let (fast, fast_vas) = classify(handle.0, &entries, page, &mut names, &files, false);
            drop(handle);
            let _ = child.kill();
            let _ = child.wait();
            assert_eq!(fast.file_pages, full.file_pages);
            assert_eq!(fast.anonymous_pages, full.anonymous_pages);
            assert_eq!(fast_vas, full_vas);
            assert_eq!(fast.private_pages, [0; PageKind::COUNT]);
            assert_eq!(full.private_unclassified, 0);
            let classified: u64 = full.private_pages.iter().sum();
            assert!(classified > 0);
            assert_eq!(fast.private_unclassified, classified);
        }

        #[test]
        fn changing_classification_reclassifies_everything() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let mut map = ProcessMap::new();
            collector.verify_reuse = true;
            collector.scan(&mut map).expect("scan");
            assert!(reused(&collector.scan(&mut map).expect("scan")) > 0);
            collector.set_detail(ScanDetail {
                classify_private: false,
                ..ScanDetail::default()
            });
            let scan = collector.scan(&mut map).expect("scan");
            assert_eq!(reused(&scan), 0, "classified the other way before");
            let me = scan
                .processes
                .iter()
                .find(|p| p.info.pid == std::process::id())
                .and_then(|p| p.pages.as_ref())
                .expect("own process");
            assert_eq!(me.private_pages, [0; PageKind::COUNT]);
            assert!(me.private_unclassified > 0);
            // Reuse also holds with classification off.
            assert!(reused(&collector.scan(&mut map).expect("scan")) > 0);
            assert_eq!(collector.reuse_mismatches, 0);
        }

        #[test]
        fn without_content_matching_no_contents_are_read() {
            let mut collector = WorkingSetCollector::new().expect("collector");
            let mut map = ProcessMap::new();
            collector.set_detail(ScanDetail {
                match_contents: false,
                ..ScanDetail::default()
            });
            let scan = collector.scan(&mut map).expect("scan");
            let anonymous: Vec<&AnonymousPage> = scan
                .processes
                .iter()
                .filter_map(|p| p.pages.as_ref())
                .flat_map(|p| &p.anonymous_pages)
                .collect();
            assert!(!anonymous.is_empty());
            assert!(anonymous.iter().all(|p| p.content == 0));
        }

        /// Compares, for every resident page of `pid`, the allocation query with
        /// what `VirtualQueryEx` says (allocation base, type) and with a walk over
        /// the allocation's regions (size); returns (allocations, differences).
        fn compare_allocation_queries(pid: u32) -> Option<(usize, Vec<String>)> {
            // SAFETY: OpenProcess has no memory-safety preconditions.
            let handle = OwnedHandle(
                unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) }
                    .ok()?,
            );
            let mut ws = Vec::new();
            let mut entries = query_working_set(handle.0, &mut ws).ok()?.to_vec();
            entries.sort_unstable();
            let (mut allocations, mut differences) = (0, Vec::new());
            let mut current: Option<Region> = None;
            for e in entries {
                let va = e & !0xfff;
                if current.is_some_and(|r| r.contains(va)) {
                    continue;
                }
                let (Some(region), Some(mbi)) =
                    (query_allocation(handle.0, va), query_region(handle.0, va))
                else {
                    continue;
                };
                allocations += 1;
                let expected = (
                    mbi.AllocationBase as usize,
                    mbi.Type,
                    Some(allocation_size(handle.0, mbi.AllocationBase as usize)),
                );
                let got = (region.alloc, region.region_type, region.alloc_size);
                if got != expected {
                    differences.push(format!("{va:#x}: {got:x?} against {expected:x?}"));
                }
                current = Some(region);
            }
            Some((allocations, differences))
        }

        /// Classification takes allocation base, type and size from one query
        /// per allocation; they must be what the region queries give.
        #[test]
        fn allocation_queries_match_region_queries() {
            let mut child = std::process::Command::new("cmd.exe")
                .arg("/q")
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null())
                .spawn()
                .expect("start cmd.exe");
            std::thread::sleep(std::time::Duration::from_millis(500));
            let idle = compare_allocation_queries(child.id());
            let _ = child.kill();
            let _ = child.wait();
            let (allocations, differences) = idle.expect("child process readable");
            assert!(allocations > 10, "{allocations} allocations");
            assert!(differences.is_empty(), "{differences:#?}");

            // Every readable process: they run, so an allocation may change
            // between the two queries; a difference is reported, and must be rare.
            let mut lister = ProcessLister::default();
            let (mut total, mut differing) = (0, 0);
            for entry in lister.entries().expect("process list") {
                let Some((allocations, differences)) = compare_allocation_queries(entry.memory.pid)
                else {
                    continue;
                };
                total += allocations;
                differing += differences.len();
                for d in differences {
                    println!("{} ({}): {d}", entry.memory.name, entry.memory.pid);
                }
            }
            println!("{differing} of {total} allocations differ");
            assert!(total > 1000, "{total} allocations");
            assert!(differing * 1000 <= total, "{differing} of {total} differ");
        }

        #[test]
        fn parallel_returns_results_in_order() {
            let mut buffers: Vec<Buffers> = (0..3).map(|_| Buffers::default()).collect();
            let results = parallel(&mut buffers, 100, |i, _| i * 2);
            assert_eq!(results, (0..100).map(|i| i * 2).collect::<Vec<_>>());
            assert!(parallel(&mut buffers, 0, |i, _| i).is_empty());
        }
    }
}

#[cfg(not(windows))]
mod stub {
    use crate::model::attribution::WorkingSetScan;

    pub struct WorkingSetCollector;

    impl WorkingSetCollector {
        pub fn new() -> anyhow::Result<Self> {
            anyhow::bail!("working-set scanning is only available on Windows")
        }

        pub fn set_recheck_interval(&mut self, _every: Option<std::time::Duration>) {}

        pub fn set_detail(&mut self, _detail: super::ScanDetail) {}

        pub fn scan(
            &mut self,
            _map: &mut crate::model::process_map::ProcessMap,
        ) -> anyhow::Result<WorkingSetScan> {
            anyhow::bail!("working-set scanning is only available on Windows")
        }
    }
}
