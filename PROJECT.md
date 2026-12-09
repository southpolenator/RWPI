# RWPI – Rust Windows Performance Insights

A native Windows desktop application for monitoring system performance (CPU, memory,
disk, network, GPU, processes), written in Rust with a [GPUI](https://www.gpui.rs/)
user interface.

Target platform: **Windows 10/11, x86_64**. Non-Windows builds only need to compile
(stubs), not to function.

## Repository layout

```
Cargo.toml              workspace manifest, shared dependency versions, profile overrides
crates/
  rwpi-core/            platform-independent data model
    src/apps.rs           grouping of processes into apps, services, Windows components, kernel
    src/attribution.rs    fair attribution of shared pages to processes / applications
    src/cpu.rs            CpuInfo (cores, caches), CpuSample, CpuHistory; format_mhz/uptime/count
    src/hash.rs           FastMap: fast hasher for the page maps
    src/history.rs        History: chart time series with gaps (RAM Usage, CPU)
    src/roles.rs          role of a process within its app (renderer, GPU, …) from its command line
    src/memory.rs         MemorySnapshot, breakdown into categories, app grouping, format_bytes
    src/metric.rs         MetricKind – identifiers of tracked metrics
    src/sample.rs         Sample – one timestamped metric value
    src/store.rs          Store – bounded ring-buffer time series per metric
  rwpi-collectors/      Windows data sources
    src/lib.rs            Collector trait
    src/system.rs         static system info (Windows version via RtlGetVersion)
    src/power.rs          power source (battery or plugged in) and local time
    src/elevation.rs      elevation check and elevated restart (UAC)
    src/memory.rs         MemoryCollector – system memory snapshot (see "Memory data sources")
    src/process.rs        system process list (NtQuerySystemInformation)
    src/identity.rs       process identity: image path, description, services, window titles, command line
    src/working_set.rs    WorkingSetCollector – page-level working-set scan of all processes
    src/cpu.rs            CpuCollector (PDH), cpu_info (see "CPU data sources")
    src/pdh.rs            shared PDH query helpers
    src/disk.rs, network.rs, gpu.rs, etw.rs  (stubs)
  rwpi-app/             GPUI application, binary `rwpi`
    src/main.rs           entry point; GUI subsystem, console attach, logging init
    src/console.rs        attach to parent terminal console
    src/sampler.rs        sampler thread (pausable; periodic or manual schedule; refresh on demand) + forwarding to views
    src/settings.rs       user settings (GPUI global), saved in %APPDATA%\RWPI\settings.txt
    src/restore.rs        window placement / screen handed to an elevated restart
    src/app.rs            GPUI bootstrap, main window, RootView (toolbar, screen picker)
    src/assets.rs         embedded assets (icons) for GPUI
    src/theme.rs          colours / spacing constants
    src/views/            top-level screens (overview, cpu, memory, applications; processes, disk, network are stubs); settings dialog
    assets/icons/         SVG icons embedded by src/assets.rs
    resources/            program icon: rwpi.ico (+ rwpi.png preview), rwpi.rc, make-icon.ps1
    build.rs              embeds resources/rwpi.rc into rwpi.exe (embed-resource)
    src/components/       reusable widgets (toolbar, tooltip, scrollbar, chart: stacked area chart, widgets: panel/heading/segmented helpers)
```

## Architecture

### Crate responsibilities and dependency rules

| Crate | May depend on | Must not |
|-------|---------------|----------|
| `rwpi-core` | std only (plus small pure-Rust crates) | use Win32 APIs or GPUI |
| `rwpi-collectors` | `rwpi-core`, `windows` | use GPUI |
| `rwpi-app` | everything | call Win32 APIs directly, except process-level setup (`console.rs`) |

- All OS data access lives in `rwpi-collectors`. If the UI needs new OS data, add it
  there and expose a safe, platform-neutral API.
- `rwpi-core` stays pure so it can be unit-tested anywhere.
- Windows-only code is gated with `#[cfg(windows)]`, with a `#[cfg(not(windows))]`
  fallback so the workspace still compiles elsewhere.

### Data flow (planned)

```
collectors (background thread, periodic) --Sample--> channel --> core::Store --> app views
```

- Each data source implements `Collector::collect(&mut self, out: &mut Vec<Sample>)`.
- A background sampler drives the collectors on an interval and sends samples to the
  UI side, which appends them to the `Store` and notifies views to re-render.
- Views read from the `Store`; they never call collectors directly.
- Collectors with structured output (e.g. `MemoryCollector`) return a snapshot type
  from `rwpi-core` instead of `Sample`s. Their sampler thread sends snapshots over a
  `std::sync::mpsc` channel; the view polls it from a GPUI task and keeps the latest.
  Collectors holding OS handles are created on the sampler thread, so they need not
  be `Send`.
- One-off static information (e.g. OS version) may be queried directly from
  `rwpi_collectors::system`.

### UI structure

- `RootView` (in `app.rs`) owns the toolbar and the active screen. The window title is
  "Windows Performance Insights".
- Navigation is two-level.
  The toolbar has one tab per area (Overview, CPU, RAM; later Disk, …). An area
  with drill-down views shows them in a strip under the toolbar, centred under the
  area's tab (snapped inside the window near its edges). Hovering the tab of another
  area pops up that area's views in exactly the place its strip would be, so the
  pop-up previews the page and any view is one click away; it closes 150 ms after
  the mouse leaves tab and pop-up. Clicking the tab itself
  opens the area's last shown view. Pages do not repeat the area/view name as
  a title. Toolbar right: a shield + "Administrator" indicator, green when elevated,
  red (click to restart elevated) when not, and a gear button opening Settings.
- Settings (`settings.rs`) are a GPUI global loaded at startup and saved as
  `key = value` lines in `%APPDATA%\RWPI\settings.txt` on every change; views that
  depend on them re-render via `observe_global`. The dialog (`views/settings.rs`)
  is a modal overlay owned by `RootView` while open; Escape, a click outside or
  "Close" dismisses it. GPUI has no text input, so options are segmented choices.
  Options are grouped into tabs (currently Refresh, Scanning, Display; to be
  regrouped by view once there are more). The dialog has a fixed size, shrunk to
  fit a small window, and its tab's content scrolls. It is `deferred` above the
  views strip and pop-up, which are deferred too.
- Icons are SVGs in `crates/rwpi-app/assets/`, compiled in by `assets.rs` (GPUI
  `AssetSource`). Tooltips use `components::tooltip::text`.
- Each screen in `views/` is a GPUI entity implementing `Render`, owned by `RootView`
  as `Entity<…>`.
- Reusable, stateless-ish widgets go in `components/`.
- Colours and sizes come from `theme.rs`; do not hard-code colours in views.
- GPUI has no scrollbar widget; wrap scrolling content in
  `components::scrollbar::scroll_y` (one `ScrollState` per scroll area, kept in the
  view) to get a draggable overlay scrollbar; tables use `scroll_table` with a
  `uniform_list` instead (rows scroll vertically, header and rows together
  horizontally once narrower than the columns need).

### Battery and CPU use

RWPI runs for a long time next to the programs it measures, often on laptops. Its
own CPU time and wake-ups cost battery and disturb the figures it shows, so every
view and collector follows these rules (the current mechanism is described under
"Refresh and battery" and "Scan performance"):

- **Sample only what is visible.** Every sampler is paused while its view is hidden:
  `RootView::show` calls the view's `set_active`. A new view adds itself there.
- **No busy waiting.** Background work goes through `sampler::spawn` with a
  `Schedule`; it sleeps until a sample is due or its control changes. No hand-made
  `loop { sleep(..) }` that polls for state, and no thread or timer that wakes up
  when there is nothing to do.
- **Expensive data is refreshed rarely and on the user's terms.** Anything costing
  more than a few milliseconds per sample (per-process handles, page-level scans,
  `ReadProcessMemory`, UI Automation, walking many objects) gets a configurable
  schedule in Settings, follows the on-battery policy (manual only by default, like
  `Settings::applications_schedule`) and has a refresh button in its view. Cheap
  counters (PDH, `SystemProcessInformation`) may sample every second while visible
  (faster only when the user picks it, like the System view's High speed).
- **Do not redo unchanged work.** Cache results across samples, keyed by process
  instance (PID and creation time), and reuse them only when a cheap signal proves
  nothing changed (as the working-set scan does with page-fault counts and entry
  hashes). Prove reuse with a test that computes the full result as well and
  compares the two.
- **Do not spawn processes** (CLI tools such as `code --status`) to collect data,
  and avoid one-off costs of seconds; per-application detail that needs them
  belongs in an on-demand explorer view, not in an overview.
- **Build only what is visible.** Long lists use `uniform_list`
  (`components::scrollbar::scroll_table`), so a redraw builds and lays out only
  the rows in view; rows then need one fixed height.
- **Render only on change.** Re-render when data or settings change, not on a timer:
  show when data is from as a wall-clock time ("Updated 12:44:17"), not as an age
  that needs ticking. No continuous animations.
- **Bursts over constant load.** Parallel work is fine when it finishes sooner
  (scanning uses half the logical processors, at most 4); constant background load
  is not.
- **Measure.** A new collector or sample is timed in a release build, first sample
  and steady state, and its cost recorded in this file. Cheap checks that only gate
  a policy (the power source) run at most every 30 s.
- Known exception, to be removed: `forward_latest` checks each sampler's channel
  every 200 ms while the app runs.
- Deliberate exception: the System view's sampler keeps running while the view is
  hidden, so the RAM Usage chart has the app's whole history. Hidden, it reads only
  the cheap counters the chart needs (`MemoryCollector::usage`: PDH and
  `GetPerformanceInfo`, ~60 µs), not the process list; measured on Overview, the app
  used ~14 ms of CPU per second with it, as without.
- Deliberate exception: the CPU view's sampler likewise keeps running while the
  view is hidden, so its charts have the app's whole history. Hidden, it reads only
  the per-processor loads (`CpuCollector::usage`: three PDH counter arrays, ~0.23 ms
  of CPU), not speeds or process counts (a full sample ~1.2 ms).

## Key technical decisions

### GPUI

- GPUI is not published on crates.io in usable form; it is a git dependency on the
  Zed repository, **pinned to a specific `rev`** in the root `Cargo.toml`. `gpui` and
  `gpui_platform` must always use the same `rev`.
- The app is created with `gpui_platform::application()` (at this revision
  `gpui::Application::new()` does not exist).
- GPUI's API changes frequently. Bumping the `rev` is a deliberate task: update both
  entries, fix compile errors, and run the app.
- The GPUI source for the pinned revision is in
  `~/.cargo/git/checkouts/zed-*/<rev>/crates/gpui*` — consult it (and its `examples/`)
  instead of guessing the API.

### Windows APIs

- Use the `windows` crate (version in `[workspace.dependencies]`); each crate enables
  only the `Win32_*` / `Wdk_*` features it uses.
- The OS version is read with `RtlGetVersion`, not `GetVersionEx`, which is subject to
  manifest-based version lies.

### Executable, console and logging

- `rwpi.exe` is built with `windows_subsystem = "windows"`: launched from Explorer it
  shows no console.
- On startup `console::attach_parent_console()` keeps inherited stdio if it is valid
  (`cargo run`, IDE tasks, redirection), otherwise attaches to the parent terminal's
  console via `AttachConsole(ATTACH_PARENT_PROCESS)`, except in an elevated
  restart (see "Per-application attribution").
- Logging uses `tracing` with `tracing-subscriber` writing to **stderr**. GPUI's own
  `log` records are forwarded into the same output.
- Use `tracing::{info, warn, error, debug}` for diagnostics, never `println!`.

### Memory data sources

No elevation is needed for the system memory view.

| Data | Source |
|------|--------|
| Free, modified, standby (3 priority groups), pools, driver/code/cache resident, pages written | PDH `\Memory\*` counters via `PdhAddEnglishCounterW` (locale-independent names) |
| Total RAM, commit | `GetPerformanceInfo`; installed RAM via `GetPhysicallyInstalledSystemMemory` |
| Per-process private / full working set, private commit; compression store in RAM; kernel processes | `NtQuerySystemInformation(SystemProcessInformation)`; the store is the `Memory Compression` process; kernel processes as in `apps::is_kernel_process` |
| Compression store contents (data compressed, compressed size) | `NtQuerySystemInformation(SystemStoreInformation)` (class 109), `MemCompressionInfoRequest` version 3; undocumented, layout from System Informer's phnt; works unelevated |
| Page file size, in use, peak | `NtQuerySystemInformation(SystemPageFileInformation)` (class 18, hand-declared layout) |

Private commit is memory promised to a process, not page-file use. Windows exposes no
per-process page-file figure; the Applications view shows "not in working set"
(private commit − private working set), which mixes never-touched, trimmed,
compressed and paged-out pages.

`MemorySnapshot::breakdown` fills categories in a fixed order, clamped so they sum
to total RAM; "Shared & other" is the remainder (shared images, mapped files, page
tables, driver-locked memory). Splitting it further needs per-page working-set data
(see below). The System view groups the categories:

- **In use**: processes (private working sets of user-mode processes), shared
  & other, kernel & drivers (pools, drivers, kernel code and the private working
  sets of kernel processes: System, Registry, Secure System), the active system
  file cache (in the system working set, so in use until trimmed to standby),
  compression store.
- **Cache**: modified, standby.
- **Free**.

In use and cache match Task Manager's "In use" and "Cached".

The bar labels each segment with the first of "type size (share)", "size (share)"
and "size" that fits its width, measured when the segment paints. Clicking a
segment or legend entry shows that category's box (its parts and what it holds;
the compression store and modified list have their own panels) between the bar and
the chart; one box at a time, clicking again hides it. The Commit panel is always
below the chart. The RAM Usage chart stacks installed RAM: hardware reserved, in use, cache, free
(`MemoryHistory`, `components::chart::stacked_area`). One (logical) pixel is half a
second, the fastest update speed, whatever speed is set, so a wider window shows
more history; an hour is kept. Its samples are taken while the app runs, also while
the view is hidden; a pause of more than three sampling intervals (the app was too
busy, or suspended) is a gap. The history is
kept in memory, not saved. Samples are timed on the sampler thread. Hovering the
chart marks the nearest sample and shows its time (to the millisecond) and values
(the chart records where it was painted, `ChartBounds`; the view re-renders only
when the hovered sample changes). The chart's legend repeats the
latest values, so in a narrow window it is dropped instead of wrapped.

The kernel's own memory (pools, drivers, file cache) is in no process's working
set, so the Applications view's Kernel filter, which lists kernel processes, shows
far less than "Kernel & drivers".

The compression store's working set is the part in RAM. Windows reports the data
compressed into the whole store and its compressed size; their ratio, applied to
the working set, estimates the data held in RAM and the RAM saved (as Task Manager
and System Informer do). Compressed size minus working set is the part written to
the page file (it matched page file in use within 1 % when measured). Pages
written comes from `Pages Output/sec` (pages, not write operations) and counts
only writes to disk, not to the store.

Cost, release build (380 processes): a System sample takes ~4.2 ms, of which ~4 ms
is the `SystemProcessInformation` call itself (it returns every thread too, ~775 KB);
PDH collect ~20 µs, `GetPerformanceInfo` ~40 µs, the store query ~3 µs, the page
file query and parsing next to nothing. Opening the PDH query takes ~420 ms, so the
first sample arrives ~0.4 s after the view opens. With the view shown at the normal
speed the app uses ~20 ms of CPU per second against ~15 ms on Overview: ~4 ms
sampling, ~1 ms rendering.

### CPU data sources

The CPU view (single page, toolbar tab "CPU") needs no elevation.

| Data | Source |
|------|--------|
| Name | registry `HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0\ProcessorNameString` |
| Sockets, cores (with efficiency class: P/E cores of hybrid CPUs), logical processors, NUMA nodes, caches | `GetLogicalProcessorInformationEx(RelationAll)` |
| Utilization, total and per logical processor | PDH `\Processor Information(*)\% Processor Utility`, as Task Manager (work relative to nominal speed, capped at 100 %) |
| Kernel part of it | utilization × `% Privileged Time` / `% Processor Time` of the same instance; `% Privileged Utility` does not split the utility consistently (measured 16 of 19 % against 4.7 of 10.8 % by time) |
| Base and current speed | `Processor Frequency` (nominal) × `% Processor Performance` (uncapped, above 100 % in turbo), total and per logical processor |
| Processes, threads, handles | `GetPerformanceInfo` |
| Up time | `GetTickCount64` (includes time asleep) |

PDH instances are named `group,number` (`_Total` and `group,_Total` are totals),
so processors beyond 64 (several processor groups) are included. Logical
processors are numbered 0… in (group, number) order, as in Task Manager.

Rates are computed between two collections: over the time since the previous
sample, or, when that is longer than 10 s (sampling was paused) or shorter than
200 ms (the first sample), over a fresh 200 ms span the collector waits out once.
PDH now and then cannot compute a rate (`PDH_CALC_NEGATIVE_DENOMINATOR`; seen in
8 of 600 reads 50 ms apart); such a sample is measured once more over a fresh span.
The sampler runs as long as the app does, at Settings › Refresh › CPU: update
speed (as the System view's): full samples while the view is shown, only the
charts' loads otherwise (see "Battery and CPU use"). `core::history::History` is
shared with the RAM Usage chart.

Context switches/s were left out: `\System\Context Switches/sec` makes PDH collect
the whole `System` object, ~5–10 ms per sample.

Cost, release build (8 logical processors): opening the PDH query ~0.54 s, once,
on the sampler thread; `cpu_info` ~0.1 ms, once; a sample ~0.4–2.5 ms (typically
~1 ms), loads only ~0.23 ms. With the view shown at the normal speed the app used
~15 ms of CPU per second, as on Overview.

### Per-application attribution

`WorkingSetCollector` lists every process working set with `QueryWorkingSet`
(resident pages, "shareable" bit, kernel share count). Shareable pages in
`MEM_IMAGE`/`MEM_MAPPED` regions are keyed by mapped file (`GetMappedFileNameW` on the
allocation base) and page offset in the mapping, so sharers are counted exactly.
`rwpi_core::attribution::attribute` then charges each sharer 1/N of a page and
computes per-app "freed if closed" (private + pages no other app uses). Pages
shared only among one app's processes count once for the app in both "Shared
pages" modes. Pages it shares with other apps are split by process under "Split
fairly" (an app with 3 of a page's 4 sharers takes ¾; closing it hands the page to
the remaining sharers) and charged once per app under "Charge fully". Process rows
keep the per-process figures: fair 1/N, full every page in the working set. To
count each page once per app without a map per app, processes are charged app by
app and the sharer maps note how many views the current app has had
(`Sharers::charge`); this added ~5–10 ms to `attribute()`. The
Applications table lists apps by it ("Freed" column) by default; clicking a column
header sorts by that column (again: reverses the order). An app with several
processes expands (chevron) into one row per process, sorted by the same column;
a process's "Freed" is what ending only it releases (private + shared pages in no
other working set, `ProcessAttribution::freed_if_ended`).

