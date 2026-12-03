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
    src/memory.rs         MemorySnapshot, breakdown into categories, app grouping, format_bytes
    src/metric.rs         MetricKind – identifiers of tracked metrics
    src/sample.rs         Sample – one timestamped metric value
    src/store.rs          Store – bounded ring-buffer time series per metric
  rwpi-collectors/      Windows data sources
    src/lib.rs            Collector trait
    src/system.rs         static system info (Windows version via RtlGetVersion)
    src/memory.rs         MemoryCollector – system memory snapshot (see "Memory data sources")
    src/cpu.rs, disk.rs, network.rs, gpu.rs, process.rs, etw.rs  (stubs)
  rwpi-app/             GPUI application, binary `rwpi`
    src/main.rs           entry point; GUI subsystem, console attach, logging init
    src/console.rs        attach to parent terminal console
    src/sampler.rs        background sampler threads feeding views over channels
    src/app.rs            GPUI bootstrap, main window, RootView
    src/theme.rs          colours / spacing constants
    src/views/            top-level screens (overview, memory; processes, disk, network are stubs)
    src/components/       reusable widgets (chart, sidebar)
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

- `RootView` (in `app.rs`) owns the window chrome and the active screen.
- Each screen in `views/` is a GPUI entity implementing `Render`, owned by `RootView`
  as `Entity<…>`.
- Reusable, stateless-ish widgets go in `components/`.
- Colours and sizes come from `theme.rs`; do not hard-code colours in views.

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

`MemorySnapshot::breakdown` fills categories in a fixed order, clamped so they sum
to total RAM; "Shared & other" is the remainder (shared images, mapped files, page
tables, driver-locked memory). Splitting it further needs per-page working-set data
(`QueryWorkingSetEx`), planned for the per-application view.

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

Implemented: workspace structure, console/logging behaviour, sidebar navigation,
Overview (Windows version) and Memory › System view with live data. Not yet:
other collectors, `Store` wiring and history charts, per-application and
per-process memory views.
