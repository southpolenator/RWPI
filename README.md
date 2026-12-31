# RWPI – Performance Insights

Windows performance monitoring app written in Rust, with a GPUI front end.
Licensed under the [Apache License 2.0](LICENSE).

## Layout

| Crate | Role |
|-------|------|
| `rwpi-data` | The data library: data model and computations (`model`), Windows data sources (`collectors`), worker threads (`provider`), the RWPI service's protocol (`service`) |
| `rwpi-service` | The RWPI service: makes the calls that need administrator rights for the UI |
| `rwpi-app` | GPUI application: window, views, reusable components, theme |
| `rwpi-msix` | Windows installer build target (`cargo msix`) |

Data flow: `collectors` (worker threads) -> (channel) -> data provider cache -> `app` views
and widgets, which demand what they show; see [PROJECT.md](PROJECT.md), "Data provider".

## Build and run

### Prerequisites

On **Windows 10 or 11 (x64)**, install the following tools.

1. In [Visual Studio Build Tools](https://visualstudio.microsoft.com/visual-cpp-build-tools/),
   select **Desktop development with C++**. Include the MSVC x64/x86 build
   tools and a Windows 10 or 11 SDK. The SDK supplies `fxc.exe` for GPUI's
   shaders and `rc.exe` for the application icon.
2. Install [Rust via rustup](https://rustup.rs/) using the default x64 MSVC
   toolchain. RWPI needs **Rust 1.100.0 or newer**.

Open a new PowerShell window in the repository root. If you already have Rust,
update it first. Check that `rustc` reports at least 1.100.0 and the host
`x86_64-pc-windows-msvc`.

```powershell
rustup update stable
rustc -Vv
```

### Run the app

```powershell
cargo run --release --locked -p rwpi-app
```

The first build takes several minutes to compile GPUI. To launch RWPI again,
open `target\release\rwpi.exe`. The app runs without administrator rights or
the optional service. Use the release build for performance measurements.

Launching RWPI again brings an open window of the same version to the front,
restoring it if minimized. If only another version is running, you can switch
to it, run both versions, or close it and start the requested version. If no
RWPI window responds, a new one opens. To open another window directly,
run `target\release\rwpi.exe --new-window`.

When you close the window, RWPI remembers the active page, including the RAM,
Network and Disk subpages and the Applications or Processes grouping. For example,
close RWPI on **Processes › CPU** and it reopens there. On first launch or
if the saved page is unavailable, RWPI opens **Overview**.

To check the version, right-click `rwpi.exe` or `rwpi-service.exe` in File
Explorer and choose **Properties › Details**. Both **File version** and
**Product version** come from the workspace version in `Cargo.toml`.
GitHub Actions appends its Windows workflow run number. For example,
run 42 of version `1.0.2` builds `1.0.2.42`. Reruns keep the same number.

**Getting `E0658` for `drop_guard`?** The pinned `gpui-pre` 0.3.16 uses
[`std::mem::DropGuard`](https://doc.rust-lang.org/stable/std/mem/struct.DropGuard.html),
which became stable in Rust 1.100.0. If `rustc -Vv` still shows an older
compiler after the update, check `rustup show` for an override. You can select
the updated toolchain for just this command with
`cargo +stable run --release --locked -p rwpi-app`.

### Use a small window

RWPI sets one minimum window size for all available views, so switching tabs
keeps the window the same size. To save space, choose icons only and turn off
live usage under **Settings › Appearance**.

In the resource views, chart legends and figures wrap onto extra lines.
Scroll down to reach the remaining charts, controls and details. If the
display is too narrow for the chart, drag the bottom scrollbar to see both
edges. On **RAM › System**, use the chevron beside the memory total to
show the full list of categories and select one for details.

### Find large mapped files

Select **RAM › System › Shared & other** to see the ten largest mapped
files by estimated resident RAM. **Size** is the logical length of the
file on disk. **Resident** estimates the file's pages currently in process
working sets. **Resident %** and the bar compare those bytes with Size.
Hover over a row for the full path and up to eight applications using it.

Windows counts whole pages, and executable images can have a different
layout in memory. The table shows **>100%** when Resident exceeds Size.
A dash means the size is unavailable or the percentage is undefined.
An application may map only part of a file, so the difference between
Size and Resident cannot predict how much more RAM it will use.

The list uses the latest **Applications** memory scan. If none is available,
opening the panel requests one. Check the timestamp or select **Refresh**
for a new scan. Unreadable processes can leave files out of the list.
Some pages can also back GPU or NPU allocations, so the list does not add
anything to the RAM bar.

### Read GPU sensors

Open **GPU** to see the temperature, power as a percentage of the card's
limit, main fan speed and memory clock that the driver reports. RWPI shows
**0 rpm** for a stopped fan if the driver specifies a maximum speed or RWPI
has seen the fan running. Otherwise a zero reading stays hidden. See the
[sensor measurements](PROJECT.md#gpu-sensor-measurements) for driver details.

### Investigate kernel CPU usage

Open **Apps › Processes › CPU**, select **Last refresh**, then sort by
**Kernel**. Select the process and choose **Inspect kernel activity**.
Record 15, 30 or 60 seconds while the workload runs. **Stop** ends the
recording early. The last report stays with that process until you start
another recording or close the view. Recording starts when you click the
button. An earlier spike on the CPU chart cannot be reconstructed.

The report measures kernel and user CPU in milliseconds per second.
1,000 ms/s is one fully busy logical processor. The main CPU chart also
adjusts for processor performance, so its percentages can differ.
Read and write figures cover pipes and devices as well as files. Compare
the operation count with the average transfer size. For example, frequent
small writes suggest trying larger batches. Repeat the same job and compare
kernel milliseconds per output frame and frames per second.

For stack samples and scheduling, run as administrator or update the
optional service to the same build under **Settings › Service**. Click
a category to see the sampled paths through Windows routines and drivers.
The percentages describe the captured kernel stacks. A driver on a stack
is a clue, and a small sample can be misleading. **Other** includes
unrecognized paths. If tracing is unavailable, the counters still work.

**Ready time** is time runnable threads spent waiting for a CPU. Other
waits end when a thread becomes ready. Both are summed across threads,
so they can exceed the recording duration. Neither consumes CPU while
the thread waits. A system call can complete without a context switch.
The wakeup list shows thread IDs active at wakeup. An interrupt can run
in an unrelated thread's context, so this is only a clue.

The optional Windows trace collects system-wide events temporarily and
can add overhead. RWPI retains summaries for the selected process in memory.
It does not create a trace file or download symbols.

### Inspect individual processes

Open **Apps** and choose **Processes** beside the resource tabs. This lists
individual processes across applications. Search for an executable name,
application name or part of an executable path. For example, type
`\Tools\` to find helpers running from that folder. Each process matches
its own path, even if its application runs from another folder. Enter a
complete PID to find that number. In **Applications**, a matching process
keeps its whole group visible. Search highlights the matching text. If the
match comes from a child process, application name or executable path
outside the name cell, a short excerpt appears beside the name.

Click a process or an expanded child to see its parent PID, local start
time, executable path and hosted Windows services. **Copy path** copies
the original path. **Open file location** selects a local executable in
File Explorer. **Unknown** marks unavailable information. **None** means
the process hosts no services. Command lines follow the access rules in
**Settings › Service**. If the selected process disappears after a refresh,
the panel shows **Exited** even if Windows reuses its PID.
On CPU, choose **Last refresh** to inspect its busiest threads.

Click **History** at the top of a running process's or application's
details to jump to the charts.
The charts show CPU as a percentage of the whole machine, private bytes
(**Private commit**), physical disk reads and writes, and network traffic.
On supported hardware, they also show GPU use, GPU memory and NPU use.
Hover over a chart to see the nearest reading's time and values.
The scale below each chart shows its peak. A gap means RWPI missed a reading.
Rates need two readings. Restarting a process starts a new series.

Disk history uses the same counters as the **Disk** column in Summary.
History samples every second, so a slower table refresh can show a different
average. Cache hits and pipes do not count. Windows charges delayed writes
by the kernel to **System**. See **Applications › Disk** for file I/O.
Network shows received and sent bits per second, excluding loopback traffic.
Disk and network history need the RWPI service or administrator rights.
With **Count** set to **Only while shown**, the foreground recorder leaves
gaps for each trace while neither its counters nor a history panel is open.

GPU use shows the busiest engine after combining the selected processes'
work on each engine. NPU use averages across engines. GPU memory shows
dedicated and shared bytes from Windows process counters. Windows can count
a shared surface in several processes, so application totals may exceed the
memory the GPU actually holds. Hover over **GPU memory ⓘ** for details.
GPU and NPU work completed between readings can be missed if a process exits.

RWPI records all processes once a second while open, including when the
table refreshes manually. Choose 5, 15 (default), 30 or 60 minutes in
**Settings › Applications › History**. Application charts include work by
helpers that have since exited, such as compilers started by an editor.
A completely new run starts a new chart.

RWPI reads final counters for processes it could open. The service or an
elevated RWPI can also catch workers that start and exit between samples.
The ≈ symbol in the History heading indicates that some CPU time was
estimated from processor cycles. Hover over the heading for details.
Brief memory peaks between readings can be missed.

The filters and page controls stay on one row as you resize the window.
**Show** and then the page options switch to menus. At the narrowest size,
hover over a menu for its full label. The minimum window width leaves room
for these controls, including **Clear** when you use **Since clear**.

Turn on **Process tree** beside the filters to see which process started
each helper. In **Applications**, expand an application to see its own
processes as a tree. In **Processes**, the tree follows parent links across
applications. A later process with the same PID cannot inherit children.

When an exited parent drops out of the table, RWPI connects its children to
the nearest visible ancestor it can verify. Hover over **⋯** to see the
skipped parent’s name and PID. The details panel keeps the original parent
PID. If Windows reports a parent PID but RWPI has no matching process or
recorded link, the child stays at the top level. A label such as **PPID
24372 ?** shows the missing parent’s PID. A parent hidden by a filter or
listed under another application does not trigger this label.

To see the missing steps, turn on **Settings › Applications › Table ›
Exited ancestors**. These dimmed rows have no resource figures or actions
and do not affect totals. Exited processes with readings
of their own remain in the table in either mode, including in **Since clear**.

Branches start open. Click a chevron to collapse or expand a branch.
Sorting orders the roots and each set of siblings separately. Collapsing
a branch leaves the totals unchanged. Each view keeps its branch choices
across refreshes. RWPI saves the **Process tree** switch for both views
as soon as you change it. Turn it off to return to the flat list.

Application rows show the application's EXE icon. Process rows, including
expanded children, use the process's own icon. RWPI tries the hosted DLL
when it can identify one, then the process EXE, then the application icon.
The details panel shows a larger version. RWPI chooses an embedded icon
size for each location based on the monitor's scaling. The category icon
appears while icons load or if none is available. The **Type** column
shows the category icon. Hover over it to see the category or
click the heading to sort by type. Both columns stay visible as you scroll
sideways.

Drag a heading to move its column. The preview keeps the sort arrow and
updates its total whenever the table refreshes. You can swap
the two frozen columns and reorder the scrolling columns separately.
Drag a divider to resize the column on its left. Double-click it to fit
the widest cell in the filtered list, including rows off screen and visible
totals. The column label doesn't count toward the width. Frozen columns
leave room to scroll, so long names can still be clipped in a narrow window.
Headings shorten as space runs out. Hover anywhere in a heading, including
its total, for an icon alongside the full label and an explanation where
available. In Summary, the RAM and GPU tips also explain how their totals
are calculated. Hover over **Type** for a guide to the category icons.
Heading tooltips stay hidden while the table's context menu is open.

Use **+** beside the tabs to create a table. Right-click a tab to duplicate
it or pick **Columns**. You can also open **Columns** beside the period
selector. Search or choose a resource to narrow the list, then check the
columns you want. For example, combine CPU, **Δ RAM (MB/s)**, disk and
network activity. The search field stays visible as you scroll. Select a
row to replace the picker with its details.

Drag tabs to reorder them. Right-click a custom table to rename or delete
it. You can hide a built-in table and bring it back with **+**. At least
one tab stays visible. Resetting a built-in table restores its default
columns, widths and sorting in both lists and periods.

RWPI saves table changes as you make them, including new tables, column
choices, sorting and layout. Dragging a heading changes the column order
across all tables. Each table shares its column choices between
**Applications** and **Processes**. **Process count** belongs to Applications
and **PID** to Processes. You can hide either independently. The two lists
keep their own widths and sorts. **Last refresh** and **Since clear** keep
separate column selections and widths.

Hiding a column keeps its position and width. Right-click a heading and
choose **Reset column widths** to restore just the widths for the current
layout.

**Δ RAM (MB/s)** shows how fast RAM use grew or shrank between two scans,
splitting shared pages fairly. It measures the net change in usage. Reading
the same memory repeatedly can use bandwidth while this figure stays at
zero. **Hard faults/s** counts page faults requiring a read from storage.
Use **Since clear** for the accumulated hard fault count.

By default, totals appear below the column labels, including in **Since clear**.
The name column counts the applications or processes matching the current
filters. Expanding an application leaves the totals unchanged. To hide the
totals, turn off **Settings › Applications › Table › Totals row**.
Summary splits shared RAM fairly. On Memory, **Freed** shows a dash for
multiple entries because closing them together can free additional pages.

**GPU & NPU** shows the application's share of device memory in RAM. Some
of those pages may already appear under **Shared**, and NPU buffers can
also appear under **Private**. RWPI estimates the
overlap before adding device memory to **Total**. With administrator access
or the RWPI service, **Freed** counts an allocation only when all the
processes using it would exit. Two apps sharing a 128 MB texture can each
show a 64 MB share while neither would free the texture on its own.
An asterisk flags estimates with substantial uncertainty.

On **Apps › Memory**, **Last refresh** shows the latest scan. Choose
**Since clear** to see the highest reading for each RAM column. For
example, Private and Shared can peak at different times. **Total** shows
the highest total actually observed, and the bars show its breakdown
at that moment. Switching between **Split fairly** and **Charge fully**
preserves both sets of peaks.

RWPI tracks the applications and processes in each memory scan. Spikes between scans can be missed. The unfiltered totals row
uses the combined peak from a single scan. When a filter matches several
rows, their combined RAM peak is unknown and shows a dash. **Clear**
restarts the period across all Apps pages and takes a fresh scan when
the active table uses memory readings, even on manual refresh.

To compare cache activity alongside RAM usage, turn on **Settings ›
Applications › Table › LLC misses/s**. Open **Apps › Memory** and wait for
the next refresh, or refresh manually. Click the heading to sort either
applications or processes by observed last-level cache misses per second.
An application sums the readings of its processes. A dash means no usable
sample. Zero means a counter was read and recorded no misses. **Since
clear** shows the total **LLC misses** recorded while counting was active.
Expand the footer to see how long counting was active.

With that setting enabled, open **Columns › Memory** and select **Est.
memory traffic (MB/s)**. You can hide **LLC misses/s** and keep the
estimate. For **Since clear**, choose **Est. memory traffic (MB)** to
see the accumulated estimate for the intervals counted.

RWPI multiplies observed LLC misses by the cache line size Windows reports.
For example, one million misses per second with 64-byte lines gives 64 MB/s.
The estimate shows a dash if the line size is unknown or inconsistent
across processors. Prefetching and stores can also cause misses, so actual
DRAM reads and writes can differ from this estimate.

This trace is off by default because it can block another profiler.
It needs administrator rights or the matching RWPI service and a free
`LLCMisses` hardware counter. It runs while the visible table shows either
column, including between manual refreshes. Hide both columns or turn off
the setting before starting a hardware profiler.

If the counters are busy, open the cache warning below the
table. It lists the recording sessions Windows reports, with names when
available. For an RWPI session whose process still matches the recorded
PID, creation time and expected executable name, click the process link
to inspect it. Other sessions appear as text. RWPI leaves other recordings
alone and retries on the next refresh, including a manual refresh.
Ending a process can leave its recording active.

If RWPI cannot check the counters or start recording, the warning explains
the problem and the column shows a dash. Core type and access pattern
affect the counts. See the [experiment](PROJECT.md#cache-miss-experiment)
for why these counts cannot tell you RAM bandwidth or page faults.

To find what is using a local port, open [**Network › Ports**](docs/network-ports.md)
and type the port number. TCP listeners on all addresses appear by default.
Choose **All** under **Show** (in **Filter** on smaller windows) to
include TCP connections and UDP endpoints. Enter all or part of an IPv4 or
IPv6 address in the same field to match either endpoint, even when
hostnames are shown. For example, `127` finds both `127.0.0.1` and local
port 127. Both tables highlight matching text. Searching by IP works
with DNS lookups off.
Sort each address or port separately and filter by protocol, IP version,
local address scope or state. In narrow windows these filters move into
the **Filter** menu. Right-click a row to jump to its application
or process. Both Network detail panels include a socket table with a
**Ports ↗** button to expand it. **Resolve hostnames** looks up all remote
addresses in the filtered list once, including rows off screen. You can
cancel the batch. Automatic lookups for visible rows are off by default
and can be enabled in **Columns**. The IPinfo action opens the chosen
public remote address in your browser. Viewing sockets requires no
administrator rights or service.

To see which files a process is reading or writing, open **Disk › File activity**
with administrator rights or the matching RWPI service. Use the activity
menu to switch between two measurements collected together on this page.

- **File I/O** shows bytes requested by each process and path, including
  reads from cache and buffered writes.
- **Physical disk I/O** shows transfers completed by each physical disk for
  a process and path. It includes the disk number, average response time per
  transfer and the latest I/O priority. A cached read may cause no disk
  transfer. Windows can write buffered data later under System (PID 4).

Use the column picker for read and write operation counts, average request
size and the original NT path. Select a row or Ctrl-click several rows.
**Copy** copies the selection as tab-separated text. **Export** saves a
UTF-8 CSV of the selection or all filtered rows when nothing is selected.
Both follow the displayed columns and sort order.

Turn on **Group by path** to see one row for each known path. Click a shared
file to expand its process list. In **Physical disk I/O**, each disk gets
its own group. Unknown paths stay separate. Search by process name or PID
to include only matching processes in each summary. RWPI remembers the
grouping choice across restarts.

Windows can read ahead for a video player and report paging reads under
System for the same file. The **File I/O** summary adds both requests.
Use **Physical disk I/O** to see how much data reached the disk.
Expanding a row leaves the totals unchanged. Exporting an expanded group
includes its process rows. Ctrl-click a summary to select it for copy or export.

RWPI asks Windows for the names of
already-open files when tracing starts, so you can open this page while an
application or service is already working. Collection starts when you open
the page. RWPI retries an empty filename snapshot once. For busy files that
remain unnamed, it also checks matching open disk file handles in the
background without reading their contents.

**Unknown** groups requests without a matching path for the same PID,
separately for each physical disk in the disk view.
If a name arrives shortly afterwards, **Since clear** moves those bytes to
the matching path without counting them again in **Last refresh**. Some
requests can remain unnamed, for example when the file has already closed
or Windows restricts access. For System, enter `pid:4` in
the filter. You can also filter by file name, path, application, process name,
PID or exact thread ID (`tid:1234`). Right-click to copy a path, open a local
file's location or properties, or go to its live application or process.

In **File I/O**, **Paging I/O** can include memory-mapped files. A value here alone cannot
identify `pagefile.sys`. **Non-cached** counts requests that bypass the file
cache. A request can count in both columns, but **Total** counts it once.
**Ordinary** covers requests with neither flag. Hover over a category to see
its reads and writes. **Flushes** counts flush requests during the selected
period, including those with no associated read or write.

Hover over a file name for the latest offset and, in File I/O, the thread ID.
Physical disk offsets refer to positions on the disk. A dash means the information was unavailable, for example the offset
of a flush. Use the column picker to show **Last TID**, **Last offset** and
**Ordinary**.

File activity defaults to **Last 60 seconds**. RWPI remembers your period
selection across restarts. Each restart begins a new activity history.
Use **Period › Since clear** to keep quiet files in the table. It shows
total bytes observed since you first opened the page or last clicked **Clear**.
**Last refresh** shows interval rates. **Last 60 seconds** shows average
rates over recent samples, including quiet intervals. It uses the time
observed so far when less than a minute is available. A warning indicates
lost events or an interrupted trace. RWPI attempts to restart interrupted
monitoring automatically. Both activity modes collect while this page is open,
including rows hidden by filters. Leaving the page pauses collection and
keeps the totals in this window. **Clear** resets both activity modes independently
of Applications. Closing the window discards the list. A warning appears if
the table reaches its limit of 16,384 rows and leaves out new entries.

**Disk › Open files** lists files that processes have open or mapped into
memory, including loaded DLLs. The first visit starts a scan. **Manual only**
means the Disk refresh interval does not apply. Look at the update time and
press **Refresh** to check again. You can search the previous results during
a refresh. **Cancel** or leaving the page stops the scan and keeps the last
completed results in this window.

Type part of a file name, path, process name or PID, or enter `pid:1234` for
one PID. **Choose file…** fills in a quoted path for an exact match. You can
also paste a quoted path while the scan runs. Both search the same snapshot.
Filtering and sorting run in the background. The previous results stay
visible until the rows and totals are ready together.
Right-click a row to copy its path or use **Open file location** to select
the file in Explorer for a local drive path. When RWPI can match the owner
to a running process, **Go to Application** and **Go to process** select it
on the corresponding Disk page.

Each row pairs a process with a path. **Handles** counts open disk handles.
**Mappings** counts memory views, including images. Either can be present
without the other. A match alone does not establish why a rename or deletion
failed. The scan runs in the RWPI service when available, giving it access
to more processes. If the service is stopped, incompatible or disconnected,
RWPI scans with the app's permissions. Update an older service under
**Settings › Service**. Even the service can miss protected processes or
files closed during the scan. RWPI warns about incomplete checks and
truncates the snapshot at 1,048,576 rows or 128 MiB of path names, whichever
comes first. Older services may stop at 131,072 rows. An empty result can miss an inaccessible
process or a file opened under a different path.

In **Open files** and **File activity**, a generic file icon appears while
Windows file type icons load in the background. Executables on drive paths
show their own icons when available. Files without a recognized extension
keep a generic icon.

**Disk › File activity**, **Disk › Open files**, **Network › Ports**, **RAM › Pools** and
**RAM › Drivers** use the same table controls. Click a heading to sort, drag a divider to resize or
double-click it to fit the contents. Open files samples large results to
estimate the width. Drag a heading to reorder the
scrolling columns. **Columns** opens a searchable panel on the right.
Table searches highlight matches in visible fields. Searching **Columns**
highlights matching labels too. These layouts last for the current session.
Row and heading tooltips stay hidden while a table context menu is open.
Totals follow the active filters. On the RAM pages, hover over a heading to compare its total
with the system reading.

With the RWPI service or administrator rights, **Summary** and **Network**
show non-loopback traffic for both applications and processes. On **Network**,
**Total** adds **Received** and **Sent**. The separate **↓ Loopback** and
**↑ Loopback** columns show data exchanged over loopback on this computer.
An app whose processes communicate only over loopback shows zero in the
**Total**, **Received** and **Sent** columns. **Last refresh** shows rates
and **Since clear** shows byte counts and the average non-loopback rate.

On **Apps › Power**, **Last refresh** shows the average power from the
latest Windows estimate in W or mW. **Since clear** shows estimated
energy in **Wh** for the total and every component, for applications
and individual processes. It includes processes that exited during the
period. Reading these estimates requires the matching RWPI service or
administrator rights.

Windows reports estimates about once a minute. After **Clear**, the first
estimate counts only the part of its interval after the reset, assuming
steady power within that interval. Check the footer for how much time the
estimates cover. Gaps add no energy, and a dash means no estimate was
available for that row. With manual refresh, refresh again after Windows
has had time to report.

On **GPU › Last refresh**, the service or an elevated app can trace GPU
allocations. **Memory** splits each resident allocation among the processes
using it. With all processes shown, compare the total with **Dedicated**
plus **Shared** on the GPU screen across all GPUs. **Allocated** includes
allocations that currently occupy neither VRAM nor shared system memory.
Without a trace, Windows counts shared surfaces in each process that uses
them, so the per-process figures overlap.

For discrete GPUs, the trace adds two sortable columns to Applications and
two lines to the GPU memory graph. **Pinned VRAM** is dedicated memory
Windows reports as pinned in place right now. **VRAM-only** is resident
memory the GPU can use only in VRAM. Windows can still evict it when
unpinned. A pinned allocation can support shared memory once released from
its pin. The two figures can overlap and are already included in
**Dedicated**, so don't add them to the total.

The GPU screen requests these two lines on the Applications refresh
schedule. They can also use traces taken for the Applications tables.
The service skips allocation traces while RWPI is closed, so **Pinned VRAM**
and **VRAM-only** begin with the first live trace. **Dedicated** and
**Shared** still show the service's earlier readings.

To hide **Type** by default in both lists, turn off **Settings › Applications › Table ›
Type column**. The icon beside the name stays visible. If you were sorting by
type, the list switches to name order until you show the column again or
choose another sort.

The sortable **User** column shows the Windows account running each process.
Local usernames appear without the computer name. Domain users keep their
domain. An application can list several accounts. Hover for the full list,
or hide the column by default under **Settings › Applications › Table › User column**.

**Unknown** means RWPI could not read the account. Some processes restrict
access or exit before RWPI can check them. The optional RWPI service can
read more accounts, including SYSTEM, LOCAL SERVICE and NETWORK SERVICE.
If you have an older service, update it under **Settings › Service**.

With the Applications or Processes table focused, use these shortcuts.

| Key | Action |
| --- | --- |
| **↑** / **↓** | Move the highlight one row. |
| **←** / **→** | Collapse or expand the highlighted application or process branch. In a tree, **←** on a leaf or collapsed branch moves to its parent. In a flat list, **←** on a child collapses its application. |
| **Page Up** / **Page Down** | Move one page. |
| **Home** / **End** | Jump to the first or last row. |
| **1**–**9**, **0** | Sort by the first through tenth visible columns. Press again to reverse the order. |
| **Enter** | Toggle details for the highlighted row in the current table. |
| **P** | Open the application's main process in Processes. On an expanded child, open that process. |
| **A** | Open the highlighted process's application in Applications. |
| **Delete** | Open the End task confirmation for the highlighted row. |

You can also right-click a row and choose **End task**. Check the name and
PID or process count. **End task** has focus when the dialog opens.
Press **Enter** to confirm or **Escape** to cancel. Ending an
application forcibly ends all its running processes from that sample.
Choosing a single process, including an expanded child, ends only that
instance. Unsaved work may be lost.

A **shield** beside the name means ending the task requires administrator
rights. Only your own unelevated processes qualify without elevation.
Unknown ownership or elevation also requires administrator approval. RWPI
asks through Windows once for the whole selection, even when the monitoring
service is installed. If Windows denies access, elevated RWPI retries with
the debug privilege when available. Windows may still protect some processes.
If one process fails the initial checks, RWPI leaves the whole selection
running. The error identifies the PID and the failed Windows call.
RWPI disables End task for itself, known critical processes and exited rows.

Right-click an application or process and choose **Copy path** to copy its
executable path. **Open file location** selects the file in Explorer and
**Properties** shows its Windows properties. Application rows use the main
process chosen by **P**. An expanded child uses its own executable.
Copy requires a known path. The other two actions require a local path.

Right-click a process for **Go to Application** and **Go to parent process**.
The parent action is available when the current sample or period includes the
parent that started the process.

In **Applications**, click the chevron beside any application to show its
processes, even if it has only one. Click an indented process to see its
details on the right. Click its double chevron or press **P** with the process
highlighted to select it in **Processes**.
Click the application name in the process details to go back. A direct jump
opens the branches leading to the process and clears filters if needed.

To put **Processes** on the main toolbar, open **Settings › Applications › Navigation**
and choose **Separate toolbar tab**. With short labels, the tabs read **Apps**
and **Procs**. Choose **Inside Applications** to move Processes back.
The change takes effect immediately. Both layouts share the active table,
refresh schedule and period. RWPI saves the sort column and direction for each
table separately in **Applications** and **Processes**. If a column is
unavailable, RWPI keeps your choice for when it returns. Filters and row selections last only while RWPI is open.

### Choose a language

RWPI follows your Windows display language preferences and falls back to
English. The standalone app and MSIX include the same [39 language
options](crates/rwpi-app/locales/languages.txt), including both Chinese
scripts, both Serbian scripts, and Portuguese for Brazil and Portugal.

Open **Settings › Appearance › Language** and type a native name, an
English name or a language code such as `pt-BR` to filter the list. The interface
updates immediately and keeps your current view and filters. Choose
**Follow Windows** to restore automatic selection. In Arabic, Hebrew and
Persian, the horizontal toolbar and Settings read from right to left.
Charts and data tables keep their usual order.

### Test NPU memory

```powershell
cargo test --release --locked -p rwpi-data --test npu_memory
```

The workspace tests also run this check. It skips when Windows detects no
NPU. On a machine with an NPU, the test looks for `openvino_c.dll` in
`RWPI_OPENVINO_DIR`, the Intel installation under `INTEL_OPENVINO_DIR`, then
`PATH`. Otherwise Windows PowerShell and `curl.exe` download the Windows x64
OpenVINO 2026.5.1 package from PyPI once (about 84 MiB). The test checks
its SHA-256 on every use and caches it in Cargo's `target\tmp` directory.
No Python installation is needed. For offline runs, point `RWPI_OPENVINO_DIR`
at a local runtime with its NPU plugin. Setup or inference failures fail
the test. The app itself does not download or require OpenVINO.

### GitHub Actions

The [Windows workflow](.github/workflows/windows.yml) runs on pull requests,
pushes to `main`, version tags and manual runs. One Windows job checks the
version and formatting, builds the workspace, and runs Clippy and tests.
All steps share one Cargo dependency cache saved by `main`. Pull requests
and pushes to `main` stop after the checks.

To download a build from a branch, select **Actions → Windows → Run workflow**,
choose the branch and check **Build ZIP and unsigned MSIX**. The box is off
by default. When selected, a successful branch run uploads two artifacts:

- `RWPI-<version>-x64.zip` contains both executables, the license and basic instructions.
- The unsigned installer artifact contains the MSIX and `SHA256SUMS.txt` for both downloads.

The hosted Windows VM emits no Energy Estimation Engine (E3) samples. CI
excludes the two live tests that wait for them. To run both on a Windows PC
that produces estimates, use `cargo test -p rwpi-data --lib receives_windows_energy_estimates`
in an elevated terminal.

To build the same files locally, run `./tools/ci/package.ps1` from the repository root
with `RWPI_MSIX_CERT_SHA1` unset. Find the files in `target/ci`.
The MSIX requires signing before normal installation. Store identity settings
remain local.

For a release, update `[workspace.package].version` in [Cargo.toml](Cargo.toml)
and the lockfile together. Push a tag such as `v1.0.2` or `1.0.2` on that
commit. Leave the CI build number out of the tag. CI rejects a mismatched
version tag before compilation.

**Pushing a matching tag publishes a GitHub Release** after the checks pass.
The release includes the portable ZIP, unsigned MSIX and `SHA256SUMS.txt`.
For example, tag `v1.0.2` on run 42 produces `RWPI-1.0.2.42-x64.zip` and
`RWPI_1.0.2.42_x64_unsigned.msix`. A manual run on a tag with packaging
enabled uploads the release bundle as a workflow artifact without publishing.

### Build the MSIX installer

Run this from the repository root with the Windows SDK's packaging tools installed.

```powershell
cargo msix
```

The target builds both release executables for x64 and uses `MakeAppx.exe` to
create `target\msix\RWPI_1.0.2.0_x64_unsigned.msix` for workspace version
`1.0.2`. The package requires Windows 10 version 2004 or later, or Windows 11.
The first build uses a separate Cargo output directory and can take several minutes.

#### Microsoft Store submission

Each checkout used for publishing needs the three [Partner Center identity fields](https://learn.microsoft.com/en-us/windows/apps/publish/view-app-identity-details)
in `tools\msix\msix-store.json`. Git ignores this file. To create it once in a
fresh checkout, run the following from the repository root and paste each value
when prompted.

```powershell
@{
    Name = Read-Host 'Package/Identity/Name'
    Publisher = Read-Host 'Package/Identity/Publisher (including CN=)'
    PublisherDisplayName = Read-Host 'Package/Properties/PublisherDisplayName'
} | ConvertTo-Json | Out-File -LiteralPath 'tools\msix\msix-store.json' -Encoding utf8 -NoClobber
```

Build the Store package from the repository root.

```powershell
cargo msix --store
```

For version 1.0.2, upload `target\msix\RWPI_1.0.2.0_x64_store.msix`.
Use **RWPI – Performance Insights** as the product name in the Store listing.
The package contains the Store identity in its manifest.
One package includes all the UI languages. After upload, check **Languages
supported by your packages** in Partner Center. Add the localized descriptions
and screenshots separately in [Store listings](https://learn.microsoft.com/en-us/windows/apps/publish/publish-your-app/msix/add-and-edit-store-listing-info).
The package language declarations do not translate the listing.
[Microsoft signs the Store package](https://learn.microsoft.com/en-us/windows/apps/publish/store-readiness-checklist).
For the restricted capability review, explain that `runFullTrust` runs the Win32
performance monitor and `allowElevation` supports user-requested UAC prompts for
administrator restart and management of the optional RWPI service.

#### Local installation

**Windows requires a trusted signature for normal installation.** To sign during
the build, use the thumbprint of a code-signing certificate with a private key
in the current user's Personal certificate store. Replace the example value.

```powershell
$env:RWPI_MSIX_CERT_SHA1 = 'your 40-character certificate thumbprint'
cargo msix
```

The target uses the certificate subject as the package publisher and signs with
the SDK's [SignTool](https://learn.microsoft.com/en-us/windows/msix/package/sign-app-package-using-signtool).
Open `target\msix\RWPI_1.0.2.0_x64.msix` on a machine that trusts the certificate.
The unsigned package uses `CN=RWPI` for signing separately.

For updates, keep the same publisher and bump `[workspace.package].version` in
the root `Cargo.toml`. Run `cargo build --workspace` to refresh `Cargo.lock`,
then `cargo msix`. For example, `1.0.2` produces MSIX version `1.0.2.0`.

Launch **RWPI – Performance Insights** from Start. The service remains optional. If you install it
from Settings, remove it from Settings before uninstalling RWPI to remove both.

### Use RWPI as Task Manager

Open **Settings › System › Windows Task Manager** to see what Windows launches.
Choose **Use RWPI** and approve the administrator prompt. This affects all users.
Starting Task Manager, including with **Ctrl+Shift+Esc**, follows the same
window reuse rules as starting RWPI directly. The RWPI service is optional.

If another app is registered, Settings shows its command and leaves it alone.
Undo the replacement in that app, then choose **Refresh now** in RWPI.

Windows launches a separate copy in `%ProgramFiles%\RWPI Task Manager`.
After upgrading RWPI, close the Task Manager copy, open the new build from
Start or its folder, and choose **Update** on the same tab. Before uninstalling,
choose **Restore Task Manager** there to return to Windows Task Manager.
Restoring works from either copy, though Windows may keep a running executable
on disk until you remove it after closing RWPI. **Reset all** leaves this
machine-wide setting alone.

### The RWPI service: elevated data without running the UI as administrator

Install the optional service to monitor without a UAC prompt at each launch.
Any local program running under an administrator account can then request
system-wide monitoring data, including file activity, open and mapped file
paths and the processes using them,
even when running unelevated. If this access is too broad for your computer,
leave the service uninstalled or remove it in **Settings › Service**. Run RWPI
as administrator when you need those readings. The [service access review](docs/service-access.md)
lists the data and controls available to each client.

Changing machine-wide service settings requires elevation. An unelevated RWPI
asks for UAC approval when you change **While RWPI is closed** recording
settings or the **Command lines** privacy setting. The default **Administrator
RWPI only** lets the service supply other users' command lines only to clients
running with an elevated token. **Any RWPI** allows every admitted client to
request them.

To install or update the service, close RWPI and build both executables together.

```powershell
cargo build --release --locked -p rwpi-app -p rwpi-service
.\target\release\rwpi.exe
```

Settings › Service › Install installs the RWPI service (one UAC prompt): it copies
`rwpi-service.exe` from next to `rwpi.exe` to `%ProgramFiles%\RWPI` and starts it
with Windows. From then on the UI finds it at startup, shows "Service" (green)
instead of "Administrator" in the toolbar, and gets what needs administrator
rights from it (process accounts, memory of every process, network and disk use per process,
short-lived processes, GPU memory split). Without the service, or if it stops,
the UI does that itself, as far as its own rights allow. After rebuilding (build both
`rwpi-app` and `rwpi-service`), RWPI notices at startup that the installed service
is another build and offers to update it (one click and the UAC prompt); Settings ›
Service › Update does the same. The service also keeps the last hour of
regular chart readings, so charts have history when RWPI starts. Settings › Refresh ›
While RWPI is closed sets how often it samples them, plugged in (every 5 s by
default) and on battery (every 15 s), or turns it off. See [PROJECT.md](PROJECT.md), "The RWPI service".

In the same **While RWPI is closed** group, **Process history** is off by
default. Turn it on to record processes and applications even before RWPI
starts. Choose a separate history duration of 5, 15 (default), 30 or 60
minutes. The service can sample every 1, 5 or 15 seconds, independently of
the regular charts. It defaults to every second on AC and every 5 seconds
on battery. Select **Off** for battery to pause recording while unplugged.
While recording, the service includes disk, network and available GPU and
NPU counters independently of which page is open.

The setting applies to the whole computer. Each recorder keeps at most
128 MiB of sample data and drops the oldest readings first. Turning process
history off or stopping the service clears its recordings. No samples are
saved to disk.
The [application history experiment](docs/application-history.md) measures
how much work can disappear when build processes exit between samples.

For development, you can run the service without installing it. After building
both executables, run this in an administrator PowerShell window.

```powershell
.\target\release\rwpi-service.exe --console
```

Leave it running and start the app from a second, unelevated PowerShell window
in the repository root. The environment variable lets the UI find the console
service. To change recording settings in this development mode, run the UI
from an administrator terminal as well. The UAC helper only connects to
an installed service whose process Windows can verify.

```powershell
$env:RWPI_SERVICE_CONSOLE = '1'
.\target\release\rwpi.exe
```

### Logs

`rwpi.exe` is a GUI-subsystem executable: launched from Explorer it opens no console window.
Launched from a terminal it attaches to that terminal and writes logs to stderr.