Shareable pages without a file (pagefile-backed sections, i.e. shared memory) have
no identity visible from user mode, so their sharers are inferred (no user-mode API,
including the admin-only Superfetch PFN query, maps a shared page to the processes
mapping it):

- Views are matched by view size, page offset, page contents and (elevated) the
  kernel share count, which saturates at 7. Unelevated, Windows reports a share count
  of 7 for every such page, so the number of matching views stands in for it and
  fair shares become estimates.
- A page in one working set (exact count 1) is certainly the app's own. Otherwise, if
  enough matching views exist and all are in one app, it is shared within it; if they
  span apps and their number equals the count, it is shared with other apps; else
  "sharers unknown" (not counted as freed).
- Almost every process maps some such memory (sections shared with system
  components), so a value is marked "*" in the view only when the fair share of
  memory with inferred or unknown sharers (`MemoryUse::sharing_uncertainty`), or with
  an estimated number of sharers (`fair_share_uncertainty`), is a noticeable part of
  it (`Noticeable`: by default at least 10% and at least 1 MiB; configurable, or
  off, in Settings). Measured unelevated on a desktop with 65 apps, the defaults
  mark 3 of them.
- Contents are read with `ReadProcessMemory` in runs of consecutive pages (one call
  per page costs ~50 µs) and hashed only for pages whose views span apps
  (`pages_shared_across_apps`), in a second pass after the scan.
