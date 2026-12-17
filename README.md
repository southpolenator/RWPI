# RWPI – Rust Windows Performance Insights

Windows performance monitoring app written in Rust, with a GPUI front end.

## Layout

| Crate | Role |
|-------|------|
| `rwpi-data` | The data library: data model and computations (`model`), Windows data sources (`collectors`), worker threads (`provider`), the RWPI service's protocol (`service`) |
| `rwpi-service` | The RWPI service: makes the calls that need administrator rights for the UI |
| `rwpi-app` | GPUI application: window, views, reusable components, theme |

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

**Getting `E0658` for `drop_guard`?** The pinned `gpui-pre` 0.3.16 uses
[`std::mem::DropGuard`](https://doc.rust-lang.org/stable/std/mem/struct.DropGuard.html),
which became stable in Rust 1.100.0. If `rustc -Vv` still shows an older
compiler after the update, check `rustup show` for an override. You can select
the updated toolchain for just this command with
`cargo +stable run --release --locked -p rwpi-app`.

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
Service › Update does the same. The service also keeps the last hour of every
chart, so the charts are not empty when RWPI starts; Settings › Refresh ›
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
