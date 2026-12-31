# RWPI – Performance Insights

A native Windows desktop application for monitoring system performance (CPU, memory,
disk, network, GPU, processes), written in Rust with a [GPUI](https://www.gpui.rs/)
user interface.

Target platform: **Windows 10/11, x86_64**. Non-Windows builds only need to compile
(stubs), not to function.

## Repository layout

```
LICENSE                 Apache License 2.0, included in the MSIX package
Cargo.toml              workspace manifest, shared dependency versions, profile overrides
.cargo/config.toml      cargo msix alias
tools/msix/             rwpi-msix build tool, Windows package manifest and packaging script
crates/
  windows-resources/    shared build.rs and version.rc for both executables
  rwpi-data/            the data library the UI and the service share
    build.rs              the build's identity (`RWPI_BUILD`, `protocol::BUILD`): a hash of the code the service runs
    src/model/            platform-independent data model (no Windows calls)
      app_cpu.rs          per-application CPU use from two process-list readings
      app_energy.rs       Windows' energy estimate per process: E3's application names matched to processes, by component (AppsEnergy, split_energy)
      apps.rs             grouping of processes into apps, services, Windows components, kernel
      attribution.rs      fair attribution of shared pages to processes / applications
      bluetooth.rs        Bluetooth radios, connected devices, their traffic per kind of link (BluetoothUsage, BluetoothHistory), Class of Device names
      cpu.rs              CpuInfo (sockets, cores, caches), MaxSpeed, CpuSample, CpuHistory; format_mhz/uptime/count
      cpu_period.rs       per-application CPU use over a period (since the app started, or a clear)
      disk.rs             physical disks, volumes, activity (DiskSample, DiskHistory), per-process disk I/O (AppsDisk, DiskPeriod), requests by path (FileIo)
      drivers.rs          loaded kernel drivers (Driver, DriverList), their reported paths as drive paths
      kernel.rs           the kernel's memory: pool tags (PoolTag), their owners (Owner), physical pages (KernelPages), rows per tag and per driver
      gpu.rs              GPUs and engines, their use (GpuUsage, GpuHistory), per-process GPU use per engine (AppsGpu, GpuPeriod)
      npu.rs              NPUs, their use (NpuUsage, NpuHistory), per-process NPU use (AppsNpu, NpuPeriod)
      power.rs            energy meter rails (RailKind, Breakdown), batteries, thermal zones (PowerUsage, PowerHistory), the battery split (split_battery_draw, fill_splits), Windows' energy estimates (EnergyCycle, EnergyEstimate); format_watts
      hash.rs             FastMap: fast hasher for the page maps
      history.rs          History: chart time series with gaps (RAM Usage, CPU, Network, Disk)
      inspection.rs       one process's CPU recording and kernel stack categories
      roles.rs            role of a process within its app (renderer, GPU, …) from its command line
      system.rs           SystemInfo (edition, build, maker and model, firmware), RestartReason, Windows Update status, date conversions
      memory.rs           MemorySnapshot, breakdown into categories, app grouping, format_bytes
      network.rs          adapters, throughput (NetworkSample, NetworkHistory), sockets, per-process traffic (AppsNetwork); format_bits
      open_files.rs       counts of handles and mapped views by process instance and path
      process_map.rs      ProcessMap: the one map of processes to applications, updated in place; AppMap, ProcessId
      process_history.rs  counters per instance, rates and totals for detail charts
    src/collectors/       Windows data sources
      system.rs           static system info: Windows version (RtlGetVersion), edition, build, model, firmware (registry), restart pending, boot time
      updates.rs          Windows Update (COM): last installed update, updates not installed yet
      power.rs            power source (battery or plugged in) and local time
      elevation.rs        elevation check, elevated restart and elevated runs (UAC)
      launch.rs           window reuse, responsiveness probe and choice between app versions
      memory.rs           MemoryCollector – system memory snapshot (see "Memory data sources")
      process.rs          system process list (NtQuerySystemInformation)
      open_files.rs       open disk handles and file-backed memory views
      process_history.rs  application runs and process deltas including exits
      process_control.rs  process account cache and termination by the interactive user
      token.rs            Windows token queries and debug privilege for working-set scans and End task
      app_cpu.rs          AppCpuCollector – per-process and per-thread CPU, thread names / start modules
      app_network.rs      AppNetworkCollector – sockets and (elevated) traffic per process
      app_disk.rs         AppDiskCollector – (elevated) physical disk I/O per process
      app_gpu.rs          AppGpuCollector – GPU running time per engine and GPU memory per process (PDH GPU counters)
      app_npu.rs          AppNpuCollector – NPU running time and memory per process (PDH GPU counters)
      bluetooth.rs        radios() (Bluetooth API), BluetoothCollector – PDH Bluetooth Device / Radio counters, Classic device list (see "Bluetooth data sources")
      energy.rs           meters_present(), batteries(), PowerCollector – PDH Energy Meter and Thermal Zone counters, battery IOCTLs; EnergyEstimator – Windows' energy estimates through Privileged (see "Power data sources")
      identity.rs         process identity: image path, description, services, window titles, command line
      icon.rs             application icons and Windows file type icons
      working_set.rs      WorkingSetCollector – page-level working-set scan of all processes
      cpu.rs              CpuCollector (PDH), cpu_info (see "CPU data sources")
      pdh.rs              shared PDH query helpers
      exits.rs            ExitTracker – final counters of processes that exit between samples
      etw.rs              real-time trace sessions (elevated): process start/exit events, bytes sent/received per process, disk I/O per process, file requests by path, Windows' energy estimates (E3)
      network.rs          NetworkCollector – adapters, counters, IP configuration; sockets() (see "Network data sources")
      disk.rs             DiskCollector – PDH PhysicalDisk counters, disk descriptions, volumes (see "Disk data sources")
      drivers.rs          loaded kernel drivers (SystemModuleInformation) with their files' version resources (see "Kernel memory")
      kernel.rs           KernelCollector – pool tags, which driver files contain them (kept per Host, behind Privileged::kernel_memory), the physical page database (elevated) (see "Kernel memory")
      npu.rs              adapters() (DXCore), NpuCollector – D3DKMT statistics (see "NPU data sources")
      graphics.rs         GPU and NPU adapters: D3DKMT statistics, memory in RAM per adapter, NPU memory per process (DeviceMemory)
      gpu.rs              adapters() (DXCore, engine names), GpuCollector – D3DKMT statistics and sensors (see "GPU data sources")
      privileged.rs       Privileged: what needs administrator rights, behind one interface; Host (in this process), TraceUse
      pipe.rs             the service's pipe: instances, client identity (token), security descriptor
      shm.rs              the service's shared sections: one per client, read-only for it
      task_manager.rs     Task Manager registration and the separate copy in Program Files
      service_control.rs  the service in Windows: state, install, start, stop, uninstall; running as a service
      window.rs           the main window's minimum size, changeable while it runs (subclass answering WM_GETMINMAXINFO); its title bar dark or light
    src/provider/         worker threads without GPUI (see "Data provider")
      worker.rs           worker thread, demands, scheduling
      channel.rs          worker → consumer channel (a future, or blocking)
      inspection.rs       on-demand recording with a dedicated service connection
      open_files.rs       cancellable, on-demand file scans on a dedicated worker
      apps.rs             per-application collection: AppPart, the collectors, one pass (collect), Reading
      kernel.rs           the kernel's memory (RAM › Pools and Drivers) on a worker and a service connection of its own
    src/service/          the RWPI service (see "The RWPI service")
      protocol.rs         messages (rkyv): requests over the pipe, answers through shared memory
      server.rs           the service's side: clients, access, answers
      client.rs           ServiceClient: the Privileged calls in the service
      source.rs           Source: the service when it is available, else this process; Origin
      history.rs          HistoryKeeper: the charts' history the service keeps when switched on
    examples/ipc_transport.rs     measurement: named pipe, shared memory and loopback TCP between two processes
    examples/wire_cost.rs         measurement: live readings encoded with postcard, bincode, MessagePack, JSON, rkyv
    examples/remote_cost.rs       measurement: every source read directly against transferred (postcard + pipe, the service's rkyv + shared memory)
    examples/scan_qos.rs          experiment: the memory scan with the process's QoS left to Windows, high or Eco
    examples/scan_warmth.rs       experiment: how much a scan gains from the previous one, by the time since it
    examples/process_history_cost.rs  release measurement of history CPU, memory and query costs
    examples/pmc_cache_misses.rs  experiment: pin workloads by core type, compare cache counters (elevated) and DRAM power
    examples/gpu_trace_probe.rs   experiment (elevated): what the graphics kernel's event provider reports about GPU memory
    examples/kernel_memory_probe.rs  experiment: pool tags and their owners, big pool, and (elevated) the physical page database
    tests/freed_if_closed.rs      end to end: "freed if closed" of helper process trees with known memory
    tests/gpu_usage.rs            end to end: GPU memory and time of helper processes with known use, and (elevated) the split of shared allocations
    tests/npu_memory.rs           end to end (NPU and OpenVINO): a model run on the NPU counted once in "freed if closed", which closing gives back
  rwpi-service/         the RWPI service, binary `rwpi-service` (service, console, install, uninstall)
  rwpi-app/             GPUI application, binary `rwpi`
    build.rs              shared Windows resources and compiled UI messages
    locales/              languages.txt and one UTF-8 message catalog per language
    src/i18n.rs           language selection and localized labels for model values
    src/main.rs           entry point; GUI subsystem, console attach, logging init
    src/console.rs        attach to parent terminal console
    src/provider/         data entities (see "Data provider"): cpu.rs, memory.rs, network.rs, disk.rs, gpu.rs, npu.rs, bluetooth.rs, power.rs, apps.rs, kernel.rs (on `rwpi_data::provider`'s workers)
    src/settings.rs       user settings (GPUI global), saved in %APPDATA%\RWPI\settings.txt
    src/task_manager.rs   elevated Task Manager actions and filtering of redirected launches
    src/terminate.rs      one-shot elevated End task helper
    src/restore.rs        window placement / screen handed to an elevated restart
    src/saved_window.rs   active screen and window placement when last closed, in %APPDATA%\RWPI\window.txt
    src/window_size.rs    the window's minimum size from the measured toolbar and every view's `MinSize`
    src/app.rs            GPUI bootstrap, main window, RootView (toolbar, screen picker)
    src/assets.rs         embedded assets (icons) for GPUI
    src/theme.rs          colours (dark and light palettes) / spacing constants
    src/views/            top-level screens (overview, cpu, memory (RAM › System), drivers (RAM › Drivers), network (Network › Adapters), ports (Network › Ports), disk (Disk › Disks), files (Disk › File activity), open_files (Disk › Open files), gpu, npu, bluetooth, power, applications/ with summary, cpu, memory, network, disk, gpu, npu and energy (Power) pages, and their "since clear" versions: period (shared controls; CPU), notes (the footer's notes), summary_period, network_period, disk_period, gpu_period, npu_period; processes.rs lists individual processes on those pages); settings dialog (tabs: Appearance, Refresh, Applications, Service, System; framed groups), service_update (asks at startup to update a service of another build)
    assets/icons/         SVG icons embedded by src/assets.rs
    resources/            program icon: rwpi.ico (+ rwpi.png preview), rwpi.rc, make-icon.ps1
    src/components/       reusable widgets (toolbar, tooltip, scrollbar, chart: stacked area chart, widgets: panel/heading helpers, choice: option groups and menus (gpui-component), grow_only: a box whose width only grows, table: every table's look and `ListTable`, a sorted, filtered list)
```

## Architecture

### Crate responsibilities and dependency rules

| Crate | May depend on | Must not |
|-------|---------------|----------|
| `rwpi-data` | `windows`, `rkyv`, small pure-Rust crates (`serde` derives, for the benchmarks) | use GPUI |
| `rwpi-data`'s `model` | std and the crate's pure-Rust dependencies | call Win32 APIs |
| `rwpi-service` | `rwpi-data` | use GPUI or call Win32 APIs |
| `rwpi-app` | everything | call Win32 APIs directly, except process-level setup (`console.rs`) |
| `rwpi-msix` | std, anyhow | link application or service code |

- All OS data access lives in `rwpi-data`'s `collectors`. If the UI needs new OS
  data, add it there and expose a safe, platform-neutral API; if it needs
  administrator rights, through `Privileged` (see "The RWPI service").
- `model` stays pure so it can be unit-tested anywhere.
- Windows-only code is gated with `#[cfg(windows)]`, with a `#[cfg(not(windows))]`
  fallback so the workspace still compiles elsewhere.

### Data provider

```
collectors (worker thread per data kind) --channel--> data entity (cache) --observe--> views, widgets
                ^                                          |
                +-------- Demand (source, schedule) -------+--- held by each consumer
```

Views never own collectors or sampler threads. `provider::DataProvider` (a GPUI
global, started after `Settings`) holds one entity per kind of data: `CpuData`
(loads, full samples), `MemoryData` (usage counters, snapshots), `NetworkData`
(throughput, full samples with adapter details), `DiskData` (activity, full
samples with disk descriptions and volumes), `NpuData` (NPU utilization, clock
and memory, and the NPUs' descriptions), `BluetoothData` (traffic of the radios and
connected devices, the radios and the Classic device list), `AppsData` (per-application CPU,
CPU over the period, the memory scan, sockets and traffic, disk I/O, NPU use) and
`KernelData` (the kernel's memory for RAM › Pools and Drivers). Each owns a worker
thread with its collectors and caches the latest values (and the chart histories),
so every consumer of a value shares one sample of it: the CPU view's chart and the
CPU tab's total load are the same readings.

- **Demand.** A consumer holds a `Demand` (RAII) per source it shows, with the
  `Schedule` it needs (`Every(interval)` or `Manual`). A source is sampled as often
  as its most frequent demand, at once when it has no data or its data is older than
  the interval (lazily, so asking is enough to get data), and not at all without
  demand. Dropping the demand withdraws it; a hidden view drops its demands. With no
  demand left, the worker sleeps and its collector releases what it holds
  (`AppCpuCollector::pause` and `AppNetworkCollector::pause` stop their trace
  sessions).
- **Refresh and requests.** `Demand::refresh` samples a source once at once, whatever
  the schedule (the refresh buttons); a request (`AppsData::request`) does so
  without a demand (the period's first reading at startup).
- **Passes.** A worker takes every due source in one pass, and with them those due
  within half their interval, so sources sampled together stay together (Summary's
  RAM and CPU describe the same moment). A pass can produce more than was due (a
  full CPU sample also gives the loads) and invalidate a source (Clear drops the
  period), which the scheduling takes into account (`worker::Pass`).
- **Delivery.** Workers send readings through `rwpi_data::provider::channel`, whose receiving
  end is a future: the entity's GPUI task sleeps until a reading arrives, stores it
  and notifies. Consumers `observe` the entity and read the cache (`Arc`s, cheap to
  hand out); the chart histories are `Rc`s that a render takes for the frame.
  Parts of `AppsData` carry the pass they came from, so a view takes in only what
  is new.
- **Applications and processes.** `AppsData`'s worker owns the one process map
  every per-application result is grouped by; see "The process map". A pass tells
  the collectors what is demanded (`Pass::demanded`), so a scan alone does not
  reset the CPU interval while the CPU is still shown.
- **Rates.** Rate-like data (PDH loads, per-application CPU since the previous
  sample) is computed between consecutive samples of its source, so a consumer at a
  slower schedule than another sees rates over the faster one's interval. Today
  every such source has one schedule; a second consumer at another speed would need
  per-consumer baselines (the readings are cumulative, as the period already uses).
- **Administrator rights.** What needs them goes through `AppsData`'s
  `Privileged` (`Source`): the RWPI service when it is installed, else this
  process (see "The RWPI service"). Everything else is read in the UI.
- One-off static information (e.g. OS version, `cpu_info`) may be queried directly
  from `rwpi_data::collectors`.

### UI languages

The standalone and packaged app use the same catalogs embedded in `rwpi.exe`.
Settings › Appearance › Language saves a BCP 47 tag or `system`. At startup
and whenever the selection changes, `i18n::Language` uses the override or
the first supported language from
`collectors::language::preferred` (Windows `GetUserPreferredUILanguages`).
Region variants match within a language and script. For example, `es-MX` and
`es-419` use the Spanish catalog (`es-ES`), and `ru` uses Russian (`ru-RU`).
Chinese defaults to Simplified except in Taiwan, Hong Kong and Macao. An
explicit script takes precedence. Serbian defaults to Latin, Portuguese to
Brazilian Portuguese, and Norwegian (`no`) to Bokmål. The first catalog, US
English, is the fallback.

When the active catalog changes, `RootView` refreshes cached
input hints, GPU engine names and memory tables, then redraws the window.
The toolbar is measured again and collectors keep running.
Settings keys, screen IDs, command lines and performance counter names stay
independent of the UI language. Measurements keep the existing unit and
number formats.

Arabic, Hebrew and Persian mirror horizontal navigation, Settings rows and
common label/value pairs. Tables and chart axes keep their data order.
GPUI wraps shaped glyphs in paint order, so the tooltip component wraps
right-to-left prose in reading order first. The Thai catalog includes
zero-width spaces (U+200B) at word boundaries in long messages because
GPUI's line breaker runs without a Thai word dictionary.

To add a translation, copy `crates/rwpi-app/locales/en-US.txt` to a file named
for a [Store-supported language tag](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/app-package-requirements#supported-languages).
Translate the values after ` = `. Keep the numbered Rust format arguments
such as `{0}` and `{1:.1}` with their format specifiers. Their order can change.
Use `\n` for a line break and `\s` for a leading or trailing space.
Register each language as `tag Native name | English name` in
`locales/languages.txt`. The GPUI Component `Select` shows native names and
uses `SearchableVec` to filter by either name or the language tag.
The app build checks keys and format arguments and compiles the messages
into functions used as `tr::overview()` or `tr::seconds_ago(seconds)`.
The language smoke test in `src/i18n.rs` switches through every registered
catalog. Check long headings, tooltips and controls in the app too.

### UI structure

- `RootView` (in `app.rs`) owns the toolbar and the active screen. The window title
  "RWPI – Performance Insights" comes from the same product name as the
  executable resources and stays the same in every UI language.
- Before GPUI starts, regular launches (including Task Manager) look for a
  responsive RWPI window on the current user's desktop. A session-local
  mutex per user covers startup until the window opens. A second launch waits
  up to three seconds for it. Helpers, elevated restarts and `--new-window`
  bypass reuse. The Task Manager argument filter also discards any
  `--new-window` passed to taskmgr.exe.
  `collectors::launch` checks visible GPUI windows with the product title,
  probes each with `WM_NULL` (one-second timeout) and checks the owner's SID
  and executable resources. A matching ProductVersion takes precedence across
  installation paths. If only another version responds, a localized Windows
  dialog offers to focus it, open both, or send `WM_CLOSE` and start the
  requested version. Dismissing the dialog cancels the launch. A failed or
  timed-out close never forces the other process to exit.
- Navigation is two-level.
  The toolbar has one tab per area (Overview, CPU, RAM, Network, Disk, GPU,
  NPU, Bluetooth, Power, Applications); RAM has three pages, System, Pools and Drivers.
  Network has Adapters and Ports. Disk has Disks, File activity and Open files. The app returns to the last active page. It opens Overview if the saved
  screen ID is missing, unknown or unavailable on this machine. Applications
  has eight views: Summary (RAM freed if closed, CPU, disk I/O, GPU, NPU and, elevated,
  network traffic and power (Windows' energy estimate) per application), CPU, Memory, Network, Disk, GPU, NPU
  and Power (Windows' energy estimate by component, elevated; on every machine: it is software); the other areas
  are single pages. Applications' pages are tabs at the top of the page
  (gpui-component's `TabBar`; those that do not fit go into its menu). The RAM and
  Network pages use the same tabs, drawn by `RootView` above the page
  (`RootView::active_page`, `Screen::page_label`); the System view's Kernel &
  drivers box links to Pools and Drivers (`OpenPools`, `OpenDrivers`). Summary, CPU,
  Memory, Network, Disk, GPU, NPU and Power share one "Period" switch (Last refresh /
  Since clear, with Clear). Memory shows observed maxima over the period.
  Summary's RAM column always uses the latest scan. Power shows estimated
  energy in Wh over the period. Summary's "Values" switch
  shows amounts exactly (RAM in bytes, CPU in cores: processor time per second,
  the unit in the column header) or as percentages (of the RAM Windows can use,
  `system::usable_memory`, and of all logical processors). No application is
  selected when the view opens; clicking a row selects it and opens its detail
  panel, clicking it again or the panel's close button unselects it. The
  selection is one for all Applications pages: a page that does not list it
  (filtered out, exited) shows no panel, and it is selected again on a page
  that does. Clicking the Applications tab
  opens its last shown page. Pages do not repeat the area/view name as
  a title. The CPU tab shows the total load after its label (fixed width, so the
  tab does not move), from the CPU charts' samples, and the RAM tab memory in use
  as a share of the RAM Windows can use (as Task Manager), from the RAM Usage
  chart's samples, and the Network tab the total throughput in bits per second
  ("533K", `network::format_bits_short`) from the Network charts' samples, and the
  Disk tab the busiest disk's active time, from the Disk charts' samples, and the
  GPU tab the busiest GPU's busiest engine and the NPU tab the busiest NPU's
  utilization, from the GPU and NPU charts' samples, and the Bluetooth tab the
  radios' traffic in bits per second, from the Bluetooth charts' samples, and
  the Power tab the processor's and memory's power ("5.8W",
  `power::format_watts_short`; without energy meters the battery's discharge),
  from the Power charts' samples; each
  over a meter rising from the tab's bottom to that share of its height (the
  Network tab's: the busiest physical link's share of its speed; the Bluetooth
  tab's: the share of Classic Bluetooth's 3 Mbps air rate,
  `bluetooth::MAX_AIR_RATE`; the Power tab's: the share of the highest total
  seen since the app started)
  (`theme::TAB_METER` over `TAB_METER_TRACK`, which marks the
  unfilled share; both opaque and dark enough for `TEXT` on them on any tab
  background) (experimental: area tabs with live totals may replace the
  Overview page). Toolbar end, icons only with their meaning in tooltips: the
  administrator indicator, a green shield when elevated, the service icon
  (green) when the elevated RWPI service collects what needs administrator
  rights, a red shield (click to restart elevated) otherwise; and a gear button
  opening Settings.
- The toolbar's look is the user's (Settings › Appearance › Toolbar and Live usage on tabs,
  `components::toolbar::Layout`), so it can take less room: **position** top
  (default), left, right or bottom; **buttons** icon + text,
  icon + short text (default, `Area::short_label`, e.g. "Net", "Apps" and "Procs" in
  English or the full "Мрежа" in Serbian when an abbreviation saves no characters),
  text under the icon, or icon only (the shortened names in the tab's tooltip;
  the administrator indicator follows); **usage** (the live figure) on the same
  line (as above), on a line of its own under the name (default; the meter
  fills from the left), as the tab's background only (the meter fills the
  whole tab from the bottom, the figure in the tooltip), or off. The
  **meter colour** is by usage (default: one colour for the whole fill, mixed
  between stops from green at 0 % through yellow at 50 % and orange at 75 % to
  red at 100 %, `theme::meter_color`; deep in Dark under white text, pastel in
  Light under dark text, `theme::tests` check the contrast) or the theme's
  blue; the **figure outline** (off by default) draws the figure over its meter
  with a 1 px outline in the opposite of the text colour (eight offset copies:
  GPUI has no text stroke). When
  the tabs do not fit, they scroll (Shift+wheel on a horizontal toolbar) and the
  administrator indicator and Settings stay in view.
- **Minimum window size** (`window_size.rs`): the toolbar's minimum along it is
  what it needs to show every tab, the administrator indicator and Settings,
  measured as laid out (`on_children_prepainted` on the tab list, toolbar and
  root: the toolbar's length less what its tab list and spacer got, plus the
  tabs' full length), so every toolbar look has its own without its sizes
  repeated. Across it, the toolbar adds its thickness. Each view implements
  `views::MinSize`. Overview needs 652 × 320 logical px. Pools and Drivers
  use 520 × 320. Applications and Processes need 320 px of height and the
  width of their shortest single-row controls across all pages, measured
  before the first visit. The resource views share
  `views::resource::Page`. Each leaves 320 px for the plot, plus its y-axis
  labels, an 8 px gap, the panel edges and 12 px page insets. That gives
  CPU 422 px, Power 430, RAM System, GPU and NPU 442, and Network, Disk
  and Bluetooth 450. The 320 px height fits a chart with its axes, a
  heading and one row of figures. Legends, figures and details wrap,
  and the page scrolls vertically. If the display cap leaves less than
  the minimum width, `scroll_both` also offers a horizontal scrollbar.
  The minimum window size accommodates the toolbar
  and every view shown on the machine, not only the current one, so switching
  views does not resize the window. It is recomputed on every frame and set
  only when it changes (a toolbar setting, the indicator's label, the display's
  scale), capped to the screen (the tabs scroll beyond it); a window smaller
  than a new minimum is enlarged, unless maximized. GPUI takes a minimum size
  only when it creates the window, so `collectors::window::set_min_client_size`
  subclasses it and raises `WM_GETMINMAXINFO`'s minimum tracking size; it is
  called from a spawned task, since enlarging the window re-enters GPUI's window
  procedure. With icons only, usage off and all resource tabs except NPU,
  switching resource views kept the release build's minimum client size at
  652 × 359 px with a top toolbar and 686 × 438 with a left toolbar at
  100 % (Windows DPI compatibility mode). At native 175 % the corresponding
  physical sizes were 1141 × 628 and 1200 × 756 px.
- **Window state** (`saved_window.rs`): closing the window saves the active
  screen ID (`Screen::restore_id`, with a `processes-` prefix for Processes), the
  display (GPUI's display UUID), whether it is maximized, its top-left corner
  as a percentage of the display's work area and its size in logical pixels
  (the restored bounds when maximized) to `%APPDATA%\RWPI\window.txt`, apart
  from the settings (state, not a choice; and a change to the `Settings` global
  re-renders the views). The next start opens it there: on the same display, or
  the primary one if that is gone, at the same share of the work area, shrunk
  and moved to fit inside it if the resolution changed. An elevated restart
  passes its own screen and placement (`restore.rs`), which take precedence. It removes the old
  window without closing it, so only the copy saves when it is closed.
- Settings (`settings.rs`) are a GPUI global loaded at startup and saved as
  `key = value` lines in `%APPDATA%\RWPI\settings.txt` on every change; views that
  depend on them re-render via `observe_global`. The dialog (`views/settings.rs`)
  is a modal overlay owned by `RootView` while open; Escape, a click outside or
  "Close" dismisses it. Its options are button groups (`components::choice::buttons`,
  gpui-component's `ButtonGroup`), the same control as Applications' options, so
  a theme restyles both at once; the other views' controls are still hand-made.
  Options are grouped by what they change into tabs (Appearance; Refresh: how
  often the views read their data, open and, through the service, closed;
  Applications; Service; System), each a column of framed groups: a header strip
  with the group's name, a badge for what it needs ("administrator",
  "service") and a Reset link shown once something in it differs from the
  defaults (`Group`; Reset all in the footer). A setting's explanation is in
  the tooltip of an ⓘ after its label. Choices are button groups, on/off
  options switches (`choice::switch`), nothing else. One update speed sets
  every view's; "Per view" opens a row per view the machine has. Advanced
  options (the memory scan's) start collapsed. The dialog has a fixed size, shrunk to
  fit a small window, and its tab's content scrolls. It is `deferred` above the
  page.
- Settings › System reads the machine-wide Task Manager registration on entry,
  refresh and after each action. It is independent of settings.txt, Reset all
  and the optional service. A short-lived elevated copy of the UI handles
  changes off the UI thread. It checks the `Debugger` value under the
  `taskmgr.exe` Image File Execution Options key before writing. Only the exact
  RWPI command (case-insensitive) can be removed. An unfamiliar command is
  displayed read-only. Windows appends Task Manager's command line after
  `--task-manager`, so the app discards those arguments before interpreting
  restart or helper options.
  The target is a copy in `%ProgramFiles%\RWPI Task Manager`, separate from
  both the versioned package path and the folder removed with the service.
  Replace and Update copy the UI and its service companion when present.
  Restore clears the registration first and then attempts to remove the copies.
  The Windows round-trip test uses a temporary user key and directory.
- Optional hardware and Windows features are hidden where the machine lacks
  them, not shown empty or as zeros: without a GPU or NPU, its tab, Applications
  page, Summary column (and the NPU's Applications › Memory column) and setting
  (`Present`, `Screen::shown`, `needs`); without a Bluetooth radio, the
  Bluetooth tab and setting; without energy meters and battery, the Power tab
  and setting (and the Power view's processor or battery panel without the
  one, the thermal panel without a thermal zone); with only integrated GPUs, dedicated
  GPU memory (always empty there); without GPU or NPU statistics, the RAM view's GPU &
  NPU category; with memory compression off (no Memory Compression process,
  `MemoryCounters::compression_enabled`), the RAM view's compression store; without
  a page file (`MemoryCounters::no_page_file`), the Commit panel's page file rows.
  A new optional component follows the same rule, with a test of what is hidden.
- Icons are SVGs in `crates/rwpi-app/assets/`, compiled in by `assets.rs` (GPUI
  `AssetSource`). Tooltips use `components::tooltip::text` for plain text
  and `components::tooltip::Header` for table headings. Every heading tooltip
  pairs its title with an icon. Both table delegates omit the tooltip
  builder while a table context menu has focus so GPUI clears pending
  and visible heading tooltips. `ListTable` also applies this rule to the
  hover text returned by `ListColumn::cell`. Map new columns in `TableCol::icon` or
  `ListColumn::icon` and register new SVGs in `assets.rs` with `icons!`.
- Each screen in `views/` is a GPUI entity implementing `Render`, owned by `RootView`
  as `Entity<…>`.
- **New views must work in small windows.** Implement `views::MinSize` using
  the compact layout's actual minimum in logical pixels. Include the view in
  `RootView::view_needs` so switching views keeps the window size stable.
  Reuse `views::resource::Page` for resource charts. Let content wrap and
  scroll so every chart, label and control stays reachable, even when the
  display limits the window to less than its minimum. Check the smallest
  window at multiple display scales with the toolbar on top and on the side.
- Reusable, stateless-ish widgets go in `components/`.
- Live figures keep their place: the values of chart legends (`cpu::legend_entry`,
  the RAM Usage chart's) and key figures (`cpu::stat`) sit in a
  `components::grow_only` box, which remembers the widest its value has been
  (element state, keyed by the label) and never shrinks, so "7%" after "21%" does
  not move the entries after it. Legend values are right-aligned in it, key
  figures left-aligned.
- Colours and sizes come from `theme.rs`; do not hard-code colours in views.
- **Theme** (Settings › Appearance › Theme): As system (default), Dark or Light.
  Dark is Task Manager's (Windows 11): neutral greys without a tint
  (content `#191919`, toolbar `#202020`), white text, `#c5c5c5` secondary
  text; Light is Windows 11's light look. The neutral colours are functions
  (`theme::text()`, `theme::panel()`, …) returning the applied palette's, so a
  switch (`theme::apply`: also gpui-component's theme, then every window
  redrawn) needs nothing else; the series colours are one set for both. As
  system follows Windows' app mode (`Window::appearance`) and switches with
  it. Windows' own title bar is set to match
  (`collectors::window::set_dark_title_bar`, `DWMWA_USE_IMMERSIVE_DARK_MODE`),
  from a spawned task, since GPUI sets it to the system's mode after telling
  the app of a change. Text on a light neutral bar segment (the light
  palette's free memory) is the palette's, not white (`theme::is_light`).
  `theme::tests` check the text contrast of both palettes.
- GPUI has no scrollbar widget; wrap scrolling content in
  `components::scrollbar::scroll_y` (one `ScrollState` per scroll area, kept in the
  view) to get a draggable overlay scrollbar. Tables use gpui-component's
  `DataTable`, all set up by `components::table` so they look and sort alike:
  no borders or stripes, the first column frozen (also Type when shown), small muted header labels
  (the sorted one in the text colour with ▾ or ▴), one column taking the width
  the others leave by default. A click on a header sorts by it (amounts largest first,
  text A to Z), again reverses. Applications has its own delegate
  (`views/applications/table.rs` with expandable rows and bars). File activity, Open files, Ports,
  Pools and Drivers use `ListTable` with a `ListColumn` per page. All share
  `table::frame`, `table::Heading` and the 40 px totals header.
  The area's tabs and refresh controls share the first line. The full list
  pages use `table::Picker` for column search and visibility. Widths, order
  and visibility belong to the live list and survive new readings during
  the session. The first visible column stays fixed. The compact socket
  table keeps its menu and single-line header.
  Each `ListColumn` defines a filter shared by row selection and cell rendering.
  The searchable tables and column pickers use `components/table/highlight.rs`
  to mark matches in the original text, mapping lowercase byte offsets back
  to character boundaries. Applications and Processes show a short excerpt
  for a match in a child, owner or path when the name itself does not match.
  Numeric process queries highlight the exact PID.
- **Applications and Processes** use one `ApplicationsView`. The default
  Applications / Processes control sits before the resource tabs and becomes
  a menu in narrow windows. Settings › Applications › Navigation › Processes can
  move it to two toolbar entries (`processes_tab = on`). Both open the same
  resource page. The grouping also survives an elevated restart.
  Switching lists swaps their filters, input, cursor and detail selection.
  Applications can show details for an application key or an expanded process
  instance (PID plus creation time). Both lists use the same process panel.
  `applications/tables.rs` manages the shared tab strip and the column
  picker in the details pane. The title, close button and search field stay
  above a separate scroll area for the filters and checkboxes.
  A built-in table can be hidden and restored
  from +. A custom table starts blank or copies another table. Duplicates
  retain the original resource page's details and defaults.
  In `applications/sorting.rs`, `SavedTables::update` saves each completed
  edit to `%APPDATA%\RWPI\sorts.txt`. It writes and syncs a temporary file
  in the same directory before replacing the previous snapshot. Failed
  writes stay pending for retry on the next edit, close or elevated restart.
  A window with no pending changes skips the write. Stable IDs identify presets and
  custom tables independently of tab position, display name and language.
  `tabs` includes hidden presets with a minus prefix. Each list and table
  has one sort shared across periods. Each table has a shared `Visibility`
  per period for Applications and Processes. The distinct keys `Processes`
  and `Pid` apply only in their respective lists. Widths remain per list
  and period. The `.live` and `.period` entries still store widths in
  logical pixels and explicit visibility choices, for example `Cpu:96 +Cpu
  -User`. Loading merges overrides from both lists, showing a column when
  explicit choices conflict. Saving writes the common choices to both
  entries for compatibility. Resetting widths affects only the current layout.
  `column_order` applies to every list, period and table, including hidden
  fields. Earlier per-page orders are merged on load. Earlier tabs take
  precedence for conflicting positions, then Applications and live layouts
  within each tab. `applications/layout.rs` keeps frozen and scrolling columns
  separate and preserves cell indices for rows and totals.
  `applications/mixed.rs` combines the base page's demands with those of
  the selected columns. It reuses the resource pages' formatters and
  comparisons. Mixed tables use the CPU process list and join independent
  memory and power samples by application key and process instance. Missing
  matches display a dash. The same mapping applies to filtered totals.
  Δ RAM measures the change in fairly attributed bytes per second between
  accessible scans and displays decimal MB/s.
  A child's double chevron or P jumps to that instance in Processes. A jump to
  a process or its owner reveals the row and clears filters if it was hidden.
  `applications/processes.rs` sorts the page's processes across groups,
  including singletons and individual exits. Both lists match application
  names, executable names and each process's own path, case-insensitively.
  Applications keeps the whole matching group. A numeric query in Processes
  selects an exact PID.
  The PID column replaces the process count. Details reuse the page's values
  and the CPU sample's thread information. Grouping changes no demands.
  Process details show the local creation time, image path and hosted
  services from the displayed sample. The path and services travel with
  `ProcessCpu`, `ProcessTotals` and `ProcessAttribution` so a helper or
  retained exit keeps its own identity. Service protocol 22 introduced these
  fields in memory scans and distinguished failed service enumeration
  from a successful empty list. Copy uses the original path without display
  wrapping. Open file location uses the same local path check and background
  shell action as the context menu. A missing selection shows Exited only
  after checking the instance against the unfiltered process list.
  The Process tree switch beside the filters defaults to off. Both lists
  share the setting (`process_tree = on` in `sorts.txt`). Each list keeps
  its own collapsed process instances (PID and creation time) across
  refreshes. `applications/tree.rs` groups the sorted, filtered rows by
  parent, preserving sibling order in an iterative depth-first traversal.
  Application headers delimit independent trees. In Processes, parents
  can belong to another application. Parent navigation and the tree use
  the same lifetime check. A direct jump opens the target's ancestors.
  When a parent drops out of the sample, the tree follows retained links
  through exited processes to the nearest visible ancestor. A missing
  link or a hidden live parent ends the chain. The ellipsis identifies
  a skipped parent. A root with a nonzero parent PID that cannot be
  resolved in the full sample or retained history shows `PPID <number> ?`.
  Looking up parents before filtering distinguishes missing parents from
  known parents outside a group or filter.
  Settings › Applications › Table › Exited ancestors
  (`applications_exited_ancestors`, off by default)
  inserts one dimmed `TableRow::Ancestor` per retained instance at the
  position of its first sorted child. These rows have no figures, targets
  or account actions. The keyboard skips them. Exits with measurements
  keep their individual rows in both tree modes.
  In both lists the sortable Type column follows the name by default. Settings ›
  Applications › Table › Type column (`applications_type_column = on` by
  default) sets the default for both lists. When hidden, a Type sort displays rows in
  name order while preserving the user's sort choice. Sorting by type
  keeps children under their application in PID order. Expanded
  children and grouped exits are indented one icon width in the name column.
  Rows request a 22 px icon as they enter view. Application and process
  detail headers request a 48 px icon. Both sizes are logical pixels.
  The applications worker passes icon sources from its local process map,
  keyed by PID and creation time. Process rows and details try the hosted
  DLL, the process executable and the application's executable in order.
  DLL sources are an explicit absolute DLL path passed to `rundll32.exe`
  or the registered `ServiceDll` of a single service in `svchost.exe`.
  GPUI resolves service DLLs and extracts icons in the background. It caches
  hits and misses by file path or service name and requested physical size
  at the window's current scale.
  The first embedded icon group supplies the smallest frame at least as
  large as the target, up to twice its width. Otherwise RWPI prefers the
  largest smaller frame, using oversized artwork only as a last resort.
  Windows' standard extractor handles unreadable icon groups. The kind tile
  fills the same space while the icon loads or if it is unavailable.
  In five instrumented release launches on Windows (Processes, CPU page, 16 rows,
  fresh GPUI caches, OS caches left intact), 8–11 file lookups per launch
  took 5.4–7.7 ms of summed extraction time. Across 45 calls the median was
  0.51 ms and the 95th percentile 1.94 ms. The last worker finished
  9.5–15.0 ms after the first request. These measurements exclude image
  rendering. Scrolling to the bottom and back gave 92 distinct lookups
  (39 hits) and no repeat work on the return trip. With a test delay of
  four seconds the table accepted selection before any file icon arrived.
  Details show the parent PID. The context menu resolves the application key
  and parent instance against the displayed sample before any refresh can
  reorder rows. A parent's lifetime must include the child's creation time.
  Since service protocol 11, memory scan results include the parent PID.
- **Table keyboard navigation** in `applications/keyboard.rs` keeps a cursor
  for each grouping, keyed by application or by PID and creation time.
  Up/Down, Page Up/Down and Home/End skip totals and grouped exits.
  Right expands the highlighted application or process branch. Left
  collapses it. From a leaf or closed branch in a tree, Left moves to
  its parent. From a flat child, Left collapses its application.
  Enter uses the row click handler. Digits sort by visible column order,
  with 0 for the tenth column. P and A use the displayed sample to jump
  between an application and its processes. P prefers a running main process,
  then the application executable, with the oldest instance breaking ties.
- **Copy path, Open file location and Properties** use the executable path
  captured by `actions::Target` from the displayed sample. Application rows
  use the same main process as P. An expanded child uses its own path.
  Capturing the path keeps a refresh or PID reuse from redirecting the
  action. Copy accepts any known path. The shell actions require a local
  path. `process_control::FileAction` invokes the Windows shell
  on a dedicated STA thread in the UI process.
- **End task and User** share a snapshot of the displayed process instances.
  Service protocol 13 adds a read-only `ProcessAccounts` call for a batch of
  PID and creation time pairs. It returns user SIDs, elevation and critical
  status. The applications worker caches the results per instance, rechecks
  running processes when the source changes and resolves each SID in the UI
  process. The computer prefix is omitted for local users, and the authority
  for the three built-in service accounts. The sortable User column defaults
  to visible (`applications_user_column = on`). Its setting leaves the shield
  and permission checks in place. Application rows list distinct users and
  require elevation if any live member does. Unknown tokens require elevation.
  Delete in the table and the context menu open a themed confirmation with
  the captured name, account and PID or process count. The dialog focuses
  End task so Enter confirms. Escape cancels.
  The UI uses its own token or launches a one-shot copy through UAC, independently
  of the service. Termination is never a service request. Before terminating any
  member, the collector opens the group, verifies creation times, checks for
  critical processes and, when unelevated, checks each token's user SID against
  the caller and requires a known unelevated token. It uses those same handles
  for termination. Exits and reused PIDs are skipped.
  When an elevated OpenProcess gets access denied, a temporary thread retries
  with SeDebugPrivilege on its own impersonation token. This works independently
  of memory scans and leaves the UI's process token unchanged. The returned
  handle goes through the same checks. For failures the UAC helper packs the
  operation and target index into the high word of its exit code so the UI
  can report the PID, failed call and Win32 error.
- **Applications layout**:
  one framed panel. A header with the page tabs (a menu for those that do not
  fit, shown only then) and, at their end, a chip with the schedule (and "On
  battery"), when the data is from and the refresh button; under it, on the
  left, the name filter (gpui-component `Input`: the application's name or one
  of its processes' image names, case-insensitive), Show (kind) and the
  Process tree switch, on the right Summary's Values, Memory's Shared pages and Bars, and the Period with
  Clear (always buttons: it changes what the figures mean); the table, which
  takes the height left (and the detail panel beside it, 360 px wide until
  its left edge is dragged, gpui-component's `resize_handle`: at least
  280 px, leaving the table at least 300 px; a double click on the edge
  restores 360 px). A dragged width is kept as a share of the page's width,
  so the panel keeps its proportion when the window is resized, and saved
  in the settings (`applications_detail_percent`, `Settings::detail_share`)
  half a second after the drag's last move, not in `window.txt`: an
  elevated restart reads the settings, but the closing window alone writes
  `window.txt`; a footer with what
  the figures cover, warnings and legends (`notes.rs`, `Note`): one line of
  their short forms, each in full in its tooltip ("ⓘ Processors 24% busy" on
  the left, warning chips, which open the footer, and the legend on the
  right; the explanations give way first when the line is too narrow), or
  every note in full with its chevron. Measured at 175 %, 900 px tall: the
  footer was ~5 lines and left ~4 table rows; now one line, ~19 rows. The
  controls stay on one line. `applications/toolbar.rs` measures their intrinsic
  widths for the language and display scale, reserving the widest menu selections.
  The search field shrinks first, Show becomes a menu, then the page options do.
  The shortest layout shows menu values with full labels in tooltips, a Columns
  icon, a narrower filter and a short refresh time. The window minimum includes
  Clear and the wider of the Memory and Summary options. If the display cap
  prevents that minimum, the controls scroll horizontally.
  The table (`AppsTable`, a `TableDelegate`) freezes the name and the optional
  Type column (initially 64 px) on the left. Until resized, the name fills
  the remaining space, normally at least 220 px. In narrow tables the frozen
  columns shrink to leave room to scroll. Dragging a header moves it within
  its section. The header chooses the most descriptive localized caption
  that fits alongside the sort arrow. The entire header cell shares one
  tooltip, including any explanation attached to its total. Type shows
  the same category tiles as the rows. Drag previews have no tooltips.
  The app handles header drags in `applications/table/drag.rs` so the
  preview can reuse that caption, arrow, width and total. On each draw
  it looks up the latest formatted `Figure` by column key. Crossing
  a column's midpoint changes the insertion position. A drop emits
  `TableEvent::MoveColumn` for the existing layout handler.
  Each page still builds a whole row (`RowCells`): the table asks for a row as
  it lays it out and takes its cells one by one. Only a double-click on a
  divider builds every listed row. On the next draw, GPUI measures the
  selected cells and visible totals at their natural width, including
  padding, icons and badges. Captions are excluded. The bar column
  returns to its default width.
- **Totals row** (Settings › Applications › Table, on by default). For
  nonempty Applications and Processes tables in both periods, `AppsTable`
  builds `TableRow::Totals` once per header, outside the sorted data.
  The 40 px header stacks each caption above its total. The filtered count
  sits beside the name label when space permits. Columns without totals
  center their labels vertically. Empty tables and tables with totals
  switched off use the standard single-line header.
  `contributors` takes only the filtered applications or the individual
  processes in Processes. `filtered_rows` includes collapsed descendants,
  so expansion changes neither totals nor Summary shading.
  Each page uses its own sample and columns. GPU use comes from the busiest
  engine after combining the listed work. GPU memory totals require the
  allocation trace. Memory sums the selected full or fair shares at the
  displayed grouping level and leaves Freed unknown for multiple entries.
  Both Summary periods show current RAM with shared pages split fairly.
- **Summary's table** (last refresh). `summary::Totals` also tracks column
  maxima for shading, even when the totals row is hidden. Each figure is shaded
  in its column's colour by its share of the column's largest (opacity 0.07
  to 0.45, `heat`), and nothing shows as a faint "·", so heavy users stand
  out. What a column means is in its header's tooltip ("–" in RAM's), not in
  the footer. Shading is on by default (Settings › Applications › Table).
  Zeroes always appear as "·".
  Summary's detail panel lists the selected row's figures as lines of
  label, value and a "Details" link to that page (`summary::facts`, `Fact`),
  one per page the machine has, Power included ("–" when not measured), the
  values the table's own (`figures_of`); "Since clear" shows the period's.

### Overview

The Overview (`views/overview.rs`) is laid out as Task Manager's Performance page:
a list on the left (System, CPU, Memory, each disk, listed network adapter, GPU
and NPU, Bluetooth, Battery/Power; only what the machine has), each with a small
chart of about the last minute (1 s per pixel) and its current figures, and on
the right the selected entry's page: a large chart (the charts' 0.5 s per
pixel), key figures, details, and a link to its own view (`Open`, handled by
`RootView`). The charts are drawn from the providers' histories, which are
sampled anyway. While shown, it demands the disks' and adapters' full samples
(their names; ~0.6 ms each) and, for the selected entry only, the CPU's full
samples (process counts) or memory snapshots (commit, pools).

The System entry (selected when the app starts) shows Windows (edition, version,
OS build, install date, computer name, start and up time), Windows Update and
the device (maker, model, processor, RAM, GPUs and NPUs, BIOS, firmware, Secure
Boot, virtualization). The shared `cpu::detail` rows wrap long values such
as the BIOS vendor, version and date within the space beside the label.
`collectors::system` reads the registry once
(`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`: `ProductName`, which says
"Windows 10" on Windows 11 too and is corrected by build, `DisplayVersion`,
`CurrentBuild`, `UBR`, `InstallTime`; `HKLM\HARDWARE\DESCRIPTION\System\BIOS`;
the Secure Boot state), `GetFirmwareType`, `GetComputerNameExW`, and for
virtualization `PF_VIRT_FIRMWARE_ENABLED` or a hypervisor present (CPUID),
which hides the feature. A restart is pending when Windows Update's
`RebootRequired` or component servicing's `RebootPending` key exists (read
each time the view is shown; `PendingFileRenameOperations` is left out: any
installer sets it). `collectors::updates` uses the Windows Update Agent (COM,
on a thread of its own): the latest successful installation from its history
(~30 ms, once, when the view is first shown) and, only when the user clicks
Check, the software updates not installed or hidden, searched offline against
Windows Update's last scan (no server contacted; measured ~10 s).

### Battery and CPU use

RWPI runs for a long time next to the programs it measures, often on laptops. Its
own CPU time and wake-ups cost battery and disturb the figures it shows, so every
view and collector follows these rules (the current mechanism is described under
"Refresh and battery" and "Scan performance"):

- **Sample only what is visible.** A view holds its demands only while shown:
  `RootView::show` calls the view's `set_active` (or `show`). A new view adds
  itself there. A collector that holds resources between samples (handles, trace
  sessions) releases them when nothing is demanded (`worker::spawn`'s `pause`).
- **No busy waiting.** Background work goes through a provider worker
  (`rwpi_data::provider::worker::spawn`); it sleeps until a sample is due or a demand changes,
  and the UI sleeps until a reading arrives. No hand-made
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
- **Build only what is visible.** Long lists use `uniform_list` (directly, or
  through gpui-component's `DataTable`), so a redraw builds and lays out only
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
- With elevation, process history subscribes to process start and exit
  events while the UI runs and while optional service recording is active.
  Applications › Summary and CPU share the host's trace while shown.
  Each subscriber drains its own events (see "Processes that exit between
  samples").
- Deliberate exception: elevated, a trace session counts bytes sent and received
  per process as long as the app runs (see "Network data sources"): Windows has
  no other per-process traffic figure and keeps no running total, so "Since
  clear" would otherwise miss the time the pages were hidden. Its thread sleeps
  until events arrive and nothing reads it while no page needs it. Measured in
  RWPI: no visible cost with ordinary traffic, 6 ms of CPU per second at 2.6 GB/s
  of loopback TCP and 32 ms/s under 194,000 UDP datagrams per second (the worst
  case: one event per datagram), under the 50 ms/s limit set for it. Settings ›
  Applications › Network and disk I/O › "Count: Only while shown" stops it while no Applications page
  shows network data or the period.
- Deliberate exception: elevated, a second trace session counts physical disk
  reads and writes per process as long as the app runs, for the same
  reason (see "Disk data sources"), under the same setting. One event per disk
  operation; measured in RWPI: ~0 ms of CPU per second with ordinary disk use,
  4.6 ms/s under 17,000 random 4 KB operations per second, with no measurable
  effect on the process doing them.
- Deliberate exception: `NetworkData` demands the adapters' throughput as long as
  the app runs, so the Network charts have the app's whole history and the
  Network tab shows the throughput. It reads only the listed adapters' counters
  (`GetIfEntry2`, ~0.6 ms for two adapters); measured on Overview, the app used
  3.6 ms of CPU per second with it, as without.
- Deliberate exception: `DiskData` likewise demands the disks' activity as long
  as the app runs, for the Disk charts and tab: seven PDH `PhysicalDisk` counter
  arrays, ~0.2 ms per reading.
- Deliberate exception: `GpuData` likewise demands the GPUs' use as long as the
  app runs, for the GPU charts and tab, on a machine with a GPU: D3DKMT node
  and segment statistics for every engine and the sensors, ~0.1 ms per reading
  for 15 engines.
- Deliberate exception: `NpuData` likewise demands the NPUs' use as long as the
  app runs, for the NPU charts and tab, on a machine with an NPU (none
  otherwise): D3DKMT node and segment statistics, ~20 µs per reading.
- Deliberate exception: `BluetoothData` likewise demands the radios' and
  devices' traffic as long as the app runs, for the Bluetooth charts and tab, on
  a machine with a Bluetooth radio (none otherwise): 24 PDH counter arrays and
  the device nodes' connected state, ~0.2 ms per reading with no device
  connected (the radios' counters only); with devices connected, the device
  nodes (~1.8 ms) are read only when the connections change. The view uses
  the same reading as the charts and tab. With headphones streaming, the app used
  ~12.5 ms of CPU per second on Overview and ~14 ms on the Bluetooth view.
- Deliberate exception: `PowerData` likewise demands the energy meters',
  batteries' and thermal zones' readings as long as the app runs, for the Power
  charts and tab, on a machine with energy meters or a battery (none
  otherwise): two PDH counter arrays for the rails, three for thermal zones and
  one battery status query, ~1.3 ms per reading (median, 3 ms max). The view
  adds no demand of its own. Measured on the Power view (release, desktop in
  use): the app used ~20 ms of CPU per second.
- Deliberate exception: the Applications view takes one CPU reading when the app
  starts, hidden or not, as the start of the CPU page's "Since clear" period (see
  "CPU use over a period"); nothing more until a page needs data.
- The RWPI service samples regular chart counters at the speed chosen in
  Settings › Refresh › While RWPI is closed (normal, every 5 s,
  plugged in; low, every 15 s, on battery; or off) while Windows runs, RWPI
  open or not: ~2.6 ms of CPU per reading, ~0.5 ms/s at 5 s, ~0.2 ms/s at
  15 s, and meanwhile keeps the trace session for Windows' energy estimates
  running (~0.1 ms/s), so the Power view has one at once (see "The RWPI
  service" and "Power data sources").
- The service's budget while no RWPI runs: at most **5 ms of CPU per second**,
  all of its background work together, and nothing of it while Background
  refresh is off for the current power source. Within it, the service may do
  in the background what makes the app faster; what it does for a running UI
  is what the UI would do itself, so it counts as the app's. Measured idle
  (release, plugged in, normal speed, no client): 0.42 ms/s; installed, an
  hour after its last client: 0.39 ms/s over 2 minutes, with 194 MB private
  memory, nearly all of it resident: the scanner, then kept between UIs. It
  is now kept for 5 minutes after the last client that scanned left
  (`Scanner`, `SCANNER_GRACE`), then dropped: measured after a scan through
  the service, 17 MB private once dropped, against 75 MB kept before. Background work
  besides the history: searching the driver files for pool tags once at the
  service's start (~1 s of CPU, `Host::prepare_kernel`), so RAM › Pools and
  Drivers get their first reading without it.
- Deliberate exception: `MemoryData` demands the usage counters as long as the app
  runs, so the RAM Usage chart has the app's whole history. Without the System view, it reads only
  the cheap counters the chart needs (`MemoryCollector::usage`: PDH and
  `GetPerformanceInfo`, ~60 µs), not the process list; measured on Overview, the app
  used ~14 ms of CPU per second with it, as without.
- Deliberate exception: `CpuData` likewise demands the per-processor loads and
  speeds as long as the app runs, so the CPU charts have the app's whole history,
  the highest speed seen covers it and the CPU tab shows the total load. Without
  the CPU view, it reads only loads and speeds (`CpuCollector::usage`: five PDH
  counter arrays, ~0.3–0.4 ms median, no measurable change from the three load
  arrays alone), not process counts (a full sample ~0.8–1 ms).

## Key technical decisions

### GPUI

- GPUI comes from the `gpui-pre` crates (`gpui-pre`, `gpui-pre-platform`,
  renamed to `gpui` and `gpui_platform` in the root `Cargo.toml`): snapshots of
  Zed's GPUI published on crates.io, here 0.3.16 (zed@344bcda). That is the
  version gpui-component (Longbridge's GPUI Kit, 0.13.0, feature `gpui-pre`)
  is built for: its controls (tabs, input, buttons, menus, table) are used
  rather than duplicated (`gpui_component::init` and its `Root` around the
  window, set up in `app.rs`; `theme::apply` maps `theme.rs`'s colours
  onto its theme; its icons come from `gpui-kit-assets`, behind ours in
  `assets.rs`). Zed's own `ui` crate needs Zed's git GPUI and cannot be mixed
  with it. All of these versions are pinned exactly (`=`) and move together.
- The app is created with `gpui_platform::application()` (at this revision
  `gpui::Application::new()` does not exist).
- GPUI's API changes frequently. Moving to a newer version is a deliberate task:
  update GPUI and gpui-component together, fix compile errors, and run the app.
- The sources are in `~/.cargo/registry/src/*/gpui-pre-0.3.16` and
  `gpui-component-0.13.0` (its `examples/`, and `gpui-base` for the text input)
  — consult them instead of guessing the API.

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
| Driver-locked pages (estimate), the page database's size | `NtQuerySystemInformation(SystemPerformanceInformation)` (class 2), 64-bit fields newer Windows appends after the classic 312 bytes (names from System Informer's phnt; 376 bytes on build 26200): `MdlPagesAllocated` + `ContiguousPagesAllocated`, `PfnDatabaseCommittedPages`; ~10 µs, unelevated; `None` where Windows returns fewer bytes (`KernelExtras`) |
| GPU and NPU memory in RAM | `D3DKMTQueryStatistics(SEGMENT)` per hardware adapter (DXCore, without software renderers; `graphics::hardware_adapters`): `BytesResident` of aperture segments only. A discrete card's own memory is VRAM, and an integrated GPU's is set aside by the firmware (hardware reserved): neither is RAM Windows uses. ~3 µs for two adapters |

Private commit is memory promised to a process, not page-file use. Windows exposes no
per-process page-file figure; the Applications view shows "not in working set"
(private commit − private working set), which mixes never-touched, trimmed,
compressed and paged-out pages.

`MemorySnapshot::breakdown` fills categories in a fixed order, clamped so they sum
to total RAM; "Shared & other" is the remainder (shared images, mapped files, page
tables, driver-locked memory). Splitting it further needs per-page working-set data
(see below). The System view groups the categories:

- **In use**: processes (private working sets of user-mode processes), shared
  & other, GPU & NPU (resident system RAM reported by the adapters, limited
  to what remains after process private), kernel & drivers (pools, drivers,
  kernel code and the private working
  sets of kernel processes: System, Registry, Secure System), the active system
  file cache (in the system working set, so in use until trimmed to standby),
  compression store.
- **Cache**: modified, standby.
- **Free**.

In use and cache match Task Manager's "In use" and "Cached". The system
counters cannot identify NPU buffers already in private working sets.
Such overlap can make the GPU & NPU segment too large and Shared & other
too small. Applications › Memory estimates overlap per process.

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
kept in memory, not saved. Samples are timed on the worker thread. Hovering the
chart marks the nearest sample and shows its time (to the millisecond) and values
(the chart records where it was painted, `ChartBounds`; the view re-renders only
when the hovered sample changes). The legend wraps the latest values onto
as many lines as needed. Hover tooltips stay inside the window even when
only part of the chart is visible.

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

### Kernel memory

RAM › Pools (`views/pools.rs`) and RAM › Drivers (`views/drivers.rs`) break
down the System view's "Kernel & drivers". Both show one reading
(`model::kernel::KernelMemory`), taken by a worker of its own
(`provider::kernel`, `KernelData`; `views/kernel_feed.rs` holds the demand):
when either page is first shown and on their refresh buttons, never on a
schedule. Its own worker, with its own `Source` (a second connection to the
service, open only while a page demands the reading), so the page database
(elevated, ~1.2 s) does not hold up the Applications refreshes: measured
through the service, calls on the Applications connection took 0.1–0.3 ms
during a 1 s reading, which they used to wait out. The whole
reading is `Privileged::kernel_memory`: made where the privileged calls run
(the RWPI service, else the UI's process) by one `KernelCollector` per
`Host`, so what it read from driver files serves every UI, and a UI started
later gets its first reading in ~35 ms instead of ~1.3 s.
Each column header shows its filtered total. Its tooltip compares that
total with the System view's Kernel & drivers figures. The pages take
a RAM snapshot with each reading (`KernelFeed::ram`). Comparisons for
unavailable elevated columns appear on the first heading. Pools: tags;
total allocated bytes; non-paged pool of
Windows' non-paged pool (measured 940 of 961 MB); paged pool allocated of
paged pool committed; paged pool in RAM (large allocations, elevated) of the
resident paged pool (345 MB of 1.5 GB); allocations. Drivers: drivers; in
RAM; images in RAM of Drivers + Kernel code (60.3 of 66.7 MB); non-paged
pool charged (782 of 961 MB); paged pool; paged pool in RAM (263 MB of
1.5 GB).

| Data | Source |
|------|--------|
| Pool use by tag: bytes and allocations, paged and non-paged | `NtQuerySystemInformation(SystemPoolTagInformation)` (class 22, as `poolmon`); unelevated, ~0.5 ms for ~3,300 tags |
| Pool totals | `GetPerformanceInfo` (`KernelNonpaged`; `KernelPaged` is paged pool committed, in RAM or paged out) |
| Modules: file name, reported path, image size, load order | `NtQuerySystemInformation(SystemModuleInformation)` (class 11, `drivers::modules`, shared with the thread-driver lookup in `privileged.rs`) |
| Load address | the same call; Windows reports it only with `SeDebugPrivilege` (elevated), zero otherwise, so the Address column is shown only elevated, and never through the RWPI service, which hands out no kernel addresses (`DriverList::hide_addresses`) |
| Drive path | the reported path: `\SystemRoot\…` (most), `\??\C:\…`, `\Windows\…`, `System32\…` (`model::drivers::dos_path`), `\Device\…` (`identity::nt_to_dos_paths`) |
| Description, company, version | the file's version resource (`identity::version_strings`: `FileDescription`, `CompanyName`, `FileVersion` without its build tag) |
| A tag's owner | the loaded driver files that contain the tag's four bytes (`KernelCollector`, `TagFiles`): preferably as the constant of an instruction in an executable section (`mov r32, imm32`, `mov [rsp+d], imm32`), else anywhere |
| Physical pages by use and list, each driver image's pages in RAM, each large paged allocation's pages in RAM (elevated) | `NtQuerySystemInformation(SystemSuperfetchInformation)` (class 79, version 45, `SuperfetchMemoryRangesQuery` and `SuperfetchPfnQuery`, as RAMMap; undocumented, needs `SeProfileSingleProcessPrivilege`); `MMPFN_IDENTITY`'s use and list, and for pool, system PTE and driver-locked pages their own kernel address, matched to the modules' address ranges and to `SystemBigPoolInformation` (class 66, addresses only elevated) |

**What the figures mean.** Non-paged pool is always in RAM, so a tag's
non-paged bytes are RAM. Paged pool is allocated, not necessarily resident:
elevated, the pages of large allocations (a page or more) in RAM are counted
per tag; small allocations share pages with other tags, so their residency is
not known per tag (the page says so; measured: paged pool in RAM 1.5 GB, of
which large allocations ~0.3 GB). A driver's "In RAM" is what it certainly
holds: its non-paged pool and, elevated, its image's pages and its large paged
allocations' pages in RAM. Image size is the image as loaded (virtual), not
RAM. Tags add up to a little less than Windows' pools (measured: non-paged 918
against 954 MB; paged 1.4 GB allocated against 1.9 GB committed): the pools
also hold the allocator's own structures and free space between allocations.

**Owners.** Windows does not say who allocated a tag; a driver passes its tags
to the allocator as constants, so its file contains them (Microsoft's own
advice for finding an owner). Any four bytes also occur by chance in large
files (the Wi-Fi driver carries firmware), and a table of tags is data, so:

- Found as an instruction's constant in one file only: that driver's
  (`Owner::Driver`), charged to it on the Drivers page. Measured: 2,555 tags,
  1.6 GB of 2.5 GB of pool. Checked by hand for the Intel Wi-Fi driver's
  random-looking tags (`THKB`, `qkSy`): each is `mov r9d, 'tag'` in its code.
- Found only as bytes in one file: a likely owner (`Owner::Likely`, "name?"),
  not charged. Measured, and why it is not charged: unelevated, CrowdStrike's
  large tags (`ST00`, `TD01`, `SP50`, ~470 MB of paged pool) occurred only
  as bytes in `CSDeviceControl.sys`, because its other drivers' files cannot
  be read without administrator rights. Read by the service, `ST00`, `SP50`
  and `ST01` are instruction constants in `cspcm4.sys` and `TD01`, `Flca`
  and `MuFi` in `csagent.sys` (218 and 220 MB of paged pool), and
  `CSDeviceControl.sys` owns none.
- Kernel object types (`Thre`ad, `Toke`n, …: the type name's first four
  letters, in many files' strings) are the kernel's; `model::kernel::describe`
  also names a few of the kernel's largest tags. Windows ships no tag list
  (the WDK's `pooltag.txt` is not installed).
- Several files of one company: that company (`Owner::Company`); of different
  companies: several (`Owner::Several`, up to three named). Neither is charged.
- Driver files that cannot be read (endpoint security's, the crash-dump copies
  `dump_*.sys`, which have no file) are listed under both pages.

**Kernel pages** (Pools page, elevated): page tables, kernel stacks,
driver-locked pages and system PTE mappings (with the driver images) in RAM,
which are in no pool and which the System view counts under Shared & other
(measured: page tables 400 MB, kernel stacks 131 MB, driver locked 696 MB),
and pages of uses past the 12 named ones, shown as "Other" (measured: one,
use 12, ~22 MB active and 3 MB standby, at kernel addresses outside the
drivers' images; what it is is not known).

**In the System view**, Shared & other lists the ten largest mapped files
below the kernel figures. `MemoryView` reads the latest `AppsData::memory`
scan on opening the box or returning to it. It requests `AppPart::Memory`
once if there is no scan, or on Refresh. The RAM snapshot schedule never
drives a working-set scan. While visible, the panel updates once per new
scan sequence and shows the scan time and any unreadable process count.
It ranks `Attribution::modules` by resident bytes, breaking ties by path,
and omits empty entries. Tooltips show the path and up to eight applications
referencing the module. The list can overlap GPU & NPU memory and is
independent of the RAM bar's accounting.

After ranking, a background task reads the logical lengths of just those
files using `working_set::mapped_file_size`. It accepts local NT volume
paths, skips network and other devices, and runs with the app's access
rights. The view discards results from older scans. **Resident %** compares
resident pages in bytes with the file length at lookup time. An unknown
or zero length leaves the ratio blank (–). Whole pages and image layout
can make the ratio exceed 100%, shown as **>100%** with a full bar.
The working-set scan does not record the complete set of mapped ranges.

Shared & other's box also lists the kernel's part of it
(`views/memory.rs`, `kernel_in_shared`). Live, with every snapshot:
driver locked, marked ≈, and the page database's own size, from
`SystemPerformanceInformation` (see "Memory data sources"). Measured against
the page database, three readings: MDL + contiguous pages 663 MB against
650 MB driver locked (in the app: ≈681 against 668 MB), always a little
above, the difference not explained; the page database 382 MB for 8.2 M
pages (48 bytes each). It holds none of the GPU's and NPU's memory in RAM
(3.8 GB of it with 500 MB of MDL pages), so nothing is counted twice. No
cheap source was found for page tables (class 2's
`SystemPageTableCommittedPages`, 48 MB, is the system's only, against 342 MB
in the page database) or kernel stacks (thread count × 24 KB: 129 against
78 MB, idle threads' stacks being swapped out). So "Read exact figures"
(never on a schedule, ~1.2 s of CPU) takes one page database reading, the
same as the Pools page's (`KernelData::request`), and the box shows
driver locked (first, under its estimate), page tables, kernel stacks and
other kernel use with the time they were read; unelevated without the
service it says what it needs.

**Cost**, release build, unelevated (`kernel::imp::tests::measure_kernel_costs`,
ignored: run it with `--ignored --nocapture`, also elevated and as
LocalSystem):

| Step | First reading | Later readings |
|---|---|---|
| Modules (`SystemModuleInformation`) | 0.12 ms | 0.12 ms |
| Pool tags (`SystemPoolTagInformation`) | 0.27 ms | 0.27 ms |
| Large allocations (`SystemBigPoolInformation`) | 10 ms | 10 ms |
| Version resources of ~280 driver files | 393 ms | 16 ms |
| Searching them for ~3,300 tags | 1.22 s (CPU) | 21 ms |
| Whole reading | 1.29 s | 35 ms |
| Kept between readings | 6.4 MB | |
| Answer (encoded) | 88 KB | |

Endpoint security scanning the file opens makes the first reading slower on
the development machine (1.1–1.9 s seen). A file is read again only when it
changed (`FileStamp`: size and last write time) or tags it was not searched
for appeared. Elevated, reading the page database adds ~1.3 s (8.2 M pages)
every reading (1.1–1.25 s, about all of it CPU); it is not kept. It costs
little memory: +8.8 MB of peak commit, 0.1 MB held after (the query is made
in parts), so the service may read it on every request. Unelevated,
CrowdStrike's three driver files cannot be read (access denied, error 5);
elevated and as LocalSystem they can, so with the search in the service
their tags are searched in them too. Only the three crash-dump copies (no
file, error 2) are never read. Elevated, the first reading's file steps took
175 ms and 938 ms (measured again: 354 ms and 1.34 s; later readings 24 ms
and 36 ms; the page database 1.14 s the first time, 1.32 s after). As LocalSystem, in a scheduled task (below-normal
priority, throttled: the service opts out of throttling), they took 677 ms
and 2.4 s.
Tested: `kernel::imp::tests` (tag search, executable sections, live reading:
tags against Windows' non-paged pool, kept owners equal fresh ones; elevated:
pool pages against Windows' totals, images found), `model::kernel::tests`
(owners, charging, elevated figures), `drivers::imp::tests`,
`model::drivers::tests`, the views' table tests.

### CPU data sources

The CPU view (single page, toolbar tab "CPU") needs no elevation.

| Data | Source |
|------|--------|
| Name, per socket | registry `HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\<n>\ProcessorNameString`, `n` the system-wide index of the socket's first logical processor |
| Sockets, cores (with efficiency class: P/E cores of hybrid CPUs), logical processors, NUMA nodes, caches, and which logical processors each holds | `GetLogicalProcessorInformationEx(RelationAll)` (group masks of every record) |
| Max (turbo) speed | CPUID leaf `0x16` (Intel since Skylake). AMD does not report it, and the hypervisor under Windows with virtualization-based security may hide the leaf (zeros on the development machine); `CallNtPowerInformation(ProcessorInformation)`'s `MaxMhz` is the base speed. Otherwise the highest speed any logical processor was seen at since the app started, labelled "Highest seen" |
| Utilization, total and per logical processor | PDH `\Processor Information(*)\% Processor Utility`, as Task Manager (work relative to nominal speed, capped at 100 %) |
| Kernel part of it | utilization × `% Privileged Time` / `% Processor Time` of the same instance; `% Privileged Utility` does not split the utility consistently (measured 16 of 19 % against 4.7 of 10.8 % by time) |
| Base and current speed | base: `CallNtPowerInformation(ProcessorInformation)` `MaxMhz` per logical processor, read once, as Task Manager shows it (PDH `Processor Frequency` is the fallback: it now and then reports less for a processor, measured 2024 instead of 2200 MHz, which moved the base and current speed); current: base × `% Processor Performance` (uncapped, above 100 % in turbo), total and per logical processor |
| Processes, threads, handles | `GetPerformanceInfo` |
| Up time | `GetTickCount64` (includes time asleep) |

PDH instances are named `group,number` (`_Total` and `group,_Total` are totals),
so processors beyond 64 (several processor groups) are included. Logical
processors are numbered 0… in (group, number) order, as in Task Manager.

Rates are computed between two collections: over the time since the previous
sample, or, when that is longer than 30 s (sampling was paused) or shorter than
200 ms (the first sample), over a fresh 200 ms span the collector waits out once.
PDH now and then cannot compute a rate (`PDH_CALC_NEGATIVE_DENOMINATOR`; seen in
8 of 600 reads 50 ms apart); such a sample is measured once more over a fresh span.
The loads and speeds are sampled as long as the app does (`CpuData`), at Settings › Refresh › Update speed
(per view): full samples while the view is shown, only the
charts' loads and speeds otherwise (see "Battery and CPU use"). `core::history::History` is
shared with the RAM Usage chart.

The page has three boxes. **Utilization**: the key figures, and a chart of the
total load (user and kernel stacked) with the average speed as a line. The chart
has one axis, in percent: speed is drawn as a share of the max speed (or of the
highest seen, or base, if higher; `cpu::speed_scale`), with dashed lines at the
max and base speed labelled in GHz, rather than on a second GHz axis, which would
invite comparing two unrelated scales. The dashed lines and their labels are drawn
behind the bands (`components::chart::reference_lines`), the speed line over them
(`line_overlay`). The speed is PDH's `_Total` `% Processor Performance` × base:
measured, `_Total` is each processor's performance weighted by its busy time
(`% Processor Time`), not their plain average, so idle processors barely count
and the figure is the speed the work ran at, as in Task Manager.
**Logical processors (cores)**: one tile per logical processor, labelled by its
core ("Core 3", or "Core 3, thread 1" with SMT) and tagged with its core class
("Performance", "Efficient", "Mid") on hybrid CPUs; with several sockets, one
group per socket, separated by a line. Each tile's chart has the processor's
speed as a line on the utilization chart's speed scale, so tiles compare with it
and with each other; base and max are marked only on the utilization chart.
Hovering a tile's chart marks the nearest
sample and shows that processor's load, user/kernel split and speed then (the
history keeps each processor's speed, `ProcessorUse`); the tooltip is deferred
and anchored under the marker, so it draws over neighbouring tiles. The label and
footer rows keep the tile's identity tooltip. **Processor(s)**: per socket
(`CpuInfo::by_socket`), separated the same way: name, base and max speed, cores,
logical processors, SMT, NUMA nodes, caches.

Chart history in memory: an hour, one point per sample. A CPU point is 80 bytes
plus 16 bytes per logical processor (load and speed) on the heap, ~0.22 KB with 8
of them: ~0.8 MB per hour at the normal speed (1 s), ~1.6 MB at high (0.5 s),
~0.2 MB at low (4 s). A RAM Usage point is 64 bytes: ~0.23 / 0.46 / 0.06 MB. The
history `Vec`s can hold up to twice that in spare capacity.

Context switches/s were left out: `\System\Context Switches/sec` makes PDH collect
the whole `System` object, ~5–10 ms per sample.

Cost, release build (8 logical processors): opening the PDH query ~0.54 s, once,
on the sampler thread; `cpu_info` ~0.1 ms, once; a sample ~0.4–2.5 ms (typically
~1 ms), loads and speeds only ~0.3 ms. With the view shown at the normal speed the app used
~15 ms of CPU per second, as on Overview.

### Network data sources

Both Network pages work without elevation. Applications › Network lists
sockets unelevated and traffic only elevated.

| Data | Source |
|------|--------|
| Adapters: name, description, type, physical or virtual, link speeds, MAC, MTU, byte / packet / error / discard counters | `GetIfTable2` to list them (~2 ms, 56 rows on the development machine), then `GetIfEntry2` per listed adapter (~50–150 µs each) |
| Which adapters are listed | connected (`IfOperStatusUp` and media connected), not a filter driver's row or loopback, and reported by `GetAdaptersAddresses`, as `ipconfig` lists them: `GetIfTable2` also has hidden ones (WAN Miniports report themselves up) and leftovers of removed devices |
| IP configuration: IPv4 / IPv6 addresses, gateways, DNS servers and suffix, DHCP | `GetAdaptersAddresses` (~13–35 ms) |
| When to list again | `NotifyIpInterfaceChange` and `NotifyUnicastIpAddressChange` set a flag; an adapter that is gone or disconnected in `GetIfEntry2` does too |
| Sockets and their owning process: TCP connections and listeners, UDP endpoints, IPv4 and IPv6 | `GetExtendedTcpTable(TCP_TABLE_OWNER_PID_ALL)`, `GetExtendedUdpTable(UDP_TABLE_OWNER_PID)` (~1 ms for ~150 sockets) |
| Bytes sent and received per process (elevated) | real-time trace session (`etw.rs`, `NetworkEvents`) with `Microsoft-Windows-Kernel-Network`, keywords IPv4 and IPv6; events 10/26 (TCP sent), 11/27 (TCP received), 42/58 (UDP sent), 43/59 (UDP received). The callback reads the owning PID, byte count, destination and source at fixed offsets and adds the bytes to per-PID counters |

Throughput is computed between two readings of the counters, like the CPU loads:
over the time since the previous sample, or over a fresh 200 ms span when that is
shorter than 200 ms or longer than 30 s. The **total** is that of the physical
adapters (or of all listed ones when none is physical): traffic through a
virtual adapter (VPN, Hyper-V switch, Tailscale) also passes a physical one, so
adding it would count it twice. The busiest link is the highest share of its
link speed (the busier direction) any physical adapter used.

**Network › Adapters** has three boxes. **Throughput**: received and sent, the busiest link and
the adapter count, and a chart of the total, received and sent stacked, in bits
per second. Its scale is 1, 2 or 4 × 10ⁿ bits per second above the highest stack
in view, at least 100 Kbps (`network::chart_scale`), so the quarter lines fall on
round numbers and an idle link does not magnify noise; hovering marks the nearest
sample as on the CPU charts. **Adapters**: a tile per listed adapter with its own
chart on its own scale, tagged with its type ("Virtual" for virtual ones) and
link speed. **Adapter details**: type, link speed, counters since the adapter
started, MAC, MTU and the IP configuration (addresses one per line). The chart
history is kept as for CPU and RAM (an hour, `NetworkHistory`; a point is ~90
bytes plus 24 per adapter). Settings › Refresh › Update speed (per view; as the
System view's).

[**Network › Ports**](docs/network-ports.md) requests `AppPart::Ports` from
the Apps worker while visible, on Network's schedule and on manual refresh.
One enumeration serves both Ports and `AppPart::Network` when due together.
Ports alone requests no traffic trace. `AppsData` pairs raw `OwnedSocket`
rows with the same pass's CPU sample, so a later CPU sample cannot replace
the process identities. The view matches running processes only, keeps
unmatched sockets and uses process creation time in the selection key.
The full view starts with TCP listeners on all addresses. The compact table
in the Network detail panel starts with all states for its selected owner.
Both use `views/ports.rs` and the existing `ListTable`. Each socket retains
its raw endpoints. Both tables parse the search field once per edit.
IP fragments match anywhere in either address, ignoring case. Digits also
match the local port exactly. Complete IPs also match by canonical address.
An explicit numeric IPv6 scope ID requires an exact address and scope.
The cell renderer highlights literal matches in the displayed IPs and
exact local port matches. Equivalent IP spellings with no literal match
highlight the displayed address. Only visible cells compute text ranges.
The filter and the remote address column share the same rule for ignoring
listener and UDP remote endpoints. Hostname updates leave the filter intact.
Address and port columns sort independently. The view
captures the app key and process instance when opening the context menu.
Jumping to an owner activates the built-in Network page on Last refresh.
Expanding the detail table filters Ports by the same app key or process
instance. A new process with a reused PID cannot inherit that filter.

`ports/menus.rs` measures the padded toolbar separately from the table
so opening the Columns panel only changes the table's available width.
The full view uses the most detailed layout that fits with a minimum
width for the search field. It caches the measured button widths across
resizes and refreshes. Changes to filters, language, text size, display
scale or lookup progress trigger new measurements.

`ports/names.rs` shares four background lookup slots per view between
individual requests, one-time batches and optional automatic resolution
of visible rows. A batch snapshots the filtered list in viewport-first
order and counts distinct uncached addresses, including calls already in
flight. Cancellation drops queued batch work. Completion updates are
coalesced over 80 ms and re-sort only when sorting on hostname. Loopback
uses `localhost` locally. Other lookups use the Windows collector's
`GetNameInfoW` with `NI_NAMEREQD`.
The cache uses the address including the IPv6 zone, ignoring the port, with
a five-minute lifetime for successes and one minute for misses. Each view
keeps at most 1,024 entries. Only the explicit browser action sends a
public IP to IPinfo. It excludes special-use ranges conservatively using
the IANA [IPv4](https://www.iana.org/assignments/iana-ipv4-special-registry)
and [IPv6](https://www.iana.org/assignments/iana-ipv6-special-registry) registries.
The saved screen IDs are `network` (Adapters) and `network-ports` (Ports).

**Applications › Network** lists the applications of the CPU sample taken in the
same pass: the network sample is grouped by it (sockets and traffic carry PIDs,
which `network::instance_of_pid` resolves to the running instance, or the latest
exited one). A network part (`AppPart::Network`) is therefore always taken with a
CPU sample; the trace session is started before that CPU sample, so the first
traffic figures cover its moment, and the first sample after starting waits until
the session has run 200 ms. Columns: total, received and sent per second
(elevated), TCP connections, listening ports, UDP endpoints; the detail panel adds
processes and a scrollable table of all matching sockets. Unelevated, the
page shows sockets only, with the "Restart as administrator" link; Summary shows a
Network column only where traffic is measured (it demands the network part only
when elevated). Traffic of PIDs not in the CPU sample (processes that started and
exited between samples) is reported as unattributed; closed connections waiting
out `TIME_WAIT` (PID 0) as owned by no process. Summary and Network both
exclude loopback from Total, Received, Sent, average rate, composition bars,
sorting by these measures and the unattributed traffic note. Network shows
loopback in two separate sortable columns and in the detail panel (rates
on Last refresh, bytes on Since clear). Connection counts and the socket
list include local connections. Applications and Processes use the same rules.

The trace classifies each event before grouping by PID. Either endpoint
in `127.0.0.0/8` or `::1` counts as loopback, including IPv4-mapped IPv6
addresses. This works for mixed traffic and sockets closed before refresh.
The service sends inclusive counters and their loopback subsets (`Traffic`,
since protocol 14). The UI computes external throughput from the difference in
bytes before rounding. Since clear uses the same subtraction on accumulated
bytes. Both pages count connections to other addresses, including the
machine's own LAN address, as external traffic. Adapter counters are
independent.

**Over a period** ("Since clear", the Period switch shared with Summary and CPU):
Windows keeps no running total of traffic per process, as it does for processor
time, so `AppNetworkCollector` adds up what the trace counts
(`network::NetworkPeriod`, per process instance) from the period's start (the
app's start, or Clear, which resets it with the CPU period). Every drain of the
trace feeds both the last-refresh rates and the period; PIDs are resolved by the
CPU period's processes, which include those that exited during it. With
Settings › Applications › Network and disk I/O › "Count: Always" (the default) the session runs as
long as the app does, so the period counts traffic while the pages are hidden;
with "Only while shown" it stops (`pause`) and the period says for how much of
it traffic was counted (`NetworkPeriod::covered`). The page then lists the
period's applications (exited ones included) with data received, sent and in
total and the average rate over the counted time; Summary's Network column
becomes the non-loopback data since the clear and its CPU column the average over the period.
Unelevated, there is no traffic over a period: the Network page shows only a
notice with the "Restart as administrator" link, and Summary says that network
use per application needs administrator rights. Tested end to end, elevated:
`app_network::imp::tests::period_counts_traffic_while_paused_only_when_always`.
To check IPv4 and IPv6 TCP and UDP on loopback, run the following test
alone, elevated or with `RWPI_TEST_THROUGH_SERVICE=1` and a matching service.

```powershell
cargo test --release -p rwpi-data --lib -- loopback_is_counted_only_in_loopback_columns --ignored
```

Cost, release build, unelevated, 2 listed adapters: a throughput reading ~0.6 ms
(two `GetIfEntry2`), listing again ~13–35 ms on a change notification, a full
sample the same plus nothing (addresses are cached). The app used ~9 ms of CPU per
second with the Network view shown at the normal speed and ~10 ms on
Applications › Network refreshing every 5 s (CPU sample plus sockets); Overview
3.6 ms/s with and without the always-on throughput sampling.

Cost of the trace session, release build, elevated, measured in a probe that
holds the session as RWPI does, with traffic from a separate process:

| Traffic | CPU in RWPI | Effect on the process doing it |
|---|---|---|
| Ordinary background (~30–40 KB/s), read every 15 s / every 1 s | ~0 / ~1 ms per second | none measurable |
| Loopback TCP at 2.6 GB/s (39,000 sends/s) | 6.2 ms per second | 5 % less throughput, +3 % CPU |
| Loopback UDP, 194,000 datagrams/s of 200 bytes | 32 ms per second | same throughput, +6 % CPU |

Starting the session takes ~1 ms; buffers are 64 KB (~1,300 events each), up to
64 of them; decoding is a fixed-offset read and a hash-map update per event. The
trace counted the bytes moved exactly (sent and received, loopback included).

**CPU cost of separating loopback** (release build, user + kernel CPU time).
A local comparison with the previous build alternated the order of the
two builds in each pair. The refresh benchmark encoded and decoded a
service answer for 64 active PIDs, updated the period, grouped traffic and
sockets for 400 processes in 200 apps and formatted 30 visible rows (three
rates before, five after). It excluded pipe I/O, GPUI layout and painting.
Medians of ten runs per build:

| Work | Before | With loopback columns |
|---|---:|---:|
| Event callback, 20 million synthetic TCP/UDP events per run, both address families | 18.0 ns/event | 20.3 ns/event |
| Network refresh using an existing socket list, 10,000 per run | 46.9 µs | 53.1 µs |
| Network refresh including Windows socket enumeration (321–331 sockets), 1,000 per run | 0.938 ms | 0.953 ms |

The last difference is one Windows CPU accounting tick per 1,000 refreshes.
In a separate 20-pair run with more variation in system load and socket
count, the median paired difference was zero. Event processing runs
continuously while counting, separately from the refresh.

### Disk data sources

Disk › Disks needs no elevation. Disk › File activity requires administrator
rights or the RWPI service. Applications › Disk shows file I/O unelevated
and physical disk I/O elevated.

| Data | Source |
|------|--------|
| Per physical disk: active time, read / write bytes and operations per second, average response time, queue length | PDH `\PhysicalDisk(*)\…` (`% Idle Time`, `Disk Read/Write Bytes/sec`, `Disk Reads/Writes/sec`, `Avg. Disk sec/Transfer`, `Current Disk Queue Length`); active time is 100 % − idle time, as Task Manager shows it; instances are named "<disk number> C: D:" |
| Model, bus, removable | `IOCTL_STORAGE_QUERY_PROPERTY(StorageDeviceProperty)` on `\\.\PhysicalDrive<n>`, opened without access rights |
| SSD or HDD | `IOCTL_STORAGE_QUERY_PROPERTY(StorageDeviceSeekPenaltyProperty)` |
| Capacity | `IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` |
| Volumes on each disk, label, file system, free space | `FindFirstVolumeW` / `GetVolumePathNamesForVolumeNameW`, `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS` (first extent), `GetVolumeInformationW`, `GetDiskFreeSpaceExW` |
| File I/O per process: bytes moved by read and write operations (files with cache hits, pipes, devices) | `SystemProcessInformation`'s `ReadTransferCount` / `WriteTransferCount`, read with the CPU sample (`ProcessCounters::read_bytes`), so rates and "Since clear" totals come with it, unelevated, for every process |
| Physical disk I/O per process (elevated) | real-time trace session (`etw.rs`, `DiskEvents`) with `Microsoft-Windows-Kernel-Disk`, keyword `0x8000000000000000` (the provider declares none; its events carry it); events 10 (read) and 11 (write), 48 bytes each (DiskNumber, IrpFlags, TransferSize, Reserved, ByteOffset, FileObject, Irp, HighResResponseTime; no issuing-thread field in this version). Without manifest templates, the size is read at offset 8. The event header names the issuing process (measured: a thread's unbuffered I/O came with its own process and thread ID, the cache manager's write-back with System's), resolved to an instance as for network traffic |

Disks are described once and again when PDH's instance names change (a disk or
volume came or went); free space is read with every full sample. Measured,
release build, one NVMe disk: a reading of the activity ~0.2 ms, a full sample
~0.6 ms, the first one ~200 ms (the rate span) with the descriptions.

**Disk › Disks** has three boxes, as the Network view: **Throughput** (read and write of
all disks stacked, the scale a power of two of at least 64 KB/s,
`disk::chart_scale`; the busiest disk's active time), **Disks (active time)** (a
tile per disk charting its active time 0–100 %, tagged SSD or HDD), and **Disk
details** (type and bus, capacity, current figures, and each volume's space as a
bar). The history is kept as for the other views (`DiskHistory`). Settings ›
Refresh › Update speed (per view).

**Disk › Open files** (`disk-open-files`, `views/open_files.rs`) scans once on
first use, then only by request. A completed list survives navigation and stays
searchable during refresh. The picker sets a quoted, case-insensitive path
filter. Filtering runs against the snapshot. Each scan requests one `AppPart::Cpu` reading
for the application groups. The row menu matches the PID and creation time
against the latest reading and skips exited processes. Both Disk tables use
`OpenOwner` to reveal the application or process on its Disk page. Explorer
actions use the file row's path. The provider starts one worker lazily, with a
separate reply channel per request. Each refresh tries a temporary, verified
service connection without starting a stopped service. An unavailable,
incompatible or disconnected service falls back to the UI's permissions.
A failed scan reported by the service remains an error.

Protocol 29 adds the argument-free `OpenFiles` call for admitted clients.
The first call queues one scan on the service's shared worker. Each call
waits up to 100 ms, returning a pending reply until the final snapshot is
ready in shared memory. Dropping the UI task closes its connection on the
next reply. Disconnecting drops that client's pending request and the worker
checks for cancellation between Windows calls. A stalled filesystem can delay
the next scan, but cannot hold up the other samplers or window shutdown.

The collector needs no trace session. It verifies PID and creation time independently for handle
and mapping queries. `ProcessHandleInformation` supplies each process's file
handles, identified by the type index of a known file. Zero-access local
duplicates are checked with `GetFileType` and named with
`GetFinalPathNameByHandleW`. `VirtualQueryEx` walks mapped and image allocations
and `GetMappedFileNameW` resolves each allocation once. Anonymous pagefile
views have no file name. Counts are grouped per process and observed NT path,
then translated to drive paths. The collector limits the snapshot while
building each process's map, counting each process/path pair once against
both 1,048,576 rows and 128 MiB of UTF-8 NT path names. Incomplete processes
and truncation are reported. Names can change during a scan and aliases can differ.
Neither count establishes a sharing violation.

`views/open_files/index.rs` prepares each snapshot in the background,
sharing repeated paths and process details. The index keeps one ascending
order for the current sort column. Filters scan rows sequentially, compute
totals and select matching indices in that order. Reversing the sort reuses
the same indices. Typing waits 150 ms after the last change. Clearing the
field and choosing an exact path start immediately. Only the latest task
publishes its rows, highlights and totals to `ListTable`. The old snapshot
stays available until replacement and is released off the UI thread.
Column fitting samples up to 512 rows in this view to bound text layout.
Run the large synthetic test with
`cargo test --release -p rwpi-app million_open_files -- --ignored --nocapture`.

Both Disk file tables use `components::icons` to request icons as rows enter
view. A generic file glyph reserves 22 logical pixels until the bitmap is
ready. GPUI caches background loads by source and physical size. File types
use a lowercase extension and a synthetic name with `SHGetFileInfoW` and
`SHGFI_USEFILEATTRIBUTES`. Only drive-path executables try the application
icon extractor first. An unresolved name or failed lookup keeps the glyph.

**Disk › File activity** (`disk-files`) requests `AppPart::Files` at the Disk
refresh interval. The original charts keep the screen ID `disk`. Only this
page requests `Trace::Files` (service protocol 25), independent of the
physical disk counters and their Always setting. The service and the elevated app use the same
`Microsoft-Windows-Kernel-File` consumer in `etw/imp/files.rs`. Open and Close
(12 and 14) track names by FileObject. Name events (10 and 11) maintain the
FileKey fallback. At startup the collector also requests the filename keyword
from KernelRundownGuid in the same session. [FileRundown events](https://learn.microsoft.com/en-us/windows/win32/etw/fileio-name)
(opcode 36) can supply names for already-open files. The collector waits up
to 500 ms for provider configuration, then checks delivery at the first
drain after two seconds. With no usable names it starts a separate rundown
session, opens its consumer before enabling the provider, and releases the
session on the first drain two seconds later. If startup fails it retries
on the primary session. Live tracing continues independently. Clock caches
give recently used entries a second chance at eviction (262,144 file keys
and 65,536 opens). Debug logs count rundown names, cache sizes and evictions,
request matches and misses, outstanding lookups and successful handle matches.

For unresolved activity of at least 64 KiB, a background worker checks up to
16 busy opens at most once every three seconds per session. Only one worker
can be active per host process. It matches the issuing PID and FileObject in
SystemExtendedHandleInformation, duplicates matching handles with zero access
and checks the duplicates against a second snapshot to reject handle reuse.
GetFinalPathNameByHandleW asks for the opened NT path on disk handles. The
worker holds a weak reference to the collector. Expired or invalidated results
are ignored. A blocked filesystem cannot block collection or shutdown.

Protocol 27 adds short-lived opaque IDs for up to 16,384 pending PID and ID
pairs per batch and a separate map of late names. The collector keeps kernel
identifiers local and collects no stacks. It tracks missing keys (or objects
if the key is zero) for eight seconds, retiring them on key deletion or object
close. Each window retains provisional rows for ten seconds of refreshes,
showing one unnamed row per process instance. A late name moves only matching
rows into the named period total, preserving their original owner and latest
request. Rates include each request only in the interval that observed it.
Clear drops pending rows along with the period. Only names associated with
observed activity reach the UI.

The elevated test `names_files_opened_before_tracing` starts with its input
and output open, then repeats with filename events disabled to exercise the
handle fallback independently. On Windows build 26300 the first run received
120,372 rundown names with zero evictions. Both runs identified both files.

Read and Write (15 and 16) contribute requested bytes by PID and path.
Each contributes once to the total. IRP_PAGING_IO and IRP_NOCACHE can overlap,
and Ordinary means neither. Flush (21) adds a count without bytes. The latest
request by performance-counter timestamp supplies the issuing TID and byte
offset when available. Aggregates survive merging for subscribers, drive-letter
conversion and the selected period. Each batch retains up to 16,384 rows and
flags truncation for the UI. The worker resolves drive letters locally. The
table matches owners against live processes in the same CPU sample, sorts
by combined rate by default and sums only filtered rows.

Protocol 28 adds physical disk transfers and trace health to file activity.
The File activity session also enables Microsoft-Windows-Kernel-Disk for
the same interval. This leaves the Applications disk trace independent.
The x64 v0 read and write completions supply the disk number, transfer
size, disk offset, filename identifier, priority bits and response time in
performance counter ticks. Both streams use the same filename cache. Disk
totals stay separate by device, process and path. Each row retains the last
priority and sums response times and operation counts for weighted means.
Drive-letter conversion retains the original NT name for display.

The six continuous trace subscriptions check for an ended consumer on
read. The host drains the old session, preserves each subscriber's batch and
restarts collection. Lost ETW events and real-time buffers are logged as
deltas. File activity also flags affected intervals, rolling averages and
totals since clear. One-shot recordings keep their original boundaries.

Each window keeps separate FileHistory instances for file requests and
physical transfers. Each keeps up to 16,384 rows including filtered rows.
New windows use the last period selected in File activity, saved as
`file_activity_period` in `settings.txt`. Missing or invalid values default to
the 60-second view. Activity history stays in memory for the current window.
The optional `file_activity_group_by_path` setting defaults to off. The
view groups matching process rows by exact nonempty path and disk after
resolving late names and choosing the period. It keeps the original process
instances and PID 4 activity intact. The table places sorted process rows
under their expanded summary. Totals include only top-level rows. Export
uses the detail rows of expanded groups unless the summary is selected.
The 60-second view aggregates samples ending within the window, including
quiet intervals, with a cap of 131,072 row samples per mode. The page also
offers interval rates and accumulated totals. Selection follows the process
instance, path and disk. Clipboard and CSV output use listed rows in visible
column order. CSV uses UTF-8 with a BOM and quotes spreadsheet fields.
An unresolved PID stays separate from known instances. `AppsData` emits each
file sample so coalesced UI notifications cannot skip intervals. Clear changes
the file generation, drops the window's history and rejoins the file trace.
Late readings of the previous generation are ignored. File events use raw
performance-counter timestamps to match the shared trace's cut. Switching
pages withdraws demand without clearing totals. No file period is recorded
in the service's background history.

**Applications › Disk** lists the applications of the CPU sample. File I/O
(read and write per second, from the CPU sample) is always shown; physical disk
I/O (elevated) adds Disk, Disk read and Disk write columns and becomes what the
bar and the sort show. I/O the kernel issues on its own (the cache manager's
lazy writes of what applications wrote, paging) is charged to System, as the
events name it. Over a period ("Since clear") the page shows file I/O totals
from the CPU period (unelevated too) and, elevated, physical disk totals the trace
counted (`disk::DiskPeriod`, with the same Always / Only while shown setting as
network). Summary has a Disk column: physical disk I/O where measured, else file
I/O ("File I/O"). Unelevated, the page offers the restart as administrator for
physical disk I/O.

Tested: `disk::imp::tests::samples_every_physical_disk_with_its_volumes` (live);
`etw::imp::tests::counts_disk_io_by_issuing_process` writes and reads 4 MiB
without the cache and requires them charged to the test's own process (elevated;
skipped unelevated).

Cost of the trace session, release build, elevated, measured in a probe that
holds it as RWPI does, with disk I/O from a separate process doing unbuffered
random 4 KB reads and writes on an NVMe SSD:

| Disk use | CPU in RWPI | Effect on the process doing it |
|---|---|---|
| Ordinary background, read every 15 s / every 1 s | ~0 / ~1 ms per second | none |
| 17,000 random 4 KB operations per second | 4.6 ms per second | none measurable (17,000 ops/s with and without) |

The trace counted the bytes moved (973 MB against ~940 MB the process wrote and
read, plus background I/O).

### GPU data sources

The GPU view (toolbar tab "GPU", a section per GPU) and Applications › GPU need
no elevation. Both, the tab, Summary's GPU column and the setting exist only on
a machine with a GPU (`Present`).

| Data | Source |
|------|--------|
| Which GPUs there are, name, integrated or discrete, memory sizes, driver version | DXCore: hardware adapters with `D3D12_GRAPHICS` (`gpu::adapters`; not NPUs, not the Microsoft Basic Render Driver) |
| Engines and their names | `D3DKMTQueryAdapterInfo(KMTQAITYPE_NODEMETADATA)` per node: engine type (3D, video decode, copy, …) and, for type "other", the driver's name ("Compute", "Neural", "GSC"; some are unnamed: "Engine 8"). Node order is PDH's `eng_<n>` |
| Utilization per engine | `D3DKMTQueryStatistics(NODE)` `GlobalInformation.RunningTime`, a running total in 100 ns units, between readings |
| Memory in use | segments, as for the NPU: aperture segments (RAM) and the GPU's own |
| Temperature, power, fan, memory clock | `KMTQAITYPE_ADAPTERPERFDATA` per sample and `KMTQAITYPE_ADAPTERPERFDATA_CAPS` once per open adapter (see [GPU sensor measurements](#gpu-sensor-measurements)) |
| Running time per process and engine, GPU memory per process | PDH `\GPU Engine(*luid_<gpu>*)\Running Time` (read raw: see below) and `\GPU Process Memory(*luid_<gpu>*)\Dedicated Usage`, `Shared Usage` |

**Running totals can be negative.** Measured: the 3D engine's total, and the
window manager's on it, read about −1.98 × 10¹² (100 ns), rising steadily: a
fixed offset, so only differences mean anything. Totals are kept as signed 64-bit
values and only differences used (`graphics::ran_between`); PDH's are read as raw
integers (`pdh::read_raw_array`), since a double cannot subtract such values
exactly. The engines' totals also include processes that have exited, so the
processes' totals do not add up to them, but what ran in between does: within
100 ms per second on every engine
(`app_gpu::imp::tests::running_times_add_up_to_each_engines_total`).

The headline figure is the busiest engine's utilization (`GpuUse::busiest`), as
Task Manager shows it: engines run unlike work at once (3D, video, copy), so an
average would mean little. The page has, per GPU, **Utilization** (that figure
over time, the busiest engine named, sensors where reported), **Engines** (a tile
per engine with its own chart, as the CPU view's logical processors), **Memory**
(shared and, on a discrete card, dedicated) and **GPU** (details).

**Applications › GPU** lists the applications of the CPU sample with their
busiest engine's share and which engine it was, a bar of the kinds of work (3D,
video, copy, compute, other) and GPU memory. GPU memory per process is shown as
Windows reports it and labelled so: a surface shared between processes (window
contents) counts in each, so it overlaps (measured: 6.5 GB over processes, DWM
3.4 GB, against 715 MB the GPU held in RAM) and is never added into totals or
"freed if closed"; dedicated memory only with a discrete GPU. **"Since clear"**
adds up running time per engine from the running totals (`gpu::GpuPeriod`), as
for the NPU, and shows the busiest engine's time and average share. Summary has
a GPU column (the share, or "Avg GPU").

**GPU memory split between processes (elevated).** Windows'
per-process counters overlap. `graphics::allocations` asks the graphics kernel
(`Microsoft-Windows-DxgKrnl`) to replay its state. `AdapterAllocation` (35) gives
each global handle, size, creator and adapter. `DeviceAllocation` (38) maps
device handles to global handles and identifies each process using them.
`DpiReportAdapter` (110) supplies the adapter LUID.

For physical residency, `ReportCommittedAllocation` (80, Info even during
replay) places a device allocation in a segment. `ReportCommittedGlobalAllocation`
(227) and `ReportMarkedGlobalAllocation` (391) report global handles directly.
Marked allocations can still occupy VRAM after a residency request ends.
Events arrive out of order, so the collector resolves the device handles
after the replay goes quiet and counts each global allocation once.
`model::gpu::split` divides each resident allocation equally among its users.
It also computes the full, owned and exclusive sizes.

On a GeForce RTX 4080, counting `VidMmMakeResident` (374) references gave
1,964.6 MiB. Segment placements gave 4,236.4 MiB, matching the GPU view's
4,084.1 MiB dedicated plus 152.3 MiB shared. Both captures found 5,415.3 MiB
allocated. Under the Direct3D test load, resident shares and adapter counters
both gave 4,806.3 MiB. These are separate snapshots and can differ as
applications allocate or release memory.

`crates/rwpi-data/examples/gpu_trace_probe.rs` lists the provider's events.
`tests/gpu_usage.rs` checks the collector against
helper processes with known GPU use (a private 128 MiB buffer, a 128 MiB texture
created by one process and opened by another, a busy process): unelevated,
Windows' counters (the shared texture in full for both) and running time;
with tracing, the split (the texture ½ and ½) and total resident shares
against dedicated plus shared usage before and after capture. On an integrated
GPU the test also scans both helpers and checks that the texture contributes
to neither process's Freed estimate. The tolerance
is 3% or 8 MiB, whichever is larger. To request the trace directly with
Performance Log Users rights, run
`cargo test --release -p rwpi-data --test gpu_usage -- --trace`.
The test selects the adapter running
the busy helper's copies and checks shared usage on integrated GPUs and dedicated
usage on discrete GPUs. The memory helpers clear resources on the GPU because
uploading initial data can leave extra staging buffers in the allocation trace.
Only the busy helper uploads a pixel pattern. It copies between two 16 MiB
textures to reduce eviction of the 128 MiB allocations under test. In the
earlier test with 128 MiB scratch textures, the pattern raised busy time
on an Intel Arc 140V from 3.5% to 98%.

In the app the snapshot is an Applications part (`AppPart::GpuMemory`), taken
with elevated access while Applications › GPU (last refresh) is shown and
with every memory scan when the machine has an integrated GPU or an NPU.
The discrete GPU chart requests the same part while visible and releases
its demand when hidden. Applications › GPU then shows **Memory** (the fair share
of resident allocations across dedicated and shared memory) and
**Allocated** (the fair share of all of them) instead of Windows' overlapping
counters. Measured, release build: a snapshot takes ~0.45 s and 47–78 ms of CPU
(125 ms the first time), about what a memory scan costs, so it follows the same
refresh schedule and on-battery policy.

**Dedicated memory on discrete GPUs.** Service protocol 12 adds two independent
flags to each allocation. `ReportSegment` (78) maps each adapter's one-based
segment IDs to a mask of dedicated segments, excluding apertures and segments
populated from system memory. **Pinned VRAM** requires an explicit `Pinned`
report in a dedicated segment from event 80. Events 227 and 391 alone can't
establish a pin. **VRAM-only** requires current dedicated residency and a
nonempty `AdapterAllocation.dwWriteSegment` mask entirely within the dedicated
mask. This uses the [WDDM 2+ supported segment set](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmddi/ns-d3dkmddi-_dxgk_allocationinfo).
It describes where the GPU can use the allocation. Eviction is still possible.

Applications splits each measure among users. The GPU view keeps per-adapter
totals from live traces and overlays two lines on the dedicated/shared
stack. Each chart point uses the most recent preceding trace for up to two
refresh intervals (five seconds for a manual snapshot). The lines can overlap.
In one RTX 4080 capture, all 382.5 MiB reported pinned was also part of the
1,274.9 MiB restricted to VRAM. A pin alone doesn't establish that restriction.

Keep these allocation traces on demand. With RWPI closed on the RTX 4080
machine, tracing every five seconds raised the installed service's CPU use
from 0.90 to 11.32 ms/s, above the 5 ms/s budget. Both measurements covered
two minutes with regular chart sampling enabled at the same five-second interval.

Cost, release build, one integrated GPU with 15 engines: listing ~2.8 ms, once;
a reading of all engines, memory and sensors ~0.1 ms (median, 0.5 ms max); the
per-process PDH reading ~0.73 ms (PDH collects the whole `GPU Engine` object)
with each CPU sample while a GPU page or Summary is shown. Opening the PDH query
took 0.77 s in a fresh process, once, on the Applications worker at startup.

#### GPU sensor measurements

Compared the release collector on a GeForce RTX 4080 (Windows driver
32.0.16.1088, NVIDIA 610.88) with `nvidia-smi` and NVIDIA's
[`nvmlDeviceGetFanSpeedRPM`](https://docs.nvidia.com/deploy/nvml-api/latest/api/group__nvmlDeviceQueries.html).
Each column pair covers 55 successive readings. The desktop had no test load
(6% average GPU use). The `gpu_usage` test's `busy` helper copied Direct3D
textures (87% average GPU use). Temperature and power are means.

| Sensor | Desktop, RWPI | Desktop, NVIDIA | Copy, RWPI | Copy, NVIDIA |
|---|---:|---:|---:|---:|
| Temperature | 49.2 °C | 49.1 °C | 60.7 °C | 60.9 °C |
| Power | 5.9% | 20.7 W / 340 W ≈ 6.1% | 49.5% | 168.7 W / 340 W ≈ 49.6% |
| Fan | 0 rpm | 0 rpm | 0 rpm | 0 rpm |
| Memory clock range | 405–5,001 MHz | 405–5,001 MHz | 11,201 MHz | 11,201 MHz |

The [Windows readings](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/ns-d3dkmthk-_d3dkmt_adapter_perfdata)
use tenths of a degree Celsius, tenths of a percent, rpm and Hz respectively.
The power percentage agreed with the enforced limit on this card. Power
samples can differ as the load changes and briefly exceed 100% (106.7%
observed). In a separate sustained load sample, Windows reported 1,862 rpm
and NVML reported 1,762 and 1,862 rpm for fans 0 and 1. Windows gives one
speed. The `nvidia-smi` fan percentage alone cannot verify rpm.

The integrated Intel GPU previously tested returned four zeros. Windows
provides no validity flag per reading. RWPI hides zero temperature, power
and clock values. For a fan, a positive
[`MaxFanRPM`](https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/d3dkmthk/ns-d3dkmthk-_d3dkmt_adapter_perfdatacaps)
(3,000 here) or a positive speed since opening that adapter lets RWPI show
subsequent zero readings. A failed performance query hides all four values
for that sample. Drivers that report neither a maximum nor a positive speed
leave a stopped fan indistinguishable from an unsupported sensor.

To compare another card, run these commands at idle and during a steady load.
The ignored test prints the raw driver data and RWPI's interpretation.

```powershell
cargo test --release -p rwpi-data --lib sensor_readings -- --ignored --nocapture
nvidia-smi --query-gpu=name,temperature.gpu,power.draw,enforced.power.limit,fan.speed,clocks.mem --format=csv
```

### NPU data sources

The NPU view (single page, toolbar tab "NPU") and Applications › NPU need no
elevation. Both, the tab and Summary's NPU column exist only on a machine with an
NPU (listed once at startup, `npu::adapters`); Settings › Refresh › Update speed
(per view) likewise.

| Data | Source |
|------|--------|
| Which NPUs there are, name, LUID, shared and dedicated memory size, driver version | DXCore: adapters with `DXCORE_HARDWARE_TYPE_ATTRIBUTE_NPU` (Windows 11 24H2; declared by hand, the `windows` crate lacks it), else hardware adapters with `D3D12_GENERIC_ML` but not `D3D12_GRAPHICS` |
| Engines, utilization, clock speed (current and maximum) | `D3DKMTQueryStatistics`: `ADAPTER` (node and segment counts), `NODE` per engine (`GlobalInformation.RunningTime`, a running total in 100 ns units, and `NodePerfData.Frequency` / `MaxFrequency`) |
| Memory in use | `D3DKMTQueryStatistics(SEGMENT)`: `BytesResident` of aperture segments (shared system memory) and of the others (dedicated) |
| Running time and memory per process | PDH `\GPU Engine(*luid_<npu>*)\Running Time` (100 ns, a running total per process and engine; the partial wildcard keeps the array to the NPU's instances) and `\GPU Process Memory(*luid_<npu>*)\Dedicated Usage`, `Shared Usage`; instances are named `pid_<pid>_luid_…`. Every process that has the NPU open is listed, unelevated (D3DKMT's per-process queries need a process handle, which the processes using the NPU here, `WorkloadsSessionHost`, do not grant unelevated) |

Utilization is the engines' running time over the interval, averaged over the
engines (`npu::utilization`), so per-process shares add up to it, as processor
shares do (Task Manager shows the busiest engine; the same for one engine, as on
the Intel NPU here). It is computed between readings as for the other charts:
over a fresh 200 ms span the first time or after more than 30 s. Measured, the
processes' running times add up to the NPU's own total exactly
(`app_npu::imp::tests::running_times_add_up_to_the_npus_total`). A driver restart
gives the NPU a new LUID: a failed query lists the NPUs again.

The page has, per NPU, **Utilization** (key figures and a chart, the clock speed
as a line on the same scale, as a share of the maximum speed), **Memory** (shared
and dedicated memory in use, stacked, the scale a power of two of at least 256 MB,
`npu::memory_scale`) and **NPU** (details). The history is kept as for the other
views (`NpuHistory`).

**Applications › NPU** lists the applications of the CPU sample taken in the
same pass, with the share of the NPU's time and NPU memory; PIDs are resolved by
that sample (`network::instance_of_pid`). Running time is a running total per
process, so **"Since clear"** needs no trace: `AppNpuCollector` adds the
difference between consecutive readings to the period, per process instance
(`npu::NpuPeriod`), and the first reading at startup (or at Clear) is its start.
Nothing runs in between; what a process ran after the last reading before it
exited is lost. Summary has an NPU column (the share, or "Avg NPU" since the
clear) and, in the detail panel, the NPU figure of applications that have it
open.

Cost, release build, one NPU (Intel AI Boost): listing the NPUs ~2.3 ms, once;
a reading of the NPU's use ~19 µs (median, 40 µs max); the per-process PDH reading
~0.18 ms (median, 0.4 ms max) with each CPU sample while an NPU page or Summary is
shown. Opening the PDH query takes ~0.36 s, once, on the Applications worker at
startup.

**GPU and NPU memory in Applications › Memory.** NPU memory is RAM (DXCore
reports no dedicated memory for the Intel NPU here), and so is an integrated
GPU's. The working-set scan can see device pages as private NPU buffers,
anonymous shared memory or mapped data files. Other allocations are held
for the device alone. After each scan, elevated,
the allocation snapshot gives each process's fair share of resident allocations
of integrated GPUs and NPUs (a discrete card's memory is not RAM); unelevated,
`graphics::DeviceMemory` reads each process's NPU memory (PDH `GPU Process
Memory(*luid_<npu>*)\Shared Usage`, ~26 µs; GPUs' counters overlap, so none for
GPUs). Both paths allow private data, private mapped pages and unclassified
private RAM to overlap the process's single-user NPU charge. Private RAM
cannot offset GPU allocations. Shared `PageKind::Mapped` pages (data files
and file-less shared memory) can cover the remaining charge for either
device. Unreadable processes contribute no shared mappings to the scan.

With a trace, `Attribution::add_device_allocations` groups shared allocations
by their complete user lists. **GPU & NPU** shows the fair share. **Total**
and the bar include only the estimated share outside the working sets
(`device_unmapped`). **Freed** includes that extra RAM only for allocations
whose last user would exit (`device_freed`). An allocation shared by sibling
processes counts once for their app and zero for either process alone.
An unscanned user also prevents a claim of exclusive use. The worker computes
`device_freed` after receiving the scan, so the field is skipped on the wire.

The trace does not identify which working-set pages back each allocation.
RWPI allows for overlap first with single-user allocations, then those shared
within one app, then across apps, in stable PID order within each group.
Each user's mapped bytes offset its own share first and can cover the other
shares of that allocation as well. Each mapped byte is deducted at most once
per process. Unrelated mappings or private buffers can make the estimate
low. Possible overlap with allocations released on exit (`device_uncertain`)
contributes to the asterisk on Freed.

**Mapped files hold NPU memory.** Until this was found, only file-less shared
memory was taken off, and a model counted twice. `tests/npu_memory.rs` runs a
model (one 128 MiB FP16 matrix multiplication, its result checked) on the NPU
with OpenVINO, as Windows' AI features do, in helpers that read the weights
through a mapping (OpenVINO's default), release the model once compiled, or
read it into memory (`ENABLE_MMAP` off). The Intel NPU driver (32.0.100.5540)
caches the compiled model in a file
(`%LOCALAPPDATA%\Intel\NPU\…`, 128.6 MiB), maps it into the process and runs
the NPU from those pages: the NPU's 147 MiB for the process was 128.6 MiB of
that file and 18.6 MiB of file-less shared memory. Before the fix each helper
showed 3× the model over an idle one (model file, cache file, and the cache
file again as NPU memory: "freed" 390 MiB) where closing it gave back
274–314 MiB; with it 2×, and RWPI's figure was at most what closing gave back,
within the reading's noise (unelevated: 262–272 MiB said, 238–443 MiB given
back; elevated, through the service: 289 MiB said, 280–294 MiB given back). Closing gives back more than said, also an
idle helper (40–90 MiB more): memory in no working set (the process's kernel
memory, the driver's for its context) and what other programs did meanwhile,
so the test checks only that RWPI never says more. The earlier
measurement of `WorkloadsSessionHost` (Windows' AI features, OpenVINO blobs
mapped: 1.8 GB of NPU memory against 18.5 MB of file-less shared memory,
"freed if closed" 1.4 → 3.2 GB) counted its compiled models twice the same way.
In a later scan of eight processes, the trace and the NPU counters both gave
2,317.8 MiB and only 46.4 MiB was added beyond their working sets. When
their mapped pages fell by 128 MiB, the extra amount rose to 174.4 MiB.
The processes were left running, so this checks the accounting only.

**Private buffers can also hold a compiled model.** With OpenVINO 2026.5.1
on Intel AI Boost, the 128 MiB model loaded without memory mapping showed
143 MiB private and 147 MiB of NPU memory, with no mapped driver cache.
Deducting shared mappings alone gave 272 MiB freed unelevated, while
closing the helper returned about 161 MiB. Accounting for private overlap
gave 143 MiB. The test checks the actual inference result and compares
the estimate to the system-wide RAM drop with a 40 MiB noise allowance.

The [NPU test](README.md#test-npu-memory) checks hardware first and skips
only when no NPU is detected. If no local runtime is available,
`tests/openvino.ps1` caches a pinned OpenVINO wheel, verifies its SHA-256
and extracts the native DLLs to the temporary helper directory. Only the
helpers load them. Each compiles explicitly for `NPU`, so an unusable plugin
or driver fails the test. The runner removes the helpers and extracted
DLLs on exit and cleans up identified driver cache files for its models.

GPU memory is not added the same way: PDH's per-process figures for a GPU count
shared surfaces (window contents) in every process that opened them, so they do
not add up (measured: 6.5 GB over processes, DWM 3.4 GB and Firefox 2.6 GB,
against 715 MB the GPU held in RAM); Applications › GPU shows them, labelled as
overlapping. For the NPU they add up exactly
(`graphics::imp::tests::npu_memory_per_process_adds_up_to_the_npus`).

### Bluetooth data sources

The Bluetooth view (single page, toolbar tab "Bluetooth") needs no elevation.
It, the tab and Settings › Refresh › Update speed (per view) exist only on a
machine with a Bluetooth radio (listed once at startup, `bluetooth::radios`).

| Data | Source |
|------|--------|
| Radios: address, manufacturer (Bluetooth SIG company identifier), firmware (LMP subversion) | `BluetoothFindFirstRadio`, `BluetoothGetRadioInfo` (~0.4 ms, once) |
| Radios' Bluetooth version | `IOCTL_BTH_GET_LOCAL_INFO` on the radio handle: `BTH_LOCAL_RADIO_INFO`, whose `BTH_RADIO_INFO` is packed at offset 279 (measured: the call returns 292 bytes); LMP version 13 = Bluetooth 5.4 (`bluetooth::bluetooth_version`) |
| A connected device's Bluetooth version and chip maker | `IOCTL_BTH_GET_RADIO_INFO` with its address: the `BTH_RADIO_INFO` (13 bytes, packed: features, manufacturer, LMP subversion, LMP version) it sent in the LMP version exchange when it connected; asked again whenever the set of connected devices changes. Not connected: error 1167 |
| Traffic per connected device: bytes read and written per second over Classic ACL (data, A2DP audio), LE ACL and SCO (voice) | PDH `\Bluetooth Device(*)\Classic ACL bytes read/sec` … `SCO bytes written/sec`; instances are named "<name> (<address in hex>)"; every paired device is listed, connected or not |
| Which devices are connected, over Classic and over LE | configuration manager: present device nodes of the `BTHENUM` and `BTHLE` enumerators named `Dev_<address>` (`CM_Get_Device_ID_ListW`), and each one's "connected" property `{83DA6326-97A6-4088-9453-A1923F573B29}, 15` (`CM_Get_DevNode_PropertyW`; undocumented, not in the `windows` crate), ~1.8 ms. Read again only when the radios' Classic or LE connection counts no longer match them, and at least every minute while devices are connected (one device replaced by another between two readings leaves the counts unchanged); not at all while the radios have no connection |
| A device's LE connection | PDH `\Bluetooth Device(*)\LE Connection Interval`, `LE Peripheral Latency`, `LE Connection Supervision Timeout`, `LE Subrate Factor`, `Established LE CIS Count` (LE Audio streams); interval and timeout are in link-layer units, 1.25 ms and 10 ms (`LeConnection::from_raw`) |
| Traffic per radio, connections (Classic, LE, SCO, LE Audio streams, A2DP offload), scan duty cycles (page, inquiry, LE 1M and Coded PHY) | PDH `\Bluetooth Radio(*)\…` |
| What a Classic device is (headphones, keyboard, phone), paired | `BluetoothFindFirstDevice` without an inquiry (the system's list, no radio time): Class of Device (`bluetooth::device_kind`); listed again whenever the set of connected devices changes. LE-only devices are not in it |

A dual-mode device (the LE Audio headphones here) has two `Bluetooth Device`
instances of one name, which are added up (link parameters: the higher). Rates
are computed between readings as for the other charts: over a fresh 200 ms
span the first time or after more than 30 s. The total is the radios' traffic.
Measured with headphones streaming A2DP audio: ~33 KB/s (~270 Kbps) written over
Classic ACL, the same in the device's and the radio's counters
(`bluetooth::imp::tests::reads_radios_and_connected_devices` requires the
devices to add up to the radios).

**Connected devices only.** PDH keeps a `Bluetooth Device` instance for every
paired device, connected or not, with the parameters of its last LE connection
(a paired keyboard that was not connected still showed interval 22.5 ms, latency
20, timeout 2.1 s). The view lists only devices whose Classic or LE device node
is connected, and gives LE parameters (and LE Audio streams) only to devices
connected over LE (`bluetooth::connected_links`): the headphones here were
connected over Classic only, their LE node not. Measured, the device nodes'
property agrees with the radio's own counts (1 Classic, 0 LE connections), which
the live test requires. Should the device nodes be unreadable, traffic tells a
Classic connection and the reported parameters an LE one.

Windows counts nothing per process: audio reaches a device through the audio
engine (`audiodg.exe`), whichever application plays it, and input comes from it
through drivers, so there is no Applications page for Bluetooth.

The page has four boxes, as the Network view: **Traffic** (received and sent
stacked, in bits per second, on the network charts' scale, `network::chart_scale`),
**Devices** (a tile per connected device with its own chart, tagged with how it
is connected, "Classic", "LE" or "Classic + LE", and what it is), **Device
details** (Bluetooth version, chip maker, address, traffic per kind of link it
uses, LE connection parameters, LE Audio streams) and **Radio** (manufacturer,
Bluetooth version, address, firmware, connections, A2DP offload, scan duty
cycles). The history is kept as for the other views
(`BluetoothHistory`).

**Bluetooth version.** A connection does not negotiate one version: each side
tells the other its LMP version when they connect, and they can use only
features both support. The device details show the lower of the device's and
the radio's (`bluetooth::connection_version`), with both when they differ
("5.0 (device 5.0, radio 5.4)"). Measured: the headphones (Qualcomm) and the
Intel radio both reported 5.4 over a Classic connection.

Cost, release build: opening the PDH query ~0.56 s, once, on the worker; a
reading (2 paired devices, 1 radio) was ~2.2 ms of CPU with the device nodes
read every time, of which the device nodes ~1.8 ms. Now, with no device
connected, the median was 0.21 ms for the radio counters alone. With devices
connected, RWPI reads the device nodes only when connections change.
A measurement (each source read ~120 times a second
in blocks, against idle blocks) found no work in other processes or the kernel
caused by the readings, at a resolution of ~0.05 ms per reading.

### Power data sources

The Power view (single page, toolbar tab "Power") needs no elevation. It, the
tab and Settings › Refresh › Update speed (per view) exist only on a machine with
energy meters (an energy meter device interface, `GUID_DEVICE_ENERGY_METER`,
listed at startup without opening PDH) or a battery.
If PDH returns `PDH_NO_DATA` for the optional meters and thermal zones,
the collector still reads battery status independently.

| Data | Source |
|------|--------|
| Rails (RAPL): package, cores (PP0), graphics (PP1), memory (DRAM), platform (Psys) where reported | PDH `\Energy Meter(*)\Energy` (running total in picowatt-hours) and `\Energy Meter(*)\Time` (the meter's clock, milliseconds), read raw; power is the energy difference over the meter's time, which is what PDH's own `Power` counter (mW) shows (`power::watts_between`). `_Total` adds the package and its parts up, so it is left out. The rail kind comes from the name's last part (`RailKind::of`). The EMI devices behind the counters (`IOCTL_EMI_*`) refuse unelevated opens |
| Battery: name, maker, chemistry, design and full-charge capacity, cycles | `IOCTL_BATTERY_QUERY_TAG`, `IOCTL_BATTERY_QUERY_INFORMATION` on each `GUID_DEVICE_BATTERY` interface, once (~0.5 ms with one battery); a battery swapped later (new tag) is described again |
| Battery: charge left, rate (mW, negative discharging), voltage, power state | `IOCTL_BATTERY_QUERY_STATUS` every reading (~0.35 ms) |
| Thermal zones: temperature, passive limit, throttle reasons | PDH `\Thermal Zone Information(*)\High Precision Temperature` (tenths of a kelvin), `% Passive Limit`, `Throttle Reasons` |

Not used: `\Power Meter(*)\Power`. On the development machine its one meter
is the battery's discharge rate (9,836 mW on battery, as the battery status;
0 on AC), so it would repeat the battery panel.

The **Processor** panel stacks cores, graphics, the rest of the package
(package − cores − graphics, clamped at 0: rails are read a moment apart) and
memory (outside the package); total = package + memory. The scale is 2, 4 or
8 × 10ⁿ watts, at least 4 W (`power::chart_scale`), so the quarter lines are
whole watts. The **Battery** panel (one per battery) has charge, state, rate,
time left or to full at the current rate, voltage, a chart of the discharge and
charge rate, and the description with health (full-charge ÷ design capacity).
On battery, the Battery panel also splits the battery's
draw into **processor & memory** and the **rest of the machine**
(`power::split_battery_draw`, kept with each chart point): the battery's
draw averaged over 2 minutes against the energy meters averaged over 2
minutes 40 s earlier, since the battery reports its rate smoothed and late.
Measured: with the 40 s shift the rest was 7.96 W ± 0.56 W over 2-minute
windows, against ± 1.3 W without it and ± 1.9 W over 30 s windows (a
first-order lag fitted no better than ±2.7 W). The split needs 2 min 40 s of
samples on battery without a gap, and one battery (it is the whole machine's).
The **Thermal zones** panel lists the ACPI zones. The RAPL rails cover the
processor and memory only: measured on battery with the desktop in use, the
battery delivered 9.8–19 W while package and memory took 4–6 W (display,
storage, Wi-Fi and the rest). The history is kept as for the other views
(`PowerHistory`), and the RWPI service's chart history includes it; the
battery split is made again over the merged history (`fill_splits`), so it
starts with the service's points.

**Windows' energy estimate** (elevated, or through the RWPI service): Windows'
Energy Estimation Engine (E3) estimates, about once a minute, each
application's energy by component. A trace session on
`Microsoft-Windows-Energy-Estimation-Engine` (`etw::EnergyEvents`,
`Privileged::energy_events`, `Trace::Energy`) receives it while the Power view
is shown (`AppPart::Energy`, asked every 5 s). The RWPI service keeps its own
subscription to the trace while it samples the charts' history (background
refresh not off; `HistoryKeeper::recorded`), so the session is already
running when a UI starts, and a client joining it gets the latest estimate
at once (`Fan::seed`, `EnergyEvents::latest`); without the service (an
elevated UI alone), the first estimate arrives within about a minute. Each estimate cycle (task QueryStats, Start … Stop) is
one `EnergyCycle`: an `EnergyEstimate` event per application, decoded with TDH
by property name: `AppName` (an image path, a package or service name, or an
energy meter rail `EMI_RAPL_*`), `CpuEnergy`, `GpuEnergy`, `DisplayEnergy`,
`DiskEnergy`, `NetworkEnergy`, `MbbEnergy`, `NpuEnergy`, `LossEnergy`,
`OtherEnergy`, `EmiEnergy` (millijoules: the package rail's record gave 7.77 W
over 42.7 s, as RAPL read) and `TimeInMSec`. Task UnknownEnergy reports what
E3 could not attribute (`TotalDuration` in 100 ns, `UnknownEnergy` in
1/`ScaleFactor` mJ: ~7.6 W over 191 s on battery, the gap measured above).
E3's CPU and GPU are RAPL's PP0 and PP1 shared out by processor time; display
(from brightness, charged to the application in front), network and disk are
models. The panel shows the components, the unattributed power and the
applications using the most; unelevated it says what it needs.

**Power per application** (Applications › Summary's Power column, elevated or
through the service): E3 names applications, not processes, so
`model::app_energy::split_energy` matches each record to the processes it
names, on the Applications worker (which has their image paths, services and
command lines): an image path (E3's NT path converted to the drive's,
`identity::nt_to_dos_paths`); a service host's `[group] [service]` by the
service it runs, else by `-k <group>` on its command line; a package's full
name by the package's folder in the image path (`WindowsApps\<full name>`, or
`SystemApps\<name>_<publisher ID>`); `System`, `Registry` and `MemCompression`
by kernel process name. A record naming several processes (several
`firefox.exe`, or `msedgewebview2.exe` in several applications) is shared by
their processor time in the latest CPU sample, evenly without any. Records of
one name add up (E3 sometimes gives two). Shared out again with each new
estimate and each CPU sample while Summary shows it (`AppPart::Energy` at the
Applications refresh, `AppsEnergy`). "–": the estimate names none of the
application's processes (started since, or too little to list). Measured on
the development machine: 213 applications got a figure; of 11.8 W estimated,
3.8 W matched no running process: interrupts (0.9 W, no process's) and
programs that had exited (compilers of a build, 2.4 W). Tested:
`app_energy::tests` (every kind of name, sharing by processor time,
components kept per process).

**Applications › Power** (`views/applications/energy.rs`) on Last refresh lists the
applications of the CPU sample with the latest estimate's power by component:
CPU, GPU, display, disk, network, NPU (only with an NPU) and other (mobile
broadband, losses, other), a bar of them, and in the detail panel the share
of the whole estimate and the processes. A record shared between processes
is shared component by component, by processor time as above. It demands the
CPU sample and `AppPart::Energy` at the Applications refresh, elevated (or
through the service) only; unelevated the page says what it needs, with the
restart link. Seen on the development machine: the editor in front carried the
display (~0.7–0.8 W); right after a build, most of the estimate (6–8 W of
9–11 W) was `rustc.exe`, which had exited, so it is in the footer's "of no
running process". Tests include `energy::tests` and
`applications::tests::power_requests_only_the_selected_energy_readings`.

**Power since Clear** uses `AppPart::PowerPeriod` to request E3 and the
period's CPU process list, including exits, without requesting the other
pages' disk and network traces. Each UI accumulates every cycle it receives
from the shared energy collector, including batches on a manual refresh.
Changing the Period choice keeps these totals. A CPU refresh may change the
latest estimate's split among processes but cannot redistribute past Wh.

Protocol 17 carries the ETW completion timestamp of each `EnergyCycle` in
FILETIME units, including the service's most recent cycle on reconnect.
`EnergyPeriod` clips each interval to the time after Clear or the last
accepted end, whichever is later. It multiplies each component's watts by
the covered hours, assuming constant power within a partial cycle. This
ignores replays, overlap and gaps. A process created after an estimate
cannot receive a share. The footer shows actual coverage and unmatched
energy. The elevated `power_period_counts_windows_energy_and_clears`
test checks the sum against a real Windows estimate and resets the period.

Rates are computed between readings as for the other charts: over a fresh
200 ms span the first time or after more than 30 s.

Cost, release build (one battery, one thermal zone,
four rails):

| What | When | Cost |
|---|---|---|
| Listing the energy meters / describing the batteries | once, UI thread, startup | 0.08 ms / 0.18 ms |
| Opening the collector (PDH query, battery device) | once, on the worker | 0.41–0.52 s |
| First reading (waits out the 200 ms rate span) | once | ~202 ms |
| A reading (`PowerCollector::usage`) | every second, always | median 0.9–1.3 ms; max 53 ms (the battery) |
| – rails: PDH collect + 2 raw arrays | | median 0.36 ms, max 1.3 ms |
| – thermal zones: PDH collect + 3 formatted arrays | | median 0.29 ms, max 0.75 ms |
| – battery status (`IOCTL_BATTERY_QUERY_STATUS`) | | median 0.06 ms; now and then ~19 ms (the embedded controller) |
| E3: starting / stopping the trace (through the service) | showing / hiding the Power view | 1.3 ms each |
| E3: taking the estimates (`energy_events`, flush and a pipe round trip) | every 5 s while shown | median 0.20 ms, max 0.52 ms |
| E3: the trace in the service (TDH decoding ~180–210 records a minute) | always, while the service samples the charts | ~0.1 ms of CPU per second (its threads' cycles, in a process holding only the trace: ~3 ms per estimate, once a minute; the whole service's CPU over 2–3 minute windows, +0.7 ms/s, was within their noise) |

E3 made an estimate exactly every 60 s (180–212 records each), so asking every
5 s finds a new one within 5 s of it. Measured on AC, desktop in use; the
service kept chart history throughout (2.86 ms/s without a client). Tested:
`energy::imp::tests::reads_rails_batteries_and_zones` (live) and the model's
unit tests (`power::tests`).

#### Power measurements on the development laptop

A standalone probe queried `NtQueryInformationProcess` with
`ProcessEnergyValues` (76) and `PROCESS_QUERY_LIMITED_INFORMATION`. It could
read 186 of 394 processes without elevation. Windows returned 432 bytes,
compared with the 272-byte `PROCESS_ENERGY_VALUES` layout in phnt. The sum
of `Cycles[4][2]` tracked busy thread cycles. Pinning threads associated
the second index with core class (0 for E-cores, 1 for P-cores). The first
index varied with load and EcoQoS. Writing and flushing 3.5 GB added 2.2 M
to `DiskEnergy` and about 2.8 G to `AttributedCycles`. The units of
`DiskEnergy` and `NetworkTailEnergy` were unclear.

On AC, idle package power was 11–14 W and core power (PP0) was 6–9 W.
One busy P-core thread added about 2.5 W to PP0. The change for an E-core
thread or EcoQoS was within the background noise. With all eight logical
processors busy, the package drew 22–27 W and PP0 drew 18–23 W. Graphics
(PP1) drew about 0.85 W and DRAM drew 0.19–0.29 W.

On battery, the reported rate matched the change in remaining charge
within 0.7 W and took 36–49 s to reflect 63% of a load step. In one run,
package and memory accounted for 4–7 W of the 12–16 W battery draw. Moving
from 0% to 80% brightness accounted for about 2.6–3 W. The measurements
were noisy, with 100% below 80%. About 5.9 W remained at 0% brightness.
Intel Dynamic Tuning reported a 12–16 W package limit on battery.
The EMI devices refused even elevated opens, so the probe used PDH.
The Intel platform utility could not connect to `ipfsvc` to read platform
power even with the service running and the utility elevated.

### Per-application attribution

`WorkingSetCollector` lists every process working set with `QueryWorkingSet`
(resident pages, "shareable" bit, kernel share count). Shareable pages in
`MEM_IMAGE`/`MEM_MAPPED` regions are keyed by mapped file (`GetMappedFileNameW` on the
allocation base) and page offset in the mapping. This counts the same page
once across processes mapping the file from the same offset. The offset is
relative to the view. Different views starting at different file offsets
can therefore conflate distinct pages or count a page more than once.
`rwpi_data::model::attribution::attribute` then charges each sharer 1/N of a page and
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
header sorts by that column (again: reverses the order). Every app expands
with its chevron into one row per process, sorted by the same column;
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
- `crates/rwpi-data/tests/freed_if_closed.rs` checks all of this end to end:
  the test binary copies itself, starts process trees that make known amounts of
  private memory, shared files, a shared PE image and shared sections resident, and
  compares a real scan against idle copies, twice: in a full scan and in the next
  one, which must reuse every helper process (see below). The last helpers' working
  sets can still change after they signal readiness. The test allows up to three
  scan pairs to obtain full reuse, then checks attribution on both scans of that
  pair. Run it unelevated and as administrator.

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
- Summary, Memory and tables that include memory metrics demand
  `AppPart::Memory` while visible, on the schedule from Settings
  (see "Refresh and battery").

#### Memory since Clear

The UI worker updates `provider::apps::MemoryPeriod` from each completed
memory scan after adding device memory. Both period choices use
the same demand and schedule. Clear starts a new period and immediately
scans if Memory is demanded, including on manual refresh. Otherwise the
next demand obtains a fresh baseline. No scans run just to maintain peaks.

The latest scan supplies the rows and process counts. Each application key
retains its own peaks until Clear, including contributions from helpers
that have since exited. Process peaks follow PID and creation time and are
dropped when the process leaves the scan. Freed, Private, Shared, Total,
device RAM and Private commit each keep their own observed maximum.
Shared and Total track fair and full charging separately. The composition
bars and breakdowns use the scan at peak Total for the selected mode.

The grouped and flat totals each track simultaneous sums across a scan.
Summing separate row maxima could overstate RAM use. A filter selecting
several entries has no recorded simultaneous peak, so its RAM totals show
dashes. LLC counts are additive and follow the displayed top-level rows.
The footer reports the period and actual counter coverage.

#### Cache misses on Applications and Processes

Settings › Applications › Table › LLC misses/s is off by default. The visible
table holds an `AppPart::Cache` demand only when the option is enabled,
either LLC misses or estimated memory traffic is selected and the provider
has the required privileges. Changing the demand wakes the worker even on
manual refresh. Hiding both columns or the view releases the subscription.
Background tracing alone never requests it.

The UI or service opens one `LLCMisses` counter through `Trace::Cache`.
Protocol 16 introduced the subscription status and startup diagnostics,
the `CacheMisses` call and reply, and a process rate field on the memory
scan. The service shares the trace through
`Fan` and returns raw counts per client. The worker computes rates over
the elapsed time between readings, skipping intervals shorter than 200 ms.
Queued events can arrive after a refresh. If the earliest observed switch
predates the scanned process, the PID may have been recycled and the rate
is discarded. Missing observations show a dash. Application and filtered
totals sum observed rates once per process, including measured zeros.

The optional `MemoryTraffic` column uses these same samples. The CPU
collector retains `CACHE_RELATIONSHIP.LineSize` from
`GetLogicalProcessorInformationEx`. `CpuInfo::last_level_line_size` selects
the highest data or unified cache for each logical processor. Missing,
invalid or conflicting sizes give a dash. A common line size in bytes
multiplied by misses/s and divided by 1,000,000 gives decimal MB/s.
Since clear applies the same conversion to accumulated misses for MB.
Both columns sort on the unrounded miss count or rate. No extra trace or
service protocol change is needed. See the cache-miss experiment below for
how core type and workload affect the estimate.

Since clear accumulates raw counts before rounding rates. Starting the
cache subscription again on Clear sets a fresh timestamp boundary in
`Fan::begin`. This excludes pre-clear events delivered late while leaving
the recorder and other clients' pending counts intact. Neither changing
Period nor clearing enables a disabled profiler.

Before configuring either the Memory trace or the experiment, RWPI queries
[`TracePmcSessionInformation`](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/ne-evntrace-trace_query_info_class)
for existing ETW counter sessions. Any result or a failed query (including
on older Windows builds without this API) stops setup. RWPI releases only
the session it just started, if any. On a busy result, `TraceUse` retries
on each Memory refresh, checking availability before opening a logger.
Other errors wait until Memory is reopened or the option is re-enabled.
The check cannot reserve priority for a profiler that starts later,
cover every driver, or prevent simultaneous starts.

The Memory warning matches counter logger IDs to session names with
[`QueryAllTracesW`](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-queryalltracesw).
These properties do not identify the process that started an arbitrary
recording. Only a complete `RWPI-Cache-<pid>-<creation time>-<n>` name
provides a candidate. The process link requires the same PID and creation
time in the current scan and a recognized RWPI executable name. It opens
the process details. A missing name or an exited controller leaves the
session listed without a link. The elevated `cache_warning_retries_through_service`
test checks both the warning over the pipe and recovery after release.

The elevated `competing_profilers` test uses two independent ETW system
loggers. On the i5-13600KF, RWPI deferred to a running recorder of either
`LLCMisses` or `InstructionRetired`. With RWPI running first, either single
counter still worked. The same set of six sources (IDs 26, 28, 30, 31, 25,
27) worked before and after RWPI's recording but failed with
`ERROR_BUSY` during it. This is why the column remains opt-in. Reproduce
with no other counter recordings in progress from an administrator shell.

```powershell
cargo test --release -p rwpi-data --lib competing_profilers -- --ignored --nocapture
```

#### Cache-miss experiment

The standalone experiment shares the Memory page's ETW collector
(`collectors/etw/imp/pmc.rs`). Run the baseline first, then the comparison
as administrator with the Memory page closed.

```powershell
cargo run --release -p rwpi-data --example pmc_cache_misses -- --baseline
cargo run --release -p rwpi-data --example pmc_cache_misses
```

The comparison records `LLCMisses` and `CacheMisses` together when available.
Each pinned workload repeats for at least 500 ms to span power meter updates.
The experiment reports consumer thread CPU time separately from the workloads.
That excludes the cost of kernel event production. The ratios compare counts
to lines touched by the program. An independent memory controller reading
would be needed to validate DRAM traffic.
The Windows memory counters report page faults and paging. The memory
controller measures DRAM traffic across the whole system.

The system logger uses `EVENT_TRACE_SYSTEM_LOGGER_MODE` with
`CSWITCH | THREAD`. `TracePmcEventListInfo` selects context switches
(`ThreadGuid`, opcode 36). The experiment looks up profile sources by name
with `TraceQueryInformation(TraceProfileSourceListInfo)` and configures
them with `TracePmcCounterListInfo`. Each switch carries the processor's
counter values in `EVENT_HEADER_EXT_TYPE_PMC_COUNTERS`. The difference
from the previous switch on that processor belongs to the outgoing
thread (`OldThreadId`). A process snapshot seeds the thread map and thread
events update it. Missing or incomplete counter data breaks the chain on
that CPU. Counter resets and mismatches between the previous incoming and
current outgoing thread also discard that interval.

On a Core i5-13600KF (Windows build 26300), a 10.87 s release run recorded
500,111 usable intervals from 500,516 switches, with no resets or reported
event or buffer losses. The two-counter consumer used 4.31 ms of CPU time
per second. The sources gave the same top 15 processes in the same order,
and agreed to three decimals on these misses per line touched.

| Workload | P-core | E-core |
|---|---:|---:|
| Sequential read | 0.959 | 1.015 |
| Sequential stores | 0.887 | 1.039 |
| `memset` | 0.939 | 1.020 |
| Random pointer chase | 1.193 | 1.062 |

Both counters separated the L1 control (under 0.12 million misses/s) from
random accesses (8–11 million/s) and sequential workloads (124–255 million/s).
Normalizing to sequential reads on each core class still gave 1.244 and
1.046 for random accesses. Agreement between counters on one PC does not
establish a reliable ranking by DRAM bandwidth across machines. The DRAM
rail read zero throughout both runs. Intel PCM and AMD hardware were
unavailable. Windows listed neither `MEM_LOAD_RETIRED.L3_MISS` nor
`OFFCORE_REQUESTS.DEMAND_RFO`. Windows supports
[custom profile sources](https://learn.microsoft.com/en-us/windows-hardware/test/wpt/recording-pmu-events).
The experiment's `--custom` option compares these two events if registered.
It never changes Windows profile source registrations. A request for
ownership alone cannot establish bytes written to DRAM.

On a Core Ultra 7 268V with virtualization-based security enabled, 94% of
switches carried counters. No counters went backwards and no events were
lost over 10 s. The cache line size was 64 bytes. The table shows misses
per cache line touched for four passes over a 512 MiB buffer and 16 million
random hops over 256 MiB. The L1 control reports raw counts.

| Workload | P-core | E-core |
|---|---|---|
| sequential read | 0.70 | 2.74 |
| sequential stores | 0.95 | 2.47 |
| `memset` (`write_bytes`) | 1.00 | 2.40 |
| random pointer chase | 2.43 | 1.82 |
| 16 KiB L1-resident loop | ~26 k misses (noise) | ~35 k |

The ratio varied with the access pattern and core type. Possible causes
include prefetching, differences in the cache levels counted on E-cores
and the 8 MB memory-side cache on Lunar Lake. The results can overstate
traffic for background work that runs mostly on E-cores. `LLCMisses`
counts a read for ownership on a store miss the same way as a load miss.
Only the memory controller sees a later write to DRAM on eviction.

That earlier experiment recorded about 18,000 context switches per second
with four counters per event. Hardware counters are a shared resource,
so this can conflict with VTune, WPR and some security software. Interrupts
and DPCs count towards the thread they interrupt.

### Scan performance

Measured unelevated on a desktop (~420 processes, ~165 readable, 2 M shared
pages), release build: a full scan took ~3.4 s before these measures, a scan now
takes ~0.5 s the first time and ~0.25 s afterwards (figures below),
`attribute()` ~45 ms (was ~550 ms). Without them the time went to region queries (`VirtualQueryEx`,
~125 k calls, 0.8 s), `QueryWorkingSet` (0.5 s), reading shared-memory contents
(1 s), mapped-file names (0.2 s) and hashing in `attribute()`. None of the
measures changes a result:

- **Skipping unchanged processes.** A process whose instance, page-fault count,
  working-set size and processor cycles are unchanged in the process list
  (`Cached::unchanged`) is not read at all: a page enters a working set only
  through a fault, leaves it only by shrinking it, and changing a page's
  protection (which classification uses) takes the process's own threads
  running. Only exact share counts (elevated) can change without it (another
  process maps or drops a page it shares); they are read with
  `QueryWorkingSetEx` for its shared pages without a file alone. About half the
  readable processes are skipped 5 s apart (~80 of ~165 unelevated). Without
  the cycles condition ~125 would be (~8 % less CPU), but a running process
  can change protection without a fault, so it stays.
- **Reuse.** The other processes' entries are read, and their classification
  (regions, mapped files, view sizes) is reused when the process is the same
  instance, its page-fault count is unchanged and its entries (address,
  protection, shared bit; not the share count) hash the same. Share counts
  come from the fresh entries. About 70–85 % of readable processes are skipped
  or reused. The one case either misses is a mapped file renamed while mapped
  (updaters rename in-use DLLs): a reused process keeps the old name. It lasts
  only while that process stays completely idle, since any page fault
  reclassifies it; the "Recheck all" setting (never by default, every 10 min or
  every minute) bounds it with full scans
  (`WorkingSetCollector::set_recheck_interval`). The file-path table persists
  across scans for reuse and is reset when mostly unused.
- **One query per allocation.** Classification needs each page's allocation
  (base, type, file, size), not its region: `QueryVirtualMemoryInformation`
  (`MemoryRegionInfo`) answers for a whole allocation in one call, where
  `VirtualQueryEx` answered per run of one protection (an image has several)
  and the size of a view took a walk over its regions. Falls back to
  `VirtualQueryEx` where the call fails (before Windows 10 1803).
- **Attribution.** Sharers of file pages are counted in an array per file
  (files' pages are numbered densely from the mapping's start; sparse files
  stay in a map, so the array is never larger than the pages scanned), and an
  application's share of each module is summed per run of one file's pages
  rather than per page: `attribute()` ~95 → ~45 ms. Checked against the
  previous implementation on live scans (identical output) before it was
  replaced.
- **Threads.** Processes are scanned, and contents read, on half the logical
  processors (at most 4).
- **Hashing.** `rwpi_data::model::hash::FastMap` (FxHash) replaces SipHash for the page
  maps; page numbers from the kernel cannot be used for hash flooding.

Measured with these (release, unelevated, ~385 processes, scans 5 s apart):
a repeat scan 238–266 ms and 641–781 ms of CPU (before them 350–386 ms and
0.98–1.16 s), a first scan ~1.34 s of CPU (was ~1.8 s). What is left per
repeat scan: contents of ~50 k pages (~210 ms of thread time; ~11 k
`ReadProcessMemory` calls, most of one page, at ~19 µs a call against
~0.9 µs a page in long runs), `QueryWorkingSet` of the processes that changed
(~200 ms), their classification, `attribute()` (~45 ms).

Tried and dropped: reusing the contents' hashes of a group of pages that
could match (one view size, page offset and share count) when its every page
was in a skipped or reused process. A shared page can be written without a
fault, by a running thread of a reused process, by a protected process the
scan cannot read, or by the kernel, so the reused hashes could tell sections
apart differently than their contents did. The elevated verification found it
(1 group in ~27,000 reused pages); limited to skipped processes it still did
in 1 of 4 runs, while reusing 1.7 k of ~455 k pages read (0.4 %). Contents
are read afresh every scan (`hash_contents`). Not reading the Control Flow Guard bitmap's views (a
third of the pages read, 2 TB views): its pages are shared per set of images
at an address, not one section for all, and a test found two processes'
views of one page differ. Merging reads across gaps of resident pages: the
gaps are almost never resident shared pages (10,998 → 10,997 calls).

Tests: `working_set::tests::reused_classification_equals_a_fresh_one` classifies
every skipped and reused process afresh as well on the live system and requires
identical results (a skipped process that changed after the process list is
not counted); `allocation_queries_match_region_queries` compares the
allocation query with region queries for every resident page of every readable
process (0 of ~31 k allocations differ); the end-to-end test repeats all its
checks on a reusing scan.

**Reuse against the time since the last scan** (`examples/scan_warmth.rs`,
release, unelevated, throttling off as in the service, ~385 processes): cold
773 ms (1.77 s CPU); after 5 s 350 ms (1.0 s); after 60 s 402 ms (1.25 s);
after 5 min 500 ms (1.5 s); after 10 min 552 ms (1.67 s). The service keeps
its scanner for 5 minutes after the last client that scanned left, so RWPI
opened again within them scans warm (0.27–0.42 s sooner), then frees it (a
UI started later scans cold, 0.2–0.3 s more than it would have), and scanning in the
background to keep it warm is not done: a scan every 10 minutes would cost ~2.8 ms of CPU per second of the
service's 5 ms/s budget to save ~0.2 s at an app start.

Two optional parts of a scan can be turned off in Settings (`ScanDetail`); neither
changes private, total or "freed if closed" figures. Measured with scans 5 s
apart: 536 ms per refresh with both, 263 ms without content matching, 244 ms
without both (the breakdown saves more when fewer processes are reused, i.e. at
longer intervals):

- **Match contents: on / off** (was "Match shared memory: size and contents /
  size only"). Contents of shared memory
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
give the sizes. By default the Name column takes the width the other columns
leave. A narrower table scrolls horizontally under the frozen columns.

The Applications table is gpui-component's `DataTable`, a `uniform_list` inside:
ordinary draws only build and lay out visible rows, which matters because every hover
change redraws the window. Moving the mouse over the table for 5 s cost ~500 ms
of CPU with all ~215 rows built and ~70 ms afterwards. GPUI itself wakes the main
thread on every vsync even when idle (~19 ms of CPU per second at this revision).

### Refresh and battery

Memory use changes slowly and every scan costs CPU time, so the Applications view
refreshes rarely and lets the user choose (Settings, `settings.rs`):

- **Refresh every** 5 s / 15 s (default) / 1 min / manual. One refresh serves all
  Applications pages: one worker (`rwpi_data::provider::apps`) takes the CPU sample and then
  the memory scan in one pass. The shown page demands only the parts it needs
  (`needs`: Summary both, CPU the CPU sample or the period, Memory the scan), so
  RAM and CPU describe the same moment and CPU is the average since the refresh
  before. Showing a page (or switching between Summary, CPU and Memory) refreshes
  only the parts it needs that are missing or older than the refresh interval (on
  manual, only missing ones); a part refreshed alone joins the others' pass at
  the next refresh. Nothing is sampled while the
  view is hidden. A refresh icon button ("Refresh now") refreshes the page's parts
  on demand; the view shows when its data is from (wall-clock time, so no timer
  re-renders it).
- **On battery**: same as plugged in, or manual only (default). The power source
  (`rwpi_data::collectors::power`, `GetSystemPowerStatus`) is checked every 30 s.
- **Recheck all**, **Match contents** and **Content breakdown** (Settings ›
  Applications › Memory scan): see "Scan
  performance".

Provider workers (`rwpi-data/src/provider/worker.rs`) sleep on a condition variable until a
sample is due or a demand changes (schedule, refresh request), so an undemanded or
manual source does not wake its worker at all; the interval runs from the start of
a sample. A source is sampled as soon as it is demanded and has no data, even when
manual, so a view is never empty. The System view takes full snapshots only while
visible and the RAM Usage chart's counters always (see "Battery and CPU use"), at
the update speed set in Settings (as Task Manager: high 0.5 s, normal 1 s by
default, low 4 s). The UI wakes only when a reading arrives.

Measured with the provider (release build, 8 logical processors, 20 s per screen):
on the System view each second has one memory pass (snapshot and usage) and one
CPU pass (loads); on the CPU view one CPU pass (sample and loads); on Summary the
first scan runs alone after the startup CPU reading and is merged with the CPU
sample from the next refresh on. CPU use of the app: System ~14 ms/s, CPU ~9 ms/s,
Overview ~12 ms/s, Applications › CPU ~17 ms/s.

### Process and application history

The foreground recorder in `provider/process_history.rs` samples the full
process list every second while the UI runs, independent of the table and
panel. Settings › Applications › History selects the retained and displayed
window (`applications_history`, default `15min`, also `5min`, `30min` or
`60min`). Opening a panel queries the local buffer, then asynchronously
prepends older service readings. An open panel updates only the tail from
the earliest corrected interval. Gaps break the respective graph.
Hovering a chart marks the nearest sample in the plotted run and shows
its local time and values. The marker and the plot use the same time
scale as the panel resizes. The heading tooltip explains estimated CPU
and missed memory peaks.

Both recorders use `ProcessHistoryCollector`, `ProcessMap` and `ExitTracker`.
A process is a PID and creation time. Applications get a new run number
when no live member of the same group survives. The current key and member
maps are kept once per recorder. Each 48-byte row carries a run number,
process identity, interval CPU and physical disk bytes and sampled private
commit. Queries sum the selected run at each point, including its former
members. Process queries use only the selected instance. An application
query to the service requires the desktop key and a surviving instance to
agree with its current grouping. Session 0 lacks desktop window visibility,
so these groupings can still differ.

Rates require consecutive readings no more than 1.5 sampling intervals
apart. New workers contribute from zero. Exits add only the uncounted
remainder, using handle counters first. ETW stop events can supply cycles
converted to CPU time using the running processes' ratio. An unavailable
CPU counter breaks the CPU rate. Late events correct the interval containing the exit without
changing sampled private bytes. Exit events that Windows never delivers
and workers missed between polls without a trace can still go uncounted.

Physical disk and network history share the privileged host's traces with
the Applications pages. Each subscriber drains its own batch and
divides by its own elapsed time. A new subscription, a source change or an
unavailable trace leaves a gap. A measured idle interval shows zero. The
foreground recorder follows the Count setting, including a visible history
panel as demand. The optional service recorder subscribes while recording.
Cached file transfers and pipes stay in the File I/O columns of Applications › Disk.
Both traces identify PIDs, so reuse within a batch can be ambiguous. Live
instances take precedence. Up to five recent disk batches retain unmatched
bytes for late exits. The network chart excludes loopback and stores only
PIDs with external traffic, without enumerating sockets. Resolving these
PIDs against the corrected rows includes a delayed exit once.

Each recorder reads the Applications GPU and NPU PDH counters on its own
schedule. It keeps only nonzero engine times and memory values alongside
the base rows. The retention limit includes these arrays. An available
counter with no activity gives zero. Unavailable counters give a gap.
For GPU use, sum running time by engine across a run before choosing its
busiest engine. For NPU use, divide summed time by the combined engine
capacity. A process exiting between samples can lose its last device work.
GPU memory is the sum of the Windows dedicated and shared process counters
in two separate series. The heading tooltip explains that surfaces shared
between processes count in each. Neither recorder requests allocation traces.

Service protocol 21 adds network rates, GPU and NPU utilization, and GPU
memory to history queries. Version 20 introduced physical disk rates.
Settings › Refresh › While RWPI is
closed › Process history is off by default. The separate worker records
at 1 s on AC and 5 s on battery by default. Both allow 1, 5 or 15 s, with
Off on battery pausing the worker and releasing its handles and trace.
The registry stores `ProcessHistorySeconds` (0 when off), the remembered
`ProcessHistoryWindow` (300, 900, 1800 or 3600 seconds), `ProcessIntervalSeconds`
and `ProcessIntervalSecondsOnBattery`. Disabling recording drops its buffer
independently of regular charts. Each recorder caps frames at 128 MiB and
evicts whole old frames first. Data stays in RAM.

**Release measurements** for the original file-counter recorder on Windows x64 with 20 logical processors and
339 processes initially. Reproduce with
`cargo run --release -p rwpi-data --example process_history_cost`.
The benchmark fills one hour's worth of storage back to back, using
`GetProcessTimes` for kernel plus user CPU time. Private growth includes
heap overhead after warmup. The last column projects the CPU time per
pass in that block over the interval as a fraction of machine capacity.
These local measurements exclude UI rendering, IPC and privileged tracing.

| Interval | Samples | Per steady process | All frames | Private growth | CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| 15 s | 240 | 11.25 KiB | 3.75 MiB | 5.90 MiB | 0.0017% |
| 5 s | 720 | 33.75 KiB | 11.26 MiB | 14.31 MiB | 0.0050% |
| 1 s | 3,600 | 168.75 KiB | 56.24 MiB | 63.95 MiB | 0.0245% |

The first reading took 31.25 ms of CPU and 30.31 ms wall time. Steady
collection took about 4.9 ms of CPU per pass. At the 15-minute defaults,
900 samples (AC) grew private usage by 17.57 MiB and 180 samples (battery)
by 4.71 MiB. A full application query took 3.50 ms wall time at 3,600 samples.
Append `-- --service` to compare four 30-second blocks with the actual
`HistoryKeeper` in the benchmark process. The [application history
experiment](docs/application-history.md) compares storage strategies and
checks attribution against Windows job counters during real builds.

With a disk trace already running, 1,200 accelerated release samples per
mode took 4.77 ms combined client and service CPU per sample with disk
disabled and 4.78 ms enabled. The row stays at 48 bytes. Each frame now
also holds one disk interval. See [physical disk history](docs/application-history.md#physical-disk-history)
for the separate cost of starting a trace and the comparison method.

**Protocol 21 measurements.** The same release benchmark with 342 processes
initially, an RTX 4080 and no NPU retained 14.95 MiB at 900 frames and
59.80 MiB at 3,600 frames. Private growth after the initial reading was
19.58 and 78.08 MiB respectively. Of the hour's data, 3.43 MiB was frame
metadata and sparse activity beyond the 48-byte rows. The last block used
5.55 ms CPU per sample. Querying one application took 1.31 ms for 900
points and 5.57 ms for 3,600. These were accelerated local readings without
privileged disk or network events. The number of active PIDs and engines
affects storage.

The GPU helper test also reads process history for a private buffer and
both users of a shared texture. On this machine the same 128 MiB texture
appeared in full for both processes. The busiest helper showed 74.6% in
history and 74.1% in Applications over slightly different intervals.

### Per-application CPU

Applications › CPU and the CPU column of Applications › Summary need no elevation
for the figures; only thread names and start modules do (see below).

| Data | Source |
|------|--------|
| User and kernel time, page faults (hard too), read/write/other I/O operations, handles, threads, per process | `NtQuerySystemInformation(SystemProcessInformation)`, fields past the ones the memory views read |
| User and kernel time, context switches, state and wait reason, priority, start address, per thread | the `SYSTEM_THREAD_INFORMATION` array after each process record (`ProcessLister::entries_with_threads`) |
| Processors' idle, kernel, user, DPC and interrupt time | `NtQuerySystemInformation(SystemProcessorPerformanceInformation)`; covers the calling thread's processor group, so with more than 64 logical processors the shares are one group's |
| Thread name | `GetThreadDescription` (`THREAD_QUERY_LIMITED_INFORMATION`) |
| Start module of a user-mode thread | `NtQueryInformationThread(ThreadQuerySetWin32StartAddress)` and `GetMappedFileNameW` |
| Driver of a kernel thread (start address in kernel space) | `NtQuerySystemInformation(SystemModuleInformation)` (class 11); Windows reports kernel addresses only to administrators |

`rwpi_data::model::app_cpu::app_cpu` turns two readings into shares of all logical
processors' time (they add up over processes, as in Task Manager) and per-second
rates, matching processes and threads by ID and creation time; one started in
between counts from its start. Processes are grouped by the process map (see
"Applications, services, Windows, kernel"), as the memory scan is, so application
keys and membership are the same on every page and Summary joins the two by key (RAM of
processes by PID and creation time; "–" for what started after the last memory
scan). Rates are over
the time since the previous sample, however long (one refresh interval, or since
the last manual refresh), or a fresh 200 ms span for the first sample, after a
pause or when the previous one is more recent than that.

Thread names and start modules are read only for the 20 busiest threads of the
application shown in the CPU page's detail panel (`AppCpuCollector::sample`'s
`inspect`, which the view sets; a change samples at once) and cached per thread
instance. Unelevated, threads of other users' processes cannot be opened, and
kernel threads (System) show no driver: Windows reports their start addresses
as 0 to an unelevated process list. Through the service, the service looks
those addresses up in its own process list (`HostClient::start_addresses`):
the UI sends only process and thread IDs, never an address.

The detail panel inspects kernel time: kernel/user split, the activity that makes
the kernel work for the application (context switches, page faults, I/O
operations per second, handles, threads), its processes and busiest threads with
their state. Interrupts and DPCs, charged to no process, are in the summary line.

The CPU sample is taken while Summary or CPU is shown (or CPU use is being added
up, see below), at the Applications refresh (15 s by default; it was 1 s when
these costs were measured, so they are per second at that rate). Cost, release build
(~385 processes, ~6,700 threads): a sample ~8 ms, of which the process list call
~4.5 ms, identity (image paths, services, windows) ~2 ms and grouping and rates
~1.5 ms; the first sample ~0.3 s (the 200 ms span, and file descriptions read once). With
the CPU page shown the app used ~20 ms of CPU per second (Overview ~3–11 ms, its
kernel part noisy); Summary and Memory are dominated by the memory scan (~70–80 ms).
The detail panel's application stays selected once shown: following the busiest
application made every sample re-target the thread descriptions and sample again
at once, a 200 ms loop.

#### Inspect kernel activity

The process detail action starts a worker for 15, 30 or 60 seconds.
`provider::inspection` matches the PID and creation time on each process
list reading. CPU, faults and I/O are differences from the first reading.
Switches and per-thread kernel time accumulate between consecutive readings
by TID and creation time. A thread exiting between readings can lose its
last interval. Process exit ends the report at the last complete reading.
The UI keeps one report and can stop early. To exercise the same worker
from a terminal, run `cargo run -p rwpi-data --example inspect_cpu -- <pid> 15`.

Protocol 26 adds `BeginProfile` and `EndProfile` through `Privileged`.
One admitted client per host can temporarily start a system logger.
The session ends on completion, disconnect, host shutdown or a 65 s
deadline. A separate connection lets ordinary updates continue. Missing
privileges, competing profilers and incompatible services leave the
process counters usable. The service checks the process instance at both
ends and returns only aggregate data, TIDs, driver names and exported
kernel routine names. Addresses and raw events stay inside the collector.

`collectors/etw/imp/profile.rs` enables stack walking only for PerfInfo
sampled profiles. StackWalk payloads with the selected PID and a kernel
leaf contribute one sample each. Consecutive identical names collapse.
The collector keeps at most 2,048 paths with 12 names each and returns
the busiest 128 plus the omitted count. Module ranges come from the
loaded drivers. For ntoskrnl.exe, the local PE export and x64 unwind
tables identify exported function ranges when the image size matches.
Private routines remain at module granularity. Image updates and driver
reloads can affect resolution. The UI groups paths by name heuristics.
Percentages use all recorded kernel stacks, including omissions. They
cannot assign exact CPU durations to calls. A category with at least
five samples and a 10% share can suggest an experiment. The batching
hint uses at least 100 reads or writes per second averaging 1–32,768 bytes.

Thread lifetime, CSwitch and ReadyThread events track migrations, waking
thread IDs and completed blocked and ready intervals. The scheduler's wait
reason often cannot distinguish I/O from synchronization. When the event
header omits the waking TID, the most recent switch on that CPU supplies
the running TID. That context can be incidental, especially for interrupts.
Boundaries and event loss can omit intervals. The module's elevated live
test exercises the logger,
including isolation of two clients. It checks denial when unelevated.

An elevated 15 s check of an FFmpeg decoder found the pipe driver
(`Npfs.SYS`) in 77 of 137 captured kernel stacks, including 71 with
`NtWriteFile`. The process used 156 ms of kernel CPU. Its 7,714 writes
carried 252,383,040 bytes, exactly 14 RGB24 frames of 2782 × 2160 pixels,
or 551 writes per frame. A separate check ran that FFmpeg build on
synthetic RGB24 frames of the same size with a pipe reader. At 60 frames,
all three runs with `-avioflags direct` and all three without it reported
33,061 write operations (the next write could already be in progress).
The flag did not reduce write count in that test. Stack shares alone
cannot predict a throughput improvement from changing the transport.

#### CPU use over a period

The "Period" switch, shared across all Applications pages
(`views/applications/period.rs`: controls and status lines), shows either the
last refresh (rates, threads, sockets) or use since the period started ("Since
clear"; Summary `summary_period.rs`, Network `network_period.rs`, CPU
`period.rs`): when the app started, or when the user last clicked Clear, which
restarts the shared period. Network traffic over the period is described
under "Network data sources". The process list's
counters are running totals, so a period is just the difference between its
first reading and the latest one: no sampling in between. The view takes one CPU
reading when the app starts (whatever is shown) and `AppCpuCollector` keeps it as
the baseline (`reset_period` on Clear); `period()` computes, with `app_cpu`, what
every process used from the baseline to the latest sample, plus the processes that
exited in between, each counted from the baseline (`record_exits`: once, though
`ExitTracker` lists an exit for 10 s). Showing "Since clear" refreshes only when
there is no second reading yet or it is older than the refresh interval; after
Clear, one refresh takes the new baseline and the next the figures.
`rwpi_data::model::cpu_period::CpuPeriod::of` turns the result into processor time and
counts per process instance and per application (user, kernel, estimated time,
context switches, page faults, I/O; processes started and exited during the
period); applications whose processes have all exited stay listed, dimmed. The
table shows averages over the period (share of all logical processors), CPU time
and the counts.

What a period cannot see: processes that started and exited without a sample
in between. Exits are found through the process handles the collector keeps,
also while sampling is paused (`pause` stops only the trace session and has the
next live rates start from a fresh span), so a process that ran at one sample
and exited later is counted. Unelevated, processes that start and exit between
two samples are missed; elevated, only those that do so while the page is
hidden (the table's subscription pauses independently of history).

#### Processes that exit between samples

A process that exits is gone from the next reading, so its processor time since
the previous one would be lost, and one that starts and exits between two
readings would never be seen. Windows does not add a child's time to its parent.
`rwpi-data/src/collectors/exits.rs` (`ExitTracker`) recovers them:

- **Handles (unelevated too).** Every process instance seen is opened once
  (`PROCESS_QUERY_LIMITED_INFORMATION`, checked against its creation time) and
  the handle kept. A process object lives until its last handle closes, and the
  process list does not show exited ones (measured), so a process gone from the
  list is read through its handle: final user/kernel time, I/O, page faults, exit
  time and code. Unelevated only the user's own processes open (179 of 386 on the
  development machine). A handle costs ~16 bytes in our handle table; an exited
  process held open a few KB of kernel memory until the next sample (too small to
  measure against pool noise with 1,000 held).
- **Start/exit events (elevated).** A real-time trace session (`etw.rs`,
  `Microsoft-Windows-Kernel-Process`, keyword `0x10`: process start and stop only)
  is flushed (`EVENT_TRACE_CONTROL_FLUSH`) before each reading, so events arrive
  within milliseconds instead of with the once-a-second buffer flush. A start event
  for a process not in a reading opens it at once; it has often exited already but
  is still readable while its parent holds its handle (exact figures). One that is
  gone by then is known from its exit event. Depending on the event version
  Windows reports cycles, read/write operations and transfers in KiB, hard
  faults and an exit code. Its processor time is estimated by
  converting cycles with the time-per-cycle of the processes in both readings, is
  not split into kernel and user mode (`CpuUse::estimated`, grey in the bars), and
  is charged through the start event's parent to the parent's application.
  Events are decoded with TDH by property name, so every event version reads the
  same. Sessions are named `RWPI-Processes-<pid>-<creation time>-<n>`. At start,
  ordinary collectors clean up sessions of known RWPI providers whose owner
  is confirmed gone. This excludes system loggers and cache profiling sessions,
  even if the controller crashed. An exit event may arrive a sample late. Such a
  process waits up to 3 s for it.
- **What is left.** `SystemCpu::unattributed` is busy time minus interrupts, DPCs
  and every process's share: unelevated mostly processes that started and exited
  unseen, elevated only rounding (times advance in clock ticks). Unelevated, at 1 %
  or more the CPU page says so, with the "Restart as administrator" link.

Exited processes stay listed for 10 s, dimmed, with "exited hh:mm:ss" and exit
code in the tooltip; their time counts only in the interval they ran in. An app
whose processes have all exited is dimmed; more than three exited processes of an
app are summed up in one row (`TableRow::Exited`) in flat mode, with the image
names in its tooltip. Thread detail ends with the process.

While nothing is sampled (the view hidden, or the Memory page shown),
the worker (`pause`) and `rwpi_data::provider::apps::collect` call `AppCpuCollector::pause`, which
stops the trace session. Process handles are kept, so the period still counts
processes that exit meanwhile; the cost is at most one exited process object (a
few KB of kernel memory) per process seen, until the next sample. Tested end to
end, unelevated and elevated (and
`…the_period_counts_a_process_that_exits_while_paused`):
`app_cpu::imp::tests::counts_a_process_that_exits_between_samples_from_its_handle`,
`…counts_processes_that_start_and_exit_between_samples_when_elevated` (a child it
holds: exact; one it lets go: estimated; both in this process's app) and
`etw::imp::tests::reports_a_short_lived_process_start_and_exit`. With handle
tracking the CPU page still costs ~16–23 ms of CPU per second.

Cost of the event pipeline, release build, elevated, one sample per second
(~8 ms) with 0 / 10 / 50 short-lived processes started per second; CPU measured
in thread cycles (thread times advance in 15.6 ms ticks, too coarse):

| | none | 10/s | 50/s |
|---|---|---|---|
| Flush call (CPU) | 40–110 µs | 50–120 µs | 45–135 µs |
| Consumer thread (receive, TDH decode) | 380–410 µs/s | 160–270 µs/s | 500–680 µs/s |
| Event handling in `ExitTracker::update` | 0 | ~12 µs | 40–60 µs |
| Total, share of the sample | ~5–6 % | ~3–5 % | ~6–9 % |

Starting the session takes ~0.9 ms; it adds ~180 KB of private memory, flat
under churn, and 2–3 kernel buffers of 8 KB. The rule for such a pipeline is
that it costs under 10 % of the sample it serves (or under 50 µs), so it stays
on whenever the app runs elevated, without a setting. What dominates: the
explicit flush wakes the consumer thread even for empty buffers (~400 µs);
without flushing, Windows delivers non-empty buffers once a second (consumer
~22 µs/s idle) but events then arrive up to ~1 s late, so fewer short-lived
processes are opened in time (more estimates). Per event, TDH decoding by
property name costs ~6 µs. If the share must shrink: flush only after an
interval with events, and decode the two events from their known layouts.
Unelevated, handle tracking costs 50–210 µs per sample. Exited processes listed
for 10 s add work to every sample (~0.3 ms with ~300 of them at 50/s); much
higher churn would need them summed per application sooner.

### Applications, services, Windows, kernel

`rwpi_data::model::apps::group_processes` groups processes into what a user recognises;
the identity it needs comes from `rwpi-data/src/collectors/identity.rs`, all without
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

#### The process map: one grouping for every page

These rules run in one place: `rwpi_data::model::process_map::ProcessMap`, which the
Applications worker (`rwpi_data::provider::apps`) owns. Every per-application result (CPU
use, the period, the memory scan, network and disk) is grouped through it
(`AppMap::membership`), never by grouping its own process list, so a process is in
the same application on every page.

- **Updated in place, from every reading.** Each reading of the process list is
  complete, so the collector that reads it calls `ProcessMap::update` with it: new
  instances (keyed by PID and creation time, `ProcessId`) are added, known ones get
  their current identity (windows and services change, and with them the group of
  a launched program) and missing ones are marked exited. Processes known only from
  exit tracking are added with `add_exited`. `AppCpuCollector::sample` and
  `WorkingSetCollector::scan` take the map for this.
- **No races.** The map lives on the one worker thread that computes all
  per-application data, and each computation first updates the map from the very
  reading its data comes from and then groups by it. So every process in a result
  is in the map, and nothing reads the map while it changes. Results taken in
  different passes are grouped by the map as it was at their pass; between them a
  process can only move when its identity changed (it opened a window), and the
  next refresh agrees again. Summary joins RAM to CPU rows by process instance.
- **Exited processes stay a while.** An exited process is kept for 10 s
  (`EXITED_RETENTION`), and as long as a running process descends from it, so a
  child keeps its application when its parent exits (grouping its own list, a scan
  after the parent's exit made the child an application of its own). The period's
  exited processes, which may have left the map long ago, are added back before the
  period is grouped.
- The local worker includes `ProcessMap::ancestry` in each reading. It
  maps process instances across exits using the parent's last observation
  or recorded exit time. Discovering an absence later does not establish
  that the parent lived until that reading. The UI receives only the links,
  names and application keys it needs. No extra trace or service request
  is required. History lasts only as long as the worker retains it.
- Cost: one `group_processes` and `process_roles` over the map (live and retained
  processes) per reading, where each result used to group its own list; not timed
  separately. With the map, the app used ~9 ms of CPU per second on Applications ›
  CPU and ~105–115 ms on Summary and Memory (dominated by the scan), no more than
  before.

Tested in `process_map::tests` and, across CPU and memory with a parent exiting in
between, `attribution::tests::cpu_and_memory_agree_on_applications_through_one_map`.

`rwpi_data::model::roles` tags what each process of an app does, from its command line:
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

### The RWPI service (`rwpi-service`)

What needs administrator rights is a handful of Windows calls the
per-application data depends on. The RWPI service, a Windows service running as
LocalSystem, makes them for UIs that run without those rights. Monitoring
needs no UAC prompt once the service is installed. This includes file activity
and mapped file names for all admitted clients. On machines where that is
too broad, leave the service uninstalled and elevate RWPI on demand.
Service configuration changes and End task handle elevation separately.

**What runs where.** The service only wraps those calls; everything computed
from them stays in the UI, which reads all other data itself (cheaper: a
transfer always comes on top of the reading, see the measurements below).

- **`Privileged`** (`collectors/privileged.rs`) is the boundary: open process
  handles and read how processes ended through them (`ExitTracker`); start and
  stop the process, network, cache, disk and file traces and take what they
  counted since the last call; take a GPU allocation snapshot; describe threads (names, start
  modules, drivers); read process accounts and command lines; scan every process's memory and
  attribute it. `Host` implements it in a process; each `HostClient` has its own
  handles and its own share of each trace (`Fan`: a trace session shared by its
  subscribers, each taking what was counted since its own last call), so several
  UIs never take each other's data. A client joining a session others keep
  running counts from then on: network, disk and file events stamped before it
  joined go only to the clients already there (`Counted`, `etw::Split`),
  whenever they arrive, since a flush only asks Windows to hand the buffers
  over (found by `period_counts_traffic_while_paused_only_when_always`
  through the service with a second UI counting always: a UI resuming got
  the traffic of its pause).
- The collectors take a `&mut dyn Privileged` and keep their logic: rates,
  periods ("Since clear"), grouping (`ProcessMap`), which processes to open,
  read and close. Two computations run in the service. The memory scan: the
  raw pages are ~27 MB unelevated here (estimated 60–80 MB elevated) against
  0.36 MB attributed, so the UI sends its process list (`ProcessMap::known`) and
  the service groups exactly as the UI does (`WorkingSetCollector::scan_for`);
  it also needs no window titles, which a service in session 0 cannot see.
  And the kernel's memory (`kernel_memory`), whose answer is small (88 KB)
  and whose driver-file search is worth keeping for every UI (6.4 MB kept,
  ~1.3 s saved per UI start; see "Kernel memory").
- **`Source`** (`service/source.rs`) is the UI's `Privileged`: the installed
  service if it runs, else a `HostClient` in the UI's process. A UI starting
  up starts a stopped service (in the minutes after logon, before Windows'
  delayed start, it is not running yet); nothing else in the UI starts it
  but Settings' Start. If the service goes away, the calls carry on there; after
  Settings or the startup prompt installs, updates, starts or stops it,
  `SourceHandle::reconnect` has the next pass (asked for at once; it settles
  first, `Privileged::settle`, since a pass may make no call: unelevated,
  with no process started or exited, the toolbar kept showing the old place)
  drop any connection it has, which is to the service the installer
  replaced or Stop stopped, and connect again, without starting it (it
  did, and undid Stop at once:
  `source::tests::only_starting_up_may_start_the_service`). A switch changes `Privileged::generation`, and `TraceUse` and
  `ExitTracker` start their traces and open their processes again in the new
  place (processes that exited during the switch are not counted). A call the
  service answers as failed (`CallFailed`) is not a switch. `Origin` tells the
  UI where the calls run.

**Protocol** (`service/protocol.rs`), versioned (`VERSION`, compared in the
handshake), rkyv-encoded and validated on decoding (`bytecheck`). The
handshake is not rkyv but a fixed 8-byte message that never changes: the
client's hello ("RWPI" and its version) and, from a service of another version,
"RWPV" and the service's; builds from before it hang up on it. Either way the
client fails with `OtherVersion`, and at startup the UI asks whether to update
the service (`views/service_update.rs`: Update runs the installer through UAC,
then the data moves to the service; only offered when `rwpi-service.exe` is
next to the UI).

**Build.** A service of the same protocol can still run other code: an
improved collector does nothing until the installed service is updated, and
the protocol version alone did not tell (a faster memory scan went unnoticed
that way). So the service's welcome also carries its `BUILD`: a 64-bit FNV-1a
hash of `rwpi-data`'s and `rwpi-service`'s sources and manifests and the
workspace's `Cargo.toml` and `Cargo.lock`, made by `rwpi-data/build.rs` from
the files' contents and their names relative to the crate (the same in every
checkout; `touch` does not change it). The UI's own code is left out: a change
to it alone needs no new service. A service of another build is used (the
protocol is the same), and the UI says so: the same startup prompt, worded for
it (`OtherBuild::Code`), and a note in Settings › Service (`Origin::Service`'s
`other_build`).

After the hello, the client sends one `Call` at a time over the pipe; the service writes each
`Answer` into the client's shared section and announces it with a short reply
over the pipe (`Answer { len }`, or `Failed`), so a dead peer is noticed at once
and the section needs no signalling of its own. Answers are decoded into the
`model` types. Reading them in place (rkyv's archived types) was left out on
purpose: measured with the installed service, a scan call took ~460 ms, of
which the scan ~390 ms and the attribution ~45 ms, and moving and decoding
its answer ~0.4–1 ms, under 1 % of a refresh, against rewriting the
collectors for the archived types.

**Transport.**

- *Pipe* (`collectors/pipe.rs`): `\\.\pipe\RWPI-service`, message mode,
  overlapped. Local only (`PIPE_REJECT_REMOTE_CLIENTS`, network logons denied).
  Its DACL lets SYSTEM, administrators and the pipe's owner (SYSTEM) do
  anything and interactive users connect, read and write but not create
  instances, and the service always keeps an instance waiting, so no other
  program can serve the name while it runs. A medium integrity label lets
  unelevated UIs write to it. Clients connect at identification level: the
  service can read who they are but not act as them.
- *Shared memory* (`collectors/shm.rs`): one section per client, without a name,
  which only the service writes; the service duplicates a read-only handle into
  the client's process. Nothing else can find it, and the client cannot change
  anything the service reads. It starts at 1 MB and is replaced by a larger one
  when an answer does not fit.

**Security.**

- *Who is served* (`service/server.rs`, `Access`): from each client's token,
  read after its first message (`Connection::identify`): members of
  Administrators only, elevated or not (an unelevated admin's token has the
  group as deny-only): people who could read the same data by running RWPI as
  administrator. Anyone else is refused, whoever installed the service; no
  list of users is kept (earlier builds kept one, `ServiceUsers`, which an
  install removes). The service hands out every process's memory figures,
  other users' included.
- *Command lines* (`server::gets_command_lines`): other users' can hold
  passwords and tokens, and any program an administrator runs, unelevated,
  can connect. The service gives them only to elevated clients (the
  client's token, `ClientIdentity::elevated`), and to the others only when
  Settings › Service › Command lines allows it for any RWPI
  (`HKLM\SOFTWARE\RWPI\CommandLinesUnelevated` = 1, off when absent; only
  administrators can write the key, so the UI sets it with
  `rwpi-service command-lines on|off` through UAC; read at each request).
  An unelevated UI reads its own user's itself, so it loses only the roles
  and tooltips of other users' processes; command lines it got none for are
  asked again when the calls move (`IdentityResolver`, on
  `Privileged::generation`). A memory scan (`WorkingSetCollector::scan_for`)
  returns only command lines supplied by the caller for the same PID and
  creation time. A process first seen during the scan has no command line
  in the reply.
- *Scope*: see the [service access review](docs/service-access.md) for each
  request and its risks. Admitted clients can read `Settings`. Since protocol 24 the server
  requires an elevated client for `SetBackground`. The server checks
  `ClientIdentity::elevated` before changing recording or writing the registry.
  Denial leaves the connection usable and existing history intact.
  No call changes another process and no answer carries memory contents (the scan reads shared pages'
  contents to tell sections apart; only sizes, counts, names and paths leave
  the service) or a kernel address: thread details take process and thread
  IDs only, the service finding the start addresses itself (a client sending
  addresses could have found where every driver is loaded by asking which
  driver each one was in, defeating kernel address randomization), and the
  kernel's memory comes without the drivers' load addresses.
- *Random data*: requests are size-limited and validated; anything malformed
  ends that connection. Fuzzed in tests only (nothing of it is in the
  programs): `protocol::tests::random_and_damaged_requests_never_panic`
  decodes 50,000 random and damaged requests (~19,000 still decode, with
  any values), and `service::tests::damaged_requests_end_only_their_connection`
  sends damaged hellos and requests to a running service, which answers
  those that decode, ends the connections of the others and goes on
  serving. At most 4 client processes (`MAX_CLIENT_PROCESSES`), each with
  at most 4 connections (`MAX_CONNECTIONS_PER_PROCESS` covers Applications,
  process history, kernel memory and a temporary query such as Open files), counted by the
  process Windows reports for the pipe; a memory
  scan at most once a second per connection.
- *Impostors*: while the service is stopped any program could create the pipe
  name, so the UI connects only to the process the service control manager
  reports as the service (`GetNamedPipeServerProcessId`). The console mode
  (development) is used only with `RWPI_SERVICE_CONSOLE` set.
- *The program*: installed to `Program Files\RWPI`, where only administrators
  can change it (from a folder the user can write to, any program of the user's
  could replace it and run as SYSTEM). The folder comes from Windows' known
  folders, not the `ProgramFiles` variable: the installer runs elevated with
  the user's environment.
- *The log*: in `ProgramData\RWPI`, which the installer makes (or replaces,
  with what is in it) owned by Administrators with a protected DACL for SYSTEM
  and administrators only; the service logs only into such a folder
  (`service_control::open_log`, `is_secure`), not following a link in place
  of the log, else not at all. `ProgramData`'s subfolders let users add files,
  and a user could make the folder before RWPI is installed: a link there
  would have had SYSTEM write, or truncate, a file of the user's choosing.
- *The limit*: a program running as the user cannot be told apart from RWPI
  without code signing, and could read what RWPI shows the user.

**Several UIs.** Each client has its own thread, pipe instance, section,
handles and trace shares, and keeps its own "Since clear" period; a UI that
hangs holds up only its own thread, and a new UI can be started next to it.
Killing it closes its connection, and with it its handles and subscriptions.

**Installing** (`collectors/service_control.rs`, Settings › Service). The UI runs
`rwpi-service install` through the UAC prompt (`run_elevated`,
hidden): it stops an installed service, copies `rwpi-service.exe` (from next to
`rwpi.exe`) to `Program Files\RWPI`, creates or updates the service (LocalSystem,
automatic delayed start, restart after a failure), lets interactive users
start and query it (`SERVICE_SDDL`: an unelevated administrator's
Administrators group is deny-only, and starting it gives nobody anything),
makes its data folder and starts it. A user the service refuses (not an
administrator) sees so in Settings › Service (`client::Refused`). The UI passes its
build (`--build`), and a `rwpi-service.exe` of another build refuses
(`EXIT_OTHER_BUILD`; an older one rejects the argument), so rebuilding
`rwpi.exe` alone cannot install a service other than its own. Update is the same;
Remove (`uninstall`, also through UAC) stops and deletes the service, its files,
its data folder and its key. The UI also passes `--return-focus <its PID>`: the elevated
installer takes the foreground (Windows gives it to the program the user
approved), and without a window of its own nothing of RWPI's had it when it
ended, so the window was left behind others. The installer hands the foreground
back (`elevation::hand_foreground_to`) and `run_elevated` brings the UI's window
to the front. Start needs no prompt; Stop does (`rwpi-service stop` through
UAC: only administrators may stop it). The tab shows the state and where
the data comes from, and suggests an update when the service runs but the UI
does not use it (another build: the protocol version differs), or uses one of
another build. The toolbar's
indicator shows the service icon (green) when the data comes from the elevated service.

**Chart history** (Settings › Refresh › While RWPI is closed;
`service/history.rs`). The service samples the regular chart counters
(CPU loads, RAM usage, network, disk, GPU, NPU, Bluetooth and power) from
Windows' start, RWPI open or not, and keeps the last hour (`HistoryKeeper`, a
provider worker), at one of two speeds: plugged in and on battery, each high
(1 s), normal (5 s), low (15 s) or off; normal and low by default
(`Background`). The power source comes from a notification
(`power::PowerSourceWatch`, `PowerSettingRegisterNotification` with
`GUID_ACDC_POWER_SOURCE`), so nothing polls it; off for the current source
stops sampling and keeps the history (its readings age out), off for both
forgets it. Each reading keeps the interval it was taken at, so the charts'
gaps are judged by it. Collectors compute rates over up to 30 s between
readings, so 15 s apart needs no fresh 200 ms span. A UI fetches the history once when it starts
(`installed_chart_history`) and puts it in front of its own points
(`History::merge_older`); it keeps sampling its charts itself (a reading costs
less than a transfer). Readings travel with their age (instants do not cross
processes). The speeds are the service's (`HKLM\SOFTWARE\RWPI\BackgroundSeconds`,
`BackgroundSecondsOnBattery`: the interval in seconds, 0 off; written by the
service). An elevated UI sends changes directly. Otherwise Settings runs
`rwpi-service background` through UAC with the six recording values. The helper
checks elevation and validates the arguments, then sends the request to the
running service after verifying its PID. Settings reads back the current values
even if the user cancels. Measured, release build (60
readings): 2.63 ms of CPU per reading of all
eight charts (CPU 0.32, RAM 0.94, network 0.32, disk 0.41, GPU 0.12, NPU 0.02,
Bluetooth 0.21 with no device connected, power 0.30), so ~0.53 ms/s at normal
speed and ~0.18 ms/s at low; ~1 KB per reading, 3.7 MB per hour of history
at high speed. Every source read ~120 times a second in blocks, against idle
blocks, found no work caused in other processes,
DPCs or interrupts beyond the noise (~0.05 ms per reading); the wall time of
a reading beyond its CPU time is waiting (the battery's embedded controller).
This breaks the rule that nothing is sampled while no view shows it, which is
why the speeds are the user's to choose.

**Running.** `rwpi-service --service` runs under the service control manager
(`run_as_service`); stopping stops every trace session (`Host::shutdown`):
sessions outlive a process that ends without stopping them. It logs to
`ProgramData\RWPI\service.log` (see "Security"). Its token keeps only the privileges it uses
(`SERVICE_CONFIG_REQUIRED_PRIVILEGES_INFO`, set at install: debug, profile
single process for the page database, change notify; Windows removes
LocalSystem's others), which it logs at start. Trace sessions need
membership of Administrators, which the token keeps, and client identity is
read at identification level, which needs no impersonation privilege. Every
privileged path passed through a service restricted so, and its chart
history was sampled. Idle (no client), it waits for a connection
and runs no trace. It opts out of power throttling at start
(`power::run_at_full_speed`): a process without a window gets Eco QoS, and the
first installed service scanned in 1110 ms where the UI, elevated, took 525 ms.
`examples/scan_qos.rs` reproduces it: the same scan took 886–928 ms and 2.4 s
of CPU with Eco QoS against 427–466 ms and 1.2–1.4 s otherwise (efficiency
cores at low clocks). `rwpi-service` alone serves from a console, for
development.

**Measured** (release build, unelevated UI), Applications › Summary refreshing
every 5 s, ~210 applications, 60 s:

| | Service CPU | UI CPU | Memory (private) |
|---|---|---|---|
| UI alone | – | 255–260 ms/s | UI 133 MB |
| UI with the service (console mode) | 271–277 ms/s | 20–25 ms/s | UI 78 MB, service 68–72 MB |
| UI with the installed service (LocalSystem, elevated scans, throttling off) | 218–237 ms/s, 229 on average | 37 ms/s | UI 93–94 MB, service 134–173 MB |

The difference in total is Windows' power throttling of a process without a
window, not the transfer: the earlier helper, measured with throttling turned
off, used as much CPU as the UI alone (244–247 ms/s with the UI's ~27 ms/s),
and its scans took ~313 ms instead of ~370 ms. Throttled work runs on efficiency
cores at lower clocks: more CPU time, probably less energy (not measured).
The installed service was throttled harder (Eco QoS, twice the scan time; see
"Running"), so the service now opts out. With it, the installed service
scans as fast as an elevated process (`privileged::live::measure_scan_times`,
ignored, release, six scans 5 s apart with the UI's settings): 379–423 ms
through the service, 381–514 ms elevated in-process (514 ms the first, cold),
against 1110 ms before it opted out. The service's CPU is read from PDH
(`\Process(rwpi-service)\% Processor Time`): an unelevated process cannot
read a LocalSystem process's times. It reads every process (~340 against
~165 unelevated) and still uses less CPU than the throttled console service.

**Transport and encoding compared** before choosing (release build, unelevated):

Encodings, on five full readings (~210 applications, every part),
`examples/wire_cost.rs`:

| Encoding | Size | Encode | Decode | Total |
|---|---|---|---|---|
| postcard (serde, varint) | 748 KB | 0.68 ms | 1.01 ms | 1.69 ms |
| bincode 2, standard (serde, varint) | 771 KB | 0.56 ms | 1.05 ms | 1.61 ms |
| bincode 2, legacy (serde, fixed-width: what a hand-written memcpy-style layout gives) | 1120 KB | 0.93 ms | 0.95 ms | 1.87 ms |
| MessagePack (rmp-serde) | 824 KB | 0.90 ms | 1.33 ms | 2.23 ms |
| JSON (serde_json) | fails: map keys must be strings (`ProcessId`) | | | |
| rkyv, validated access only (zero-copy) | 1227 KB | 0.92 ms | 0.47 ms | 1.39 ms |
| rkyv, validated access and decode into the `model` types | 1227 KB | 0.91 ms | 1.06 ms | 1.97 ms |

Decoding is dominated by building the owned structures (strings, vectors,
maps), whatever the format; rkyv saves it only when read in place. bincode 3 is
an empty release (the crate is no longer maintained), so 2.0.1 was used.

Transports, two processes, each message acknowledged before the next (8 GB per
case, so CPU times, which Windows counts in 15.6 ms ticks, add up),
`examples/ipc_transport.rs`:

| Transport | 4 KB | 180 KB | 560 KB | 750 KB | Sender / receiver CPU at 750 KB |
|---|---|---|---|---|---|
| Named pipe, message mode, overlapped | 0.019 ms | 0.042 ms | 0.128 ms | 0.170 ms | 0.048 / 0.119 ms |
| Named pipe, receiver synchronous (`std::fs::File`), length prefix | 0.020 ms | 0.046 ms | 0.145 ms | 0.151 ms | 0.064 / 0.085 ms |
| Shared memory section and two events, copied out | 0.007 ms | 0.027 ms | 0.049 ms | 0.060 ms | 0.018 / 0.036 ms |
| TCP over loopback | 0.041 ms | 0.081 ms | 0.314 ms | 0.461 ms | 0.215 / 0.053 ms |

Every source read directly against transferred, `examples/remote_cost.rs`
(direct: the collector call in steady state, 1–2 s apart, median; transfer: from
before encoding until the receiving process has decoded or validated in place
and acknowledged, median of 50; the last column is the service's protocol: rkyv
into the receiver's section, announced over the pipe):

| Source | Direct (Windows API) | Size postcard / rkyv | postcard + pipe | rkyv + shared memory |
|---|---|---|---|---|
| CPU: loads and speeds | 0.21–0.46 ms | 1 / 1 KB | 10–29 µs | 10 µs |
| CPU: full sample | 0.4–1.1 ms | 1 / 1 KB | 10–28 µs | 10 µs |
| RAM: usage counters | 0.2–0.67 ms | 1 / 1 KB | 11–35 µs | 11 µs |
| RAM: snapshot | 4.7–13 ms | 12 / 21 KB | 46–92 µs | 19 µs |
| Network: throughput | 0.15–0.40 ms | 1 / 1 KB | 11–32 µs | 11 µs |
| Network: full sample | 0.05–0.20 ms | 1 / 1 KB | 12–41 µs | 11 µs |
| Disk: activity | 0.19–0.31 ms | 1 / 1 KB | 11–33 µs | 10 µs |
| Disk: full sample | 0.17–0.31 ms | 1 / 1 KB | 13–40 µs | 12 µs |
| GPU: use | 54–75 µs | 1 / 1 KB | 10–31 µs | 10 µs |
| NPU: use | **6–12 µs** | 1 / 1 KB | 10–18 µs | **10 µs** |
| Bluetooth: traffic | 1.0–1.9 ms | 1 / 1 KB | 11–19 µs | 11 µs |
| Apps: CPU sample | 8.7–21.5 ms | 190 / 270 KB | 0.45–0.81 ms | 0.13 ms |
| Apps: period | 1.4–2.8 ms | 210 / 310 KB | 0.51–0.93 ms | 0.14 ms |
| Apps: memory scan + attribution | 397–627 ms | 360 / 649 KB | 1.05–1.8 ms | 0.42 ms |
| Apps: network | 0.41–0.69 ms | 4 / 16 KB | 25–59 µs | 14 µs |
| Apps: GPU | 0.67–1.0 ms | 2 / 9 KB | 19–48 µs | 13 µs |
| Apps: NPU | 0.28–0.43 ms | 1 / 1 KB | 13–42 µs | 12 µs |

Only the NPU's reading (one D3DKMT query) costs about as much as moving it; a
small message costs ~10 µs whatever its size (a round trip over the pipe).

**Tested** (unelevated): `pipe::tests` (two clients, messages larger than the
buffers, client identity), `shm::tests` (read-only sharing, alignment, bounds),
`service::tests` (calls through the service, the scan growing the section, two
clients, a user not admitted and a server that is not the service refused),
`source::tests` (calls carry on in the UI when the service hangs up),
`privileged::tests` (trace shares). Checked by use: installing, updating and
removing from Settings, and the installed LocalSystem service serving an
unelevated UI (pipe, sections, client identity, elevated scans). A UI of a
user who is not an administrator (a temporary local account) was refused
(`server::tests::only_administrators_are_served` keeps it so).

**The elevated paths through the installed service**: with
`RWPI_TEST_THROUGH_SERVICE` set, tests make their privileged calls in the
installed service (`source::privileged_for_tests`; failing if it does not
answer), so from an unelevated shell
`RWPI_TEST_THROUGH_SERVICE=1 cargo test -p rwpi-data --lib -- privileged::live app_cpu app_network --include-ignored`
and `cargo test -p rwpi-data --test gpu_usage` (with the variable too) check them against known
work: process start and exit events, network traffic, disk I/O, Windows'
energy estimates, the GPU allocation split, exits of other users' processes
read through the service's handles (`reads_how_other_users_processes_ended`,
ignored: waits for one), command lines and thread start modules of service
hosts and drivers of System's threads, scans and the kernel's page
database. `privileged::live` also compares with what the unelevated test
process reaches itself. Measured: 105 of 105 service hosts' command lines
with Command lines allowed for any RWPI, 0 of 104 with it off (the default),
the unelevated test process itself reading 9, drivers of 40 of 40 kernel threads (0), 20 of 337 processes
unreadable by a scan (202), and the driver files only LocalSystem can read.

### Executable versions and program icon

- Both binary crates use `crates/windows-resources/build.rs` and `embed-resource`
  to compile `version.rc`. Explorer's File version and Product version strings use
  `CARGO_PKG_VERSION` with the optional CI revision from `RWPI_BUILD_NUMBER`.
  The app's window reuse check uses the same string through `RWPI_VERSION`.
  The numeric Windows fields and [MSIX package version](#msix-packaging)
  use the workflow run number as the fourth field, or zero locally.
- `crates/rwpi-app/resources/rwpi.ico` is generated by `make-icon.ps1` (System.Drawing,
  no extra tools): a dark tile with histogram bars and a rising accent-blue line.
  Each size is drawn separately so small sizes keep a readable line. Edit the script
  and re-run it rather than editing the `.ico`.
- For the app, the shared script also compiles `rwpi.rc` with `rc.exe` from the
  Windows SDK. The icon must be resource ID 1: GPUI loads that ID for the window
  and taskbar icon, and Explorer shows the first icon of the exe.

### Build profile overrides

- `[profile.dev.package.gpui-pre-windows] debug-assertions = false` disables GPUI's DirectX
  debug-layer probe, which otherwise logs a spurious ERROR on machines without the
  optional Windows "Graphics Tools" feature.

## Building and running

For Windows setup and troubleshooting, see [Build and run](README.md#build-and-run).
`rwpi-app` declares Rust 1.100 as its minimum because `gpui-pre` 0.3.16 uses
`std::mem::DropGuard`. Recheck this minimum when updating GPUI.

```powershell
cargo run --release --locked -p rwpi-app   # build and run the app
cargo msix                                 # build the Windows x64 installer
cargo build --workspace                    # build everything (quality gate)
cargo test --workspace                     # tests
```

The first build compiles GPUI and takes several minutes (per profile).

Run, evaluate and profile the **release** build: it is what users run, and debug
builds are unoptimized and much slower (page scans, `attribute()`, GPUI layout), so
their timings mislead. Debug builds are for debugging only. Timings in this file
are from release builds; measure new collectors and views the same way.
To install or update the optional service from Settings, build both executables
with `cargo build --release --locked -p rwpi-app -p rwpi-service` before launch.

### GitHub Actions

`.github/workflows/windows.yml` uses one Windows runner for formatting,
build, Clippy, tests and optional packaging with the locked Cargo dependency
graph. Only version tag pushes and manual runs with the `package` input
enabled build and upload packages. The input defaults to false.
Only `main` saves the shared Cargo dependency cache. The run number stays
out of the cache key.

`tools/ci/package.ps1 -CheckVersion` checks Cargo metadata, the run number
(1–65535) and version tags before compilation. Tags match the three-part
workspace version with an optional lowercase `v`. Packaging calls `cargo msix`,
checks the file and product versions on both binaries and puts the same
statically linked binaries in the portable ZIP. Packaged tag runs bundle the ZIP,
unsigned MSIX and checksums together. Only a tag push starts the separate
publish job, which verifies the checksums and creates a GitHub Release.
Only this job has repository write permission.

The hosted Windows VM accepts E3 trace sessions but produces no estimates.
Only CI filters out the two live `receives_windows_energy_estimates` tests.
Local workspace tests still include both.

See [GitHub Actions](README.md#github-actions) for configuration and triggers.

### MSIX packaging

`cargo msix` runs `rwpi-msix` explicitly. Ordinary workspace builds only compile
the tool. It builds both binaries together for x64 MSVC with the C runtime
linked statically so the service can also run outside the package.
`rwpi-msix` appends the CI revision or zero by default, so a local `1.0.2`
becomes `1.0.2.0`. Store builds always use zero for the reserved revision.
The version goes into the generated manifest's
`Identity` and the package filename. The XML template has no version to maintain.
`pack.ps1` fills the manifest's `Resources` from the same `languages.txt`
used by the app. The first language is the default. Both builds declare
every shipped language, including separate Serbian script tags.
The script renders the package logos with `make-icon.ps1`, stages the binaries
side by side and calls the Windows SDK's MakeAppx and optionally SignTool.
`cargo msix --store` reads the Partner Center identity from the Git-ignored
`tools/msix/msix-store.json` and applies it only to the staged manifest.
Both builds write to `target/msix`, with separate filenames for Store and local packages.
Store builds ignore local signing settings. Plain `cargo msix` uses the local
`RWPI` identity in the template and needs no Store configuration.
See [Build the MSIX installer](README.md#build-the-msix-installer) for both workflows.

The manifest targets desktop Windows build 19041 and later because the binaries
import [DXCore](https://learn.microsoft.com/en-us/windows/win32/dxcore/dxcore).
It declares `runFullTrust` for the desktop app and `allowElevation` for its UAC
flows. Only the UI has a Start entry. Settings still manages the separate
machine-wide service, which survives removal of the per-user package.

## Status

RWPI includes workspace setup, console logging, toolbar navigation and live
views for Overview (devices and System), CPU, RAM (System, Pools, Drivers),
Network (Adapters, Ports), Disk (Disks, File activity, Open files), GPU, NPU, Bluetooth and Power.
Applications and Processes share the Summary, CPU, Memory, Network, Disk,
GPU, NPU and Power pages. The optional RWPI service (`rwpi-service`, installed
from Settings) handles calls that require administrator rights for an
unelevated UI.