- `crates/rwpi-collectors/tests/freed_if_closed.rs` checks all of this end to end:
  the test binary copies itself, starts process trees that make known amounts of
  private memory, shared files, a shared PE image and shared sections resident, and
  compares a real scan against idle copies, twice: in a full scan and in the next
  one, which must reuse every helper process (see below). Run it unelevated and as
  administrator.

- Needs `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`. Unelevated, only the user's
  own processes open; elevated, `SeDebugPrivilege` is enabled. Unreadable processes
  contribute only their private working set; the view marks the affected shared and
  total figures as lower bounds ("≥", or "–" when nothing is known).
- When unelevated, the toolbar offers "Restart as administrator", as does a link in
  the Applications view's "could not be read" notice (an event handled by `RootView`):
  `elevation::relaunch_elevated` runs `ShellExecuteExW` with the `runas` verb (same
  working directory) on its own COM-initialized thread, with the main window as the
  owner of the UAC prompt (otherwise it may only flash in the taskbar). The elevated
  copy is started by the UAC service, so Windows does not let it take the
  foreground: the old instance, still in the foreground, calls
  `AllowSetForegroundWindow` for it, waits until its window shows
  (`ElevatedProcess::wait_until_shown`) and only then hands over; the new instance
  calls `elevation::bring_own_window_to_front` at startup (GPUI's `App::activate` is
  a no-op on Windows). Handing over earlier lets Windows give the foreground to
  another application and the new window opens behind it. A declined prompt, an
  error or a copy that exits before showing a window leaves the old instance running.
