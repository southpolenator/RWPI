# RWPI – Performance Insights

Windows performance monitoring app written in Rust, with a GPUI front end.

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

To check the version, right-click `rwpi.exe` or `rwpi-service.exe` in File
Explorer and choose **Properties › Details**. Both **File version** and
**Product version** come from the workspace version in `Cargo.toml`.

**Getting `E0658` for `drop_guard`?** The pinned `gpui-pre` 0.3.16 uses
[`std::mem::DropGuard`](https://doc.rust-lang.org/stable/std/mem/struct.DropGuard.html),
which became stable in Rust 1.100.0. If `rustc -Vv` still shows an older
compiler after the update, check `rustup show` for an override. You can select
the updated toolchain for just this command with
`cargo +stable run --release --locked -p rwpi-app`.

### Read GPU sensors

Open **GPU** to see the temperature, power as a percentage of the card's
limit, main fan speed and memory clock that the driver reports. RWPI shows
**0 rpm** for a stopped fan if the driver specifies a maximum speed or RWPI
has seen the fan running. Otherwise a zero reading stays hidden. See the
[sensor measurements](PROJECT.md#gpu-sensor-measurements) for driver details.

### Inspect individual processes

Open **Apps** and choose **Processes** beside the resource tabs. This lists
individual processes across applications. Search for an executable or application
name, or enter a complete PID. Click a column to sort or a process to see its
details, including the parent PID. On CPU, choose **Last refresh** to inspect
its busiest threads.

In both **Applications** and **Processes**, the first column shows the name
with the application's EXE icon. RWPI shows the category icon while the EXE
icon loads in the background or if it is unavailable. The next column,
**Type**, shows the category icon. Hover over it to see the category or
click the heading to sort by type. Both columns stay visible as you scroll
sideways.

Turn on **Settings › Applications › Table › Totals row** to pin totals below
the headings on every page in both lists, including **Since clear**. The first
column counts the applications or processes matching the current filters.
Expanding an application leaves the totals unchanged.
Summary splits shared RAM fairly. On Memory, **Freed** shows a dash for
multiple entries because closing them together can free additional pages.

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

To hide **Type** in both lists, turn off **Settings › Applications › Table ›
Type column**. The icon beside the name stays visible. If you were sorting by
type, the list switches to name order until you show the column again or
choose another sort.

Right-click a process for **Go to Application** and **Go to parent process**.
The parent action is available when the current sample or period includes the
parent that started the process.

In **Applications**, expand a group and click a child to open it in **Processes**.
Click the application name in the process details to go back. A direct jump
clears filters in the destination if they hide the requested row.

To put **Processes** on the main toolbar, open **Settings › Applications › Navigation**
and choose **Separate toolbar tab**. With short labels, the tabs read **Apps**
and **Procs**. Choose **Inside Applications** to move Processes back.
The change takes effect immediately. Both layouts share the resource page,
refresh schedule and period. Each list remembers its own filters, sorting and
selection while RWPI is open.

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

### Build the MSIX installer

Run this from the repository root with the Windows SDK's packaging tools installed.

```powershell
cargo msix
```

The target builds both release executables for x64 and uses `MakeAppx.exe` to
create `target\msix\RWPI_1.0.1.0_x64_unsigned.msix` for workspace version
`1.0.1`. The package requires Windows 10 version 2004 or later, or Windows 11.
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

For version 1.0.1, upload `target\msix\RWPI_1.0.1.0_x64_store.msix`.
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
Open `target\msix\RWPI_1.0.1.0_x64.msix` on a machine that trusts the certificate.
The unsigned package uses `CN=RWPI` for signing separately.

For updates, keep the same publisher and bump `[workspace.package].version` in
the root `Cargo.toml`. Run `cargo build --workspace` to refresh `Cargo.lock`,
then `cargo msix`. For example, `1.0.1` produces MSIX version `1.0.1.0`.
The earlier `0.1.0` sideload test package also used `1.0.1.0`. If you installed
that test package, Windows may see the new local package as the same version.

Launch **RWPI – Performance Insights** from Start. The service remains optional. If you install it
from Settings, remove it from Settings before uninstalling RWPI to remove both.

### Use RWPI as Task Manager

Open **Settings › System › Windows Task Manager** to see what Windows launches.
Choose **Use RWPI** and approve the administrator prompt. This affects all users.
Starting Task Manager, including with **Ctrl+Shift+Esc**, opens RWPI. The
RWPI service is optional.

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

To install or update the service, close RWPI and build both executables together.

```powershell
cargo build --release --locked -p rwpi-app -p rwpi-service
.\target\release\rwpi.exe
```

Settings › Service › Install installs the RWPI service (one UAC prompt): it copies
`rwpi-service.exe` from next to `rwpi.exe` to `%ProgramFiles%\RWPI` and starts it
with Windows. From then on the UI finds it at startup, shows "Service" (green)
instead of "Administrator" in the toolbar, and gets what needs administrator
rights from it (memory of every process, network and disk use per process,
short-lived processes, GPU memory split). Without the service, or if it stops,
the UI does that itself, as far as its own rights allow. After rebuilding (build both
`rwpi-app` and `rwpi-service`), RWPI notices at startup that the installed service
is another build and offers to update it (one click and the UAC prompt); Settings ›
Service › Update does the same. The service also keeps the last hour of
regular chart readings, so charts have history when RWPI starts. Settings › Refresh ›
While RWPI is closed sets how often it samples them, plugged in (every 5 s by
default) and on battery (every 15 s), or turns it off. See [PROJECT.md](PROJECT.md), "The RWPI service".

For development, you can run the service without installing it. After building
both executables, run this in an administrator PowerShell window.

```powershell
.\target\release\rwpi-service.exe --console
```

Leave it running and start the app from a second, unelevated PowerShell window
in the repository root. The environment variable lets the UI find the console
service.

```powershell
$env:RWPI_SERVICE_CONSOLE = '1'
.\target\release\rwpi.exe
```

### Logs

`rwpi.exe` is a GUI-subsystem executable: launched from Explorer it opens no console window.
Launched from a terminal it attaches to that terminal and writes logs to stderr.
