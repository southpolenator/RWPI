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
    src/app.rs            GPUI bootstrap, main window, RootView (toolbar, screen picker)
    src/assets.rs         embedded assets (icons) for GPUI
    src/theme.rs          colours / spacing constants
    src/views/            top-level screens (overview, memory, applications; processes, disk, network are stubs)
    assets/icons/         SVG icons embedded by src/assets.rs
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
  red (click to restart elevated) when not.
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
  console via `AttachConsole(ATTACH_PARENT_PROCESS)`.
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
allocation base) and page offset in the mapping, so sharers are counted exactly;
shareable pages without a file fall back to the share count (saturates at 7).
`rwpi_core::attribution::attribute` then charges each sharer 1/N of a page and
computes per-app "freed if closed" (private + pages no other app uses).

- Needs `PROCESS_QUERY_INFORMATION | PROCESS_VM_READ`. Unelevated, only the user's
  own processes open; elevated, `SeDebugPrivilege` is enabled. Unreadable processes
  contribute only their private working set; the view marks the affected shared and
  total figures as lower bounds ("≥", or "–" when nothing is known).
- When unelevated, the toolbar offers "Restart as administrator":
  `elevation::relaunch_elevated` runs `ShellExecuteExW` with the `runas` verb (same
  arguments and working directory) on its own COM-initialized thread. The current
  instance quits only when an elevated process was actually created (a process
  handle was returned); a declined prompt or any error leaves it running. The elevated copy is not attached to the original
  terminal, so its log output is not visible there.
- A scan takes ~1 s of CPU (release) for ~400 processes, so it runs every 5 s and
  only while the Applications view is visible (`SamplerControl::set_active`).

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