- The restart gets the window placement and current screen as
  `--restore-window=` / `--restore-screen=` arguments (`restore.rs`).
- To whoever started RWPI, the elevated copy should look like the same process
  carrying on. If the old instance's stderr leads somewhere (terminal, IDE task,
  redirection; `console::has_output`), it creates an `elevation::OutputPipe` and
  passes its name as `--output-pipe=`. The copy makes the pipe its stdout and stderr
  (`elevation::connect_output`) instead of attaching to a console, and exits with
  the old instance's exit code when that ends (Ctrl+C, closed terminal, stopped
  task, killed: `Restarter::exit_with_it`). The old instance relays the pipe to its
  stderr from the start, and on handover closes its window, quits GPUI and, in
  `main` (`app::Handoff`), trims its memory (`elevation::trim_memory`: heap
  compaction and an emptied working set; measured ~0.3 MB resident, ~22 MB commit
  that GPUI does not release), waits for the copy and exits with its exit code.
  Started without output (Explorer), the old instance just quits.
- A restarted copy must never attach to the old instance's console: when the old
  instance exits, its terminal (e.g. a Zed task) closes the console, which ends
  every attached process. Logging is set up with `log_internal_errors(false)`,
  because tracing-subscriber reports a failed write with `eprintln!`, which panics
  on a broken stderr (the pipe, once the old instance has ended).
