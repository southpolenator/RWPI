//! End-to-end check of GPU use per process against helper processes that use
//! known amounts of GPU memory and GPU time, through Direct3D 11 on the default
//! GPU:
//!
//! - `idle`: a device and nothing else, the baseline every other helper is
//!   compared with (a device costs some memory of its own);
//! - `private`: a buffer of `SIZE` bytes, uploaded so it is committed;
//! - `share-create` / `share-open`: a texture of `SIZE` bytes that the first
//!   creates and shares by name, and the second opens: one allocation used by two
//!   processes, as a window's contents are used by its application and the window
//!   manager;
//! - `busy`: copies between two textures for the whole run, so a GPU engine is
//!   busy for that process.
//!
//! Unelevated, the per-process figures Windows reports (and RWPI shows) are
//! checked: memory over the idle helper, where a shared allocation counts in full
//! for each process that uses it, and running time charged to the busy helper.
//!
//! Runs without the libtest harness (`harness = false`): the binary is the runner
//! and, with arguments, a helper.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    imp::main()
}

#[cfg(not(windows))]
fn main() {
    println!("gpu_usage: skipped, GPU statistics are Windows-only");
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, ensure, Context, Result};
    use rwpi_data::collectors::app_cpu::AppCpuCollector;
    use rwpi_data::collectors::app_gpu::AppGpuCollector;
    use rwpi_data::collectors::graphics::DeviceMemory;
    use rwpi_data::model::process_map::{ProcessId, ProcessMap};
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11Device1, ID3D11DeviceContext,
        ID3D11Query, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_CREATE_DEVICE_FLAG, D3D11_QUERY_DESC,
        D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_SHARED, D3D11_RESOURCE_MISC_SHARED_NTHANDLE,
        D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        IDXGIResource1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE,
    };

    const MIB: u64 = 1 << 20;
    /// Size of the private buffer and of the shared texture: 4096 × 8192 × 4 bytes.
    const SIZE: u64 = 128 * MIB;
    const TEXTURE_WIDTH: u32 = 8192;
    const TEXTURE_HEIGHT: u32 = 4096;
    /// Allowed difference between measured and expected memory: drivers round
    /// allocations up and a device's own allocations vary a little.
    const TOLERANCE: u64 = 8 * MIB;
    /// Least share of the time the busy helper must have kept an engine busy.
    const BUSY_SHARE: f64 = 0.2;
    /// Most an idle helper may show.
    const IDLE_SHARE: f64 = 0.01;
    const ENV_NAME: &str = "RWPI_GPU_TEST_NAME";

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let result = match args.first().map(String::as_str) {
            Some("helper") => helper(&args[1..]),
            _ => run(),
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("gpu_usage: FAILED: {e:#}");
                ExitCode::FAILURE
            }
        }
    }

    // ---- helpers -------------------------------------------------------------

    fn device() -> Result<(ID3D11Device, ID3D11DeviceContext)> {
        let mut device = None;
        let mut context = None;
        // SAFETY: valid out-pointers; the default adapter.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .context("D3D11CreateDevice")?;
        Ok((device.context("no device")?, context.context("no context")?))
    }

    /// Waits until the GPU has done everything submitted so far.
    fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<()> {
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query: Option<ID3D11Query> = None;
        // SAFETY: valid description and out-pointer.
        unsafe { device.CreateQuery(&desc, Some(&mut query)) }?;
        let query = query.context("no query")?;
        // SAFETY: the query and context belong to one device.
        unsafe {
            context.End(&query);
            context.Flush();
            let mut done = 0i32;
            while context
                .GetData(
                    &query,
                    Some(std::ptr::from_mut(&mut done).cast()),
                    size_of::<i32>() as u32,
                    0,
                )
                .is_err()
                || done == 0
            {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        Ok(())
    }

    fn texture(device: &ID3D11Device, misc: u32, fill: u8) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: TEXTURE_WIDTH,
            Height: TEXTURE_HEIGHT,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc,
        };
        let data = vec![fill; SIZE as usize];
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            SysMemPitch: TEXTURE_WIDTH * 4,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        // SAFETY: valid description, initial data of the texture's size.
        unsafe { device.CreateTexture2D(&desc, Some(&initial), Some(&mut texture)) }
            .context("CreateTexture2D")?;
        texture.context("no texture")
    }

    fn buffer(device: &ID3D11Device) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: SIZE as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let data = vec![7u8; SIZE as usize];
        let initial = D3D11_SUBRESOURCE_DATA {
            pSysMem: data.as_ptr().cast(),
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut buffer = None;
        // SAFETY: valid description, initial data of the buffer's size.
        unsafe { device.CreateBuffer(&desc, Some(&initial), Some(&mut buffer)) }
            .context("CreateBuffer")?;
        buffer.context("no buffer")
    }

    /// Runs as a helper: sets up what `role` says, prints "ready", and holds it
    /// until stdin closes (the `busy` helper keeps the GPU busy meanwhile).
    fn helper(args: &[String]) -> Result<()> {
        let role = args.first().context("helper role")?.as_str();
        let name = HSTRING::from(std::env::var(ENV_NAME).unwrap_or_default());
        let (device, context) = device()?;
        // Held until the helper ends.
        let mut keep: Vec<windows::core::IUnknown> = Vec::new();
        let mut busy: Option<(ID3D11Texture2D, ID3D11Texture2D)> = None;
        match role {
            "idle" => {}
            "private" => keep.push(buffer(&device)?.cast()?),
            "share-create" => {
                let misc =
                    (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
                let shared = texture(&device, misc, 3)?;
                let resource: IDXGIResource1 = shared.cast()?;
                // SAFETY: a shareable resource; the name outlives the call.
                let handle = unsafe {
                    resource.CreateSharedHandle(
                        None,
                        DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                        &name,
                    )
                }
                .context("CreateSharedHandle")?;
                // The handle keeps the name alive; it is closed with the process.
                let _ = handle;
                keep.push(shared.cast()?);
            }
            "share-open" => {
                let device1: ID3D11Device1 = device.cast()?;
                // SAFETY: the name is valid; the creator made it before this
                // helper started.
                let opened: ID3D11Texture2D = unsafe {
                    device1.OpenSharedResourceByName(
                        &name,
                        DXGI_SHARED_RESOURCE_READ.0 | DXGI_SHARED_RESOURCE_WRITE.0,
                    )
                }
                .context("OpenSharedResourceByName")?;
                keep.push(opened.cast()?);
            }
            "busy" => busy = Some((texture(&device, 0, 1)?, texture(&device, 0, 2)?)),
            other => bail!("unknown helper role {other}"),
        }
        finish(&device, &context)?;
        println!("ready {}", std::process::id());
        std::io::stdout().flush()?;

        // Hold until the runner closes stdin; busy meanwhile if asked.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_to_end(&mut Vec::new());
            let _ = tx.send(());
        });
        while rx.try_recv().is_err() {
            match &busy {
                Some((a, b)) => {
                    // SAFETY: both textures belong to this device.
                    unsafe {
                        context.CopyResource(a, b);
                        context.CopyResource(b, a);
                    }
                    finish(&device, &context)?;
                }
                None => std::thread::sleep(Duration::from_millis(50)),
            }
        }
        drop(keep);
        Ok(())
    }

    // ---- runner --------------------------------------------------------------

    struct Helper {
        child: Child,
        pid: u32,
    }

    fn start(role: &str, name: &str) -> Result<Helper> {
        let exe = std::env::current_exe()?;
        let mut child = Command::new(exe)
            .args(["helper", role])
            .env(ENV_NAME, name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .with_context(|| format!("starting helper {role}"))?;
        let stdout = child.stdout.take().context("helper stdout")?;
        let mut line = String::new();
        BufReader::new(stdout).read_line(&mut line)?;
        let pid = line
            .strip_prefix("ready ")
            .and_then(|p| p.trim().parse().ok())
            .with_context(|| format!("helper {role} did not get ready: {line:?}"))?;
        Ok(Helper { child, pid })
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            drop(self.child.stdin.take());
            let _ = self.child.wait();
        }
    }

    fn mib(bytes: u64) -> String {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    }

    fn check(ok: bool, what: String, failures: &mut usize) {
        println!("  {}  {what}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            *failures += 1;
        }
    }

    /// Elevated: the graphics kernel's replay of its allocations names the shared
    /// texture once, with both processes as users, so it is split between them;
    /// the private buffer is its helper's alone.
    fn check_split(
        privileged: &mut dyn rwpi_data::collectors::privileged::Privileged,
        gpu: &rwpi_data::model::gpu::GpuInfo,
        idle: &Helper,
        private: &Helper,
        creator: &Helper,
        opener: &Helper,
        failures: &mut usize,
    ) -> Result<()> {
        use rwpi_data::model::gpu::{split, GpuMemoryShare};
        let started = Instant::now();
        let allocations = privileged.gpu_allocations()?;
        let on_gpu: Vec<_> = allocations.iter().filter(|a| a.adapter == gpu.id).collect();
        let total: u64 = on_gpu.iter().map(|a| a.size).sum();
        let resident = on_gpu.iter().filter(|a| a.resident).count();
        let shared = on_gpu.iter().filter(|a| a.users.len() > 1).count();
        println!(
            "allocation trace ({:.1} s): {} allocations in all, {} on this GPU ({}, {} \
             resident, {} used by several processes)",
            started.elapsed().as_secs_f64(),
            allocations.len(),
            on_gpu.len(),
            mib(total),
            resident,
            shared
        );
        let shares = split(&allocations, |a| a.adapter == gpu.id);
        let of = |h: &Helper| shares.get(&h.pid).copied().unwrap_or_default();
        let base = of(idle);
        let over = |s: GpuMemoryShare, f: fn(GpuMemoryShare) -> u64| f(s).saturating_sub(f(base));
        for (label, helper, fair, full, owned) in [
            ("private buffer", private, SIZE, SIZE, SIZE),
            ("shared texture, creator", creator, SIZE / 2, SIZE, SIZE),
            ("shared texture, opener", opener, SIZE / 2, SIZE, 0),
        ] {
            let s = of(helper);
            let (got_fair, got_full, got_owned) = (
                over(s, |s| s.fair),
                over(s, |s| s.full),
                over(s, |s| s.owned),
            );
            check(
                got_fair.abs_diff(fair) <= TOLERANCE
                    && got_full.abs_diff(full) <= TOLERANCE
                    && got_owned.abs_diff(owned) <= TOLERANCE,
                format!(
                    "{label}: fair {} (expected {}), full {} ({}), owned {} ({})",
                    mib(got_fair),
                    mib(fair),
                    mib(got_full),
                    mib(full),
                    mib(got_owned),
                    mib(owned)
                ),
                failures,
            );
        }
        // For information: per adapter, what the trace says is allocated and
        // resident against what the kernel's statistics say is resident.
        let mut adapters: Vec<u64> = allocations.iter().map(|a| a.adapter).collect();
        adapters.sort_unstable();
        adapters.dedup();
        println!("  per adapter (trace: allocated / flagged resident; statistics: resident):");
        for adapter in adapters {
            let of: Vec<_> = allocations
                .iter()
                .filter(|a| a.adapter == adapter)
                .collect();
            let allocated: u64 = of.iter().map(|a| a.size).sum();
            let resident: u64 = of.iter().filter(|a| a.resident).map(|a| a.size).sum();
            let statistics = rwpi_data::collectors::graphics::ram_resident(&[adapter])
                .map_or_else(|_| "?".into(), mib);
            println!(
                "    {adapter:#x}: {} allocations, {} / {}; statistics {statistics}",
                of.len(),
                mib(allocated),
                mib(resident),
            );
        }
        // For information: the processes using the most, fair against full and
        // against Windows' per-process counter.
        let ids = [gpu.id];
        let counter = DeviceMemory::new(&ids)?.by_pid()?;
        let resident_shares = split(&allocations, |a| a.adapter == gpu.id && a.resident);
        let mut top: Vec<_> = shares.iter().collect();
        top.sort_by_key(|(_, s)| std::cmp::Reverse(s.full));
        println!("  largest users (fair / full / owned | resident fair | Windows' counter):");
        for (pid, s) in top.into_iter().take(8) {
            println!(
                "    pid {pid:6}: {} / {} / {} | {} | {}",
                mib(s.fair),
                mib(s.full),
                mib(s.owned),
                mib(resident_shares.get(pid).map_or(0, |r| r.fair)),
                mib(counter.get(pid).copied().unwrap_or(0)),
            );
        }
        Ok(())
    }

    fn run() -> Result<()> {
        let gpus = rwpi_data::collectors::gpu::adapters();
        if gpus.is_empty() {
            println!("gpu_usage: skipped, no GPU");
            return Ok(());
        }
        println!("GPU: {}", gpus[0].name);
        let name = format!("Local\\RWPI-gpu-test-{}", std::process::id());
        let idle = start("idle", &name)?;
        let private = start("private", &name)?;
        let creator = start("share-create", &name)?;
        let opener = start("share-open", &name)?;
        let busy = start("busy", &name)?;
        let mut failures = 0;

        // Memory: as Windows reports it per process (what RWPI shows).
        let ids: Vec<u64> = gpus.iter().map(|g| g.id).collect();
        let memory: HashMap<u32, u64> = DeviceMemory::new(&ids)?.by_pid()?;
        let of = |h: &Helper| memory.get(&h.pid).copied().unwrap_or(0);
        let base = of(&idle);
        println!(
            "memory per process (shared usage), idle helper {}:",
            mib(base)
        );
        for (label, helper, expected) in [
            ("private buffer", &private, SIZE),
            ("shared texture, creator", &creator, SIZE),
            ("shared texture, opener (counted again)", &opener, SIZE),
        ] {
            let extra = of(helper).saturating_sub(base);
            check(
                extra.abs_diff(expected) <= TOLERANCE,
                format!(
                    "{label}: {} over idle, expected {}",
                    mib(extra),
                    mib(expected)
                ),
                &mut failures,
            );
        }

        // Running time: the busy helper keeps an engine busy, the idle one none.
        let mut map = ProcessMap::new();
        let mut cpu = AppCpuCollector::new()?;
        let mut gpu = AppGpuCollector::new(&gpus);
        let mut privileged = rwpi_data::service::source::privileged_for_tests()?;
        let first = cpu.sample(None, &mut map, privileged.as_mut())?;
        gpu.sample(&first);
        let started = Instant::now();
        std::thread::sleep(Duration::from_secs(1));
        let second = cpu.sample(None, &mut map, privileged.as_mut())?;
        let apps = gpu.sample(&second).context("GPU use per process")?;
        let share = |h: &Helper| {
            second
                .processes
                .iter()
                .find(|p| p.pid == h.pid)
                .map(|p| ProcessId {
                    pid: p.pid,
                    create_time: p.create_time,
                })
                .and_then(|id| apps.processes.get(&id))
                .and_then(|u| apps.busiest(u))
                .map_or(0., |(_, share)| share)
        };
        println!(
            "running time over {:.1} s (busiest engine's share):",
            started.elapsed().as_secs_f64()
        );
        check(
            share(&busy) >= BUSY_SHARE,
            format!("busy helper: {:.1}%", share(&busy) * 100.),
            &mut failures,
        );
        check(
            share(&idle) <= IDLE_SHARE,
            format!("idle helper: {:.1}%", share(&idle) * 100.),
            &mut failures,
        );

        if privileged.elevated() {
            check_split(
                privileged.as_mut(),
                &gpus[0],
                &idle,
                &private,
                &creator,
                &opener,
                &mut failures,
            )?;
        } else {
            println!("not elevated: the split of shared allocations (event trace) is not checked");
        }

        drop((idle, private, creator, opener, busy));
        ensure!(failures == 0, "{failures} checks failed");
        println!("gpu_usage: all checks passed");
        Ok(())
    }
}
