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
    src/memory.rs         MemorySnapshot, breakdown into categories, app grouping, format_bytes
    src/metric.rs         MetricKind – identifiers of tracked metrics
    src/sample.rs         Sample – one timestamped metric value
    src/store.rs          Store – bounded ring-buffer time series per metric
  rwpi-collectors/      Windows data sources
    src/lib.rs            Collector trait
    src/system.rs         static system info (Windows version via RtlGetVersion)
    src/elevation.rs      elevation check and elevated restart (UAC)
    src/memory.rs         MemoryCollector – system memory snapshot (see "Memory data sources")
    src/process.rs        system process list (NtQuerySystemInformation)
    src/identity.rs       process identity: image path, description, services, windows
    src/working_set.rs    WorkingSetCollector – page-level working-set scan of all processes
    src/cpu.rs, disk.rs, network.rs, gpu.rs, etw.rs  (stubs)
  rwpi-app/             GPUI application, binary `rwpi`
    src/main.rs           entry point; GUI subsystem, console attach, logging init
    src/console.rs        attach to parent terminal console
    src/sampler.rs        generic sampler thread (pausable) + forwarding to views
    src/settings.rs       user settings (GPUI global), saved in %APPDATA%\RWPI\settings.txt
    src/restore.rs        window placement / screen handed to an elevated restart
    src/app.rs            GPUI bootstrap, main window, RootView (toolbar, screen picker)
    src/assets.rs         embedded assets (icons) for GPUI
    src/theme.rs          colours / spacing constants
    src/views/            top-level screens (overview, memory, applications; processes, disk, network are stubs); settings dialog
    assets/icons/         SVG icons embedded by src/assets.rs
    resources/            program icon: rwpi.ico (+ rwpi.png preview), rwpi.rc, make-icon.ps1
    build.rs              embeds resources/rwpi.rc into rwpi.exe (embed-resource)
    src/components/       reusable widgets (toolbar, tooltip, scrollbar, widgets: panel/tile/heading/segmented helpers; chart stub)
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
  The toolbar has one tab per area (Overview, Memory; later CPU, Disk, …). An area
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
- Icons are SVGs in `crates/rwpi-app/assets/`, compiled in by `assets.rs` (GPUI
  `AssetSource`). Tooltips use `components::tooltip::text`.
- Each screen in `views/` is a GPUI entity implementing `Render`, owned by `RootView`
  as `Entity<…>`.
- Reusable, stateless-ish widgets go in `components/`.
- Colours and sizes come from `theme.rs`; do not hard-code colours in views.
- GPUI has no scrollbar widget; wrap scrolling content in
  `components::scrollbar::scroll_y` (one `ScrollState` per scroll area, kept in the
  view) to get a draggable overlay scrollbar.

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
| Free, modified, standby (3 priority groups), pools, driver/code/cache resident | PDH `\Memory\*` counters via `PdhAddEnglishCounterW` (locale-independent names) |
| Total RAM, commit | `GetPerformanceInfo`; installed RAM via `GetPhysicallyInstalledSystemMemory` |
| Per-process private / full working set, private commit; compression store | `NtQuerySystemInformation(SystemProcessInformation)`; the store is the `Memory Compression` process |
| Page file size, in use, peak | `NtQuerySystemInformation(SystemPageFileInformation)` (class 18, hand-declared layout) |

Private commit is memory promised to a process, not page-file use. Windows exposes no
per-process page-file figure; the Applications view shows "not in working set"
(private commit − private working set), which mixes never-touched, trimmed,
compressed and paged-out pages.

`MemorySnapshot::breakdown` fills categories in a fixed order, clamped so they sum
to total RAM; "Shared & other" is the remainder (shared images, mapped files, page
tables, driver-locked memory). Splitting it further needs per-page working-set data
(see below).

### Per-application attribution

`WorkingSetCollector` lists every process working set with `QueryWorkingSet`
(resident pages, "shareable" bit, kernel share count). Shareable pages in
`MEM_IMAGE`/`MEM_MAPPED` regions are keyed by mapped file (`GetMappedFileNameW` on the
allocation base) and page offset in the mapping, so sharers are counted exactly.
`rwpi_core::attribution::attribute` then charges each sharer 1/N of a page and
computes per-app "freed if closed" (private + pages no other app uses). The
Applications table lists apps by it ("Freed" column) by default; clicking a column
header sorts by that column (again: reverses the order).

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
  compares a real scan against idle copies. Run it unelevated and as administrator.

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
- A scan takes ~1–3 s (release) for ~450 processes, depending on how much memory is
  resident, so it runs every 5 s and only while the Applications view is visible
  (`SamplerControl::set_active`).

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
| Has a window | `EnumWindows`: visible, unowned, titled top-level windows |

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
cargo run -p rwpi-app      # build and run the app
cargo build --workspace    # build everything
cargo test --workspace     # tests
```

The first build compiles GPUI and takes several minutes.

## Status

Implemented: workspace structure, console/logging behaviour, toolbar navigation,
Overview (Windows version), Memory › System and Memory › Applications views with live
data. Not yet: other collectors, `Store` wiring and history charts, Shared modules
and per-process memory views.