- Scans run only while the Applications view is visible
  (`SamplerControl::set_active`), on the schedule from Settings (see "Refresh and
  battery").

### Scan performance

Measured unelevated on a desktop (~420 processes, ~165 readable, 2 M shared
pages), release build: a full scan took ~3.4 s before these measures, a scan now
takes ~1.8 s the first time and ~0.4–0.5 s afterwards, `attribute()` ~90 ms
(was ~550 ms). Without them the time went to region queries (`VirtualQueryEx`,
~125 k calls, 0.8 s), `QueryWorkingSet` (0.5 s), reading shared-memory contents
(1 s), mapped-file names (0.2 s) and hashing in `attribute()`. None of the
measures changes a result:

- **Reuse.** Each process's entries are read every scan, but their
  classification (regions, mapped files, view sizes) is reused when the process is
  the same instance, its page-fault count is unchanged and its entries (address,
  protection, shared bit; not the share count) hash the same. A page enters a
  working set only through a fault, so no view can have been replaced. Share
  counts come from the fresh entries; shared-memory contents are read every scan,
  since writes do not fault. About 70–85 % of readable processes are reused.
  The one case reuse misses is a mapped file renamed while mapped (updaters rename
  in-use DLLs): a reused process keeps the old name. It lasts only while that
  process stays completely idle, since any page fault reclassifies it; the
  "Recheck all" setting (never by default, every 10 min or every minute) bounds it
  with full scans (`WorkingSetCollector::set_recheck_interval`). The file-path
  table persists across scans for reuse and is reset when mostly unused.
- **Threads.** Processes are scanned, and contents read, on half the logical
  processors (at most 4).
- **Hashing.** `rwpi_core::hash::FastMap` (FxHash) replaces SipHash for the page
  maps; page numbers from the kernel cannot be used for hash flooding.

Tests: `working_set::tests::reused_classification_equals_a_fresh_one` classifies
every reused process afresh as well on the live system and requires identical
results (typically ~400 reused process scans compared per run); the end-to-end
test repeats all its checks on a reusing scan.

Two optional parts of a scan can be turned off in Settings (`ScanDetail`); neither
changes private, total or "freed if closed" figures. Measured with scans 5 s
apart: 536 ms per refresh with both, 263 ms without content matching, 244 ms
without both (the breakdown saves more when fewer processes are reused, i.e. at
longer intervals):

- **Match shared memory: size and contents / size only.** Contents of shared memory
  without a file are read only to tell views of different sections of one size
  apart. Size only matches by view size and position: more sharers are estimates
  (*), and unrelated sections of one size can count as shared.
- **Content breakdown: on / off.** Classifying private pages (code, image data, JIT,
  heap) needs a region query for every region with only private pages, about
  half of all queries. Off, they count as "Private, not classified"
  (`PageScan::private_unclassified`). Changing it reclassifies everything once.

Browser tab reading was removed (see "Applications, services, Windows, kernel").

Each row's bar shows what the app or process consists of (by sharing or by
content), always full width, not its size relative to other rows; the columns
give the sizes. The Name column takes the width the fixed columns leave, down to
220 px; a narrower table scrolls horizontally (Shift+wheel or the scrollbar).

