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

Requires a Rust toolchain (`rustup`) and the Visual Studio C++ build tools.

```sh
cargo run --release -p rwpi-app
```

Run and profile the release build; debug builds are much slower and only meant for
debugging.

### The RWPI service: elevated data without running the UI as administrator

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
chart, so the charts are not empty when RWPI starts; Settings › Service ›
Background refresh sets how often it samples them, plugged in (every 5 s by
default) and on battery (every 15 s), or turns it off. See [PROJECT.md](PROJECT.md), "The RWPI service".

While developing, the service can also run from a console:

```sh
cargo build --release -p rwpi-app -p rwpi-service
target/release/rwpi-service.exe     # in an administrator terminal
RWPI_SERVICE_CONSOLE=1 target/release/rwpi.exe
```

The UI uses a service it did not find installed only with `RWPI_SERVICE_CONSOLE`
set.

The first build takes several minutes because GPUI is compiled from the Zed repository
(pinned to a fixed commit in `Cargo.toml`).

### Logs

`rwpi.exe` is a GUI-subsystem executable: launched from Explorer it opens no console window.
Launched from a terminal it attaches to that terminal and writes logs to stderr.
