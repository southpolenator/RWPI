# RWPI – Rust Windows Performance Insights

Windows performance monitoring app written in Rust, with a GPUI front end.

## Layout

| Crate | Role |
|-------|------|
| `rwpi-core` | Platform-independent data model and computations (grouping into applications, attribution, CPU use, histories) |
| `rwpi-collectors` | Windows data sources (PDH counters, process list, working sets, network adapters and sockets, disks and volumes, GPUs and NPUs, Bluetooth, ETW) |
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

The first build takes several minutes because GPUI is compiled from the Zed repository
(pinned to a fixed commit in `Cargo.toml`).

### Logs

`rwpi.exe` is a GUI-subsystem executable: launched from Explorer it opens no console window.
Launched from a terminal it attaches to that terminal and writes logs to stderr.