The Applications table is a `uniform_list` (`components::scrollbar::scroll_table`):
only the visible rows are built and laid out, which matters because every hover
change redraws the window. Moving the mouse over the table for 5 s cost ~500 ms
of CPU with all ~215 rows built and ~70 ms afterwards. GPUI itself wakes the main
thread on every vsync even when idle (~19 ms of CPU per second at this revision).

### Refresh and battery

Memory use changes slowly and every scan costs CPU time, so the Applications view
refreshes rarely and lets the user choose (Settings, `settings.rs`):

- **Refresh every** 5 s / 15 s (default) / 1 min / manual. A refresh icon button
  ("Refresh now" tooltip) in the view scans on demand; the view shows when its
  data is from (wall-clock time, so no timer re-renders it).
- **On battery**: same as plugged in, or manual only (default). The power source
  (`rwpi_collectors::power`, `GetSystemPowerStatus`) is checked every 30 s.
- **Recheck all**, **Match shared memory** and **Content breakdown**: see "Scan
  performance".

Samplers (`sampler.rs`) sleep on a condition variable until a sample is due or
their control changes (pause, schedule, refresh request), so a paused or manual
sampler does not wake up at all; the interval runs from the start of a sample.
The first sample is taken as soon as a sampler is active, even when manual, so a
view is never empty. The System view takes full snapshots only while visible and
the RAM Usage chart's counters always (see "Battery and CPU use"), at the update
speed set in Settings (as Task Manager: high 0.5 s, normal 1 s by default, low 4 s).
The UI still checks each sampler's channel every 200 ms (`forward_latest`).

### Applications, services, Windows, kernel

`rwpi_core::apps::group_processes` groups processes into what a user recognises;
the identity it needs comes from `rwpi-collectors/src/identity.rs`, all without
opening processes, so it works unelevated:

| Data | Source |
|------|--------|
| Parent PID, creation time | `SystemProcessInformation` (creation time detects reused parent PIDs) |
| Image path | `NtQuerySystemInformation(SystemProcessIdInformation)` (class 88), NT path mapped to a drive with `QueryDosDeviceW` |
| Display name | `FileDescription` from the image's version resource, cached per path |
| Hosted services | `EnumServicesStatusExW(SC_ENUM_PROCESS_INFO)`, including per-user services |
| Windows and their titles | `EnumWindows`: visible, unowned, titled top-level windows, in z-order |
| Command line (roles only) | `NtQueryInformationProcess(ProcessCommandLineInformation)` with `PROCESS_QUERY_LIMITED_INFORMATION`; cached per PID + creation time |

The command line is the one item that needs a process handle; unelevated it is
read only for the user's own processes, which is where the roles matter.

Each process first gets a kind of its own: **Kernel** (System, and Registry /
Secure System / Memory Compression under it), **Service** (hosts a running
service), **Windows** (image in the Windows directory) or **App**. Then:

- An app takes in the processes it starts, recursively (renderers, helpers, language
  servers, consoles), so it is everything that goes away when it is closed. A child
  with its own window and a different image than its parent is a launched program
  and starts its own group.
- A service takes in its children too, except `svchost.exe`, which starts unrelated
  COM servers and apps. Windows components (Explorer, …) take in nothing, since
  they start almost every user program.
- Top-level processes of the same kind and image are one group (several instances
  of one program). Services are named by display name (per-user `_<id>` suffix
  dropped), apps and Windows components by file description.

`rwpi_core::roles` tags what each process of an app does, from its command line:
Chromium-based programs (Chrome, Edge, WebView2, Electron apps) pass `--type=`
(renderer, gpu-process, utility with `--utility-sub-type=…mojom.…Service`, …),
Firefox ends helper command lines with the type (`tab`, `gpu`, `rdd`, `utility`, …).
A process without a role that shares its image with a tagged helper in its group is
the "Main process". A process row shows its front-most window title (and "+N
windows"), its tooltip all window titles and the full command line.

Not done, on purpose: neither browser names the page or site a content process
shows, and no API maps a tab or window to its processes (Edge publishes tab names
to Task Manager through an undocumented interface), so "freed if closed" per tab
or window cannot be computed from outside. Browser tab titles were read through
UI Automation for a while and removed: they cost ~100 ms per refresh (0.8 s on
the first) and, without the mapping, add nothing the user cannot see. VS Code's
`code --status` does map windows to processes but takes ~3 s and starts a
process, so it would only fit an on-demand per-application view.

### Program icon

- `crates/rwpi-app/resources/rwpi.ico` is generated by `make-icon.ps1` (System.Drawing,
  no extra tools): a dark tile with histogram bars and a rising accent-blue line.
  Each size is drawn separately so small sizes keep a readable line. Edit the script
  and re-run it rather than editing the `.ico`.
- `build.rs` compiles `rwpi.rc` with `embed-resource` (it finds `rc.exe` from the
  Windows SDK). The icon must be resource ID 1: GPUI loads that ID for the window
  and taskbar icon, and Explorer shows the first icon of the exe.

### Build profile overrides

- `[profile.dev.package.gpui_windows] debug-assertions = false` disables GPUI's DirectX
  debug-layer probe, which otherwise logs a spurious ERROR on machines without the
  optional Windows "Graphics Tools" feature.

## Building and running

```sh
cargo run --release -p rwpi-app   # build and run the app
cargo build --workspace           # build everything (quality gate)
cargo test --workspace            # tests
```

The first build compiles GPUI and takes several minutes (per profile).

Run, evaluate and profile the **release** build: it is what users run, and debug
builds are unoptimized and much slower (page scans, `attribute()`, GPUI layout), so
their timings mislead. Debug builds are for debugging only. Timings in this file
are from release builds; measure new collectors and views the same way.

## Status

Implemented: workspace structure, console/logging behaviour, toolbar navigation,
Overview (Windows version), CPU, RAM › System and RAM › Applications views with live
data. Not yet: other collectors, `Store` wiring, Shared modules
and per-process memory views.

### To do

- **RAM › Pools view**: paged and non-paged pool by pool tag, from
  `NtQuerySystemInformation(SystemPoolTagInformation)` (class 22, as `poolmon`).
  Open questions: whether it works unelevated; tags are 4-letter codes Windows ships
  no descriptions for (`pooltag.txt` is in the WDK), so it needs a built-in table of
  common tags; figures are bytes allocated, not resident, so paged-pool tags add up
  to more than "Paged pool (resident)" and the view must say so. Reachable from the
  System view's Kernel & drivers box.
- **RAM › Drivers view**: loaded kernel drivers from
  `NtQuerySystemInformation(SystemModuleInformation)` (class 11): name, path, image
  size, with file version details as in `identity.rs`. Resident memory per driver
  is not exposed to user mode, so sizes are image sizes and do not add up to the
  System view's "Drivers"; the view must say so. Reachable from the Kernel & drivers
  box.
- **Trace explorer**: an on-demand, elevated view that records a short ETW kernel
  trace (e.g. 10 s, started by the user, never continuously; `etw.rs`) and explains
  CPU time the Applications view cannot attribute: interrupt and DPC time per
  driver (charged to no process), the System process's threads by driver, work
  done by services for other apps (`dwm`, `wmiprvse`, `svchost`, RPC/WMI/COM
  callers) and kernel time spent in filter drivers (e.g. endpoint security) inside
  an app's own threads, via sampled kernel stacks. Reachable from the CPU view's
  kernel figure. Open questions: trace overhead and size, and mapping stack
  addresses to drivers (`SystemModuleInformation`, as in the Drivers view).
