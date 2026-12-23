//! End-to-end check of GPU use per process against helper processes that use
//! known amounts of GPU memory and GPU time, through Direct3D 11 on the default
//! GPU:
//!
//! - `idle`: a device and nothing else, the baseline every other helper is
//!   compared with (a device costs some memory of its own);
//! - `private`: a buffer of `SIZE` bytes, cleared so it is committed;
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
//! With elevation or the service, also check the allocation trace. Pass
//! `--trace` to request it directly with Performance Log Users rights.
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
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Child, Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, ensure, Context, Result};
    use rwpi_data::collectors::app_cpu::AppCpuCollector;
    use rwpi_data::collectors::app_gpu::AppGpuCollector;
    use rwpi_data::collectors::graphics::DeviceMemory;
    use rwpi_data::collectors::process_history::ProcessHistoryCollector;
    use rwpi_data::model::gpu::GpuProcess;
    use rwpi_data::model::process_history::Window;
    use rwpi_data::model::process_map::ProcessMap;
    use rwpi_data::service::history::ProcessHistory;
    use windows::core::{Interface, HSTRING};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Buffer, ID3D11Device, ID3D11Device1, ID3D11DeviceContext,
        ID3D11Query, ID3D11Texture2D, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
        D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_CREATE_DEVICE_FLAG, D3D11_QUERY_DESC,
        D3D11_QUERY_EVENT, D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_RESOURCE_MISC_SHARED,
        D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC,
        D3D11_USAGE_DEFAULT,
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
    // Use smaller scratch textures for the copy workload so it doesn't
    // evict the allocations being measured on a GPU under memory pressure.
    const COPY_SCALE: u32 = 8;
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
            _ => run(args.iter().any(|arg| arg == "--trace")),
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

    // Clear resources on the GPU. Uploading initial data can leave large
    // staging allocations in the driver, which the allocation trace counts too.
    fn texture(
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        height: u32,
        misc: u32,
        fill: f32,
    ) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: TEXTURE_WIDTH,
            Height: height,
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
        let mut texture = None;
        let mut view = None;
        // SAFETY: valid out-pointers and a render target on the context's device.
        unsafe {
            device.CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture.context("no texture")?;
            device.CreateRenderTargetView(&texture, None, Some(&mut view))?;
            context.ClearRenderTargetView(&view.context("no render target view")?, &[fill; 4]);
            Ok(texture)
        }
    }

    fn buffer(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<ID3D11Buffer> {
        let desc = D3D11_BUFFER_DESC {
            ByteWidth: SIZE as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
            StructureByteStride: 16,
        };
        let mut buffer = None;
        let mut view = None;
        // SAFETY: valid out-pointers and a structured buffer on the context's device.
        unsafe {
            device.CreateBuffer(&desc, None, Some(&mut buffer))?;
            let buffer = buffer.context("no buffer")?;
            device.CreateUnorderedAccessView(&buffer, None, Some(&mut view))?;
            context
                .ClearUnorderedAccessViewUint(&view.context("no unordered access view")?, &[7; 4]);
            Ok(buffer)
        }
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
            "private" => keep.push(buffer(&device, &context)?.cast()?),
            "share-create" => {
                let misc =
                    (D3D11_RESOURCE_MISC_SHARED.0 | D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0) as u32;
                let shared = texture(&device, &context, TEXTURE_HEIGHT, misc, 0.5)?;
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
            "busy" => {
                let height = TEXTURE_HEIGHT / COPY_SCALE;
                let source = texture(&device, &context, height, 0, 0.75)?;
                // A uniform clear can be copied as metadata on some adapters.
                // Give only the busy helper real pixels to copy. The memory
                // checks on the other helpers must stay free of staging buffers.
                let pixels = (0..TEXTURE_WIDTH)
                    .map(|x| x.wrapping_mul(0x9e37_79b9))
                    .collect::<Vec<_>>()
                    .repeat(height as usize);
                // SAFETY: source is a single RGBA8 subresource. The buffer
                // covers all rows at the given pitch and lives through the call.
                unsafe {
                    context.UpdateSubresource(
                        &source,
                        0,
                        None,
                        pixels.as_ptr().cast(),
                        TEXTURE_WIDTH * 4,
                        0,
                    );
                }
                busy = Some((texture(&device, &context, height, 0, 0.25)?, source))
            }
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
                    // Batch the copies so polling for completion doesn't leave
                    // a fast GPU idle for most of the measurement interval.
                    for _ in 0..16 * COPY_SCALE {
                        // SAFETY: both textures belong to this device.
                        unsafe {
                            context.CopyResource(a, b);
                            context.CopyResource(b, a);
                        }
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

    /// The graphics kernel's replay of its allocations names the shared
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
        let mut collector = rwpi_data::collectors::gpu::GpuCollector::new(vec![gpu.clone()]);
        let mut resident_bytes = || -> Result<u64> {
            let usage = collector.usage()?;
            let sample = usage
                .gpus
                .iter()
                .find(|u| u.id == gpu.id)
                .context("GPU disappeared")?;
            Ok(sample.dedicated + sample.shared)
        };
        let before = resident_bytes()?;
        let started = Instant::now();
        let allocations = if privileged.elevated() {
            privileged.gpu_allocations()?
        } else {
            rwpi_data::collectors::graphics::allocations()?
        };
        let elapsed = started.elapsed();
        let after = resident_bytes()?;
        let on_gpu: Vec<_> = allocations.iter().filter(|a| a.adapter == gpu.id).collect();
        let total: u64 = on_gpu.iter().map(|a| a.size).sum();
        let resident = on_gpu.iter().filter(|a| a.resident).count();
        let shared = on_gpu.iter().filter(|a| a.users.len() > 1).count();
        println!(
            "allocation trace ({:.1} s): {} allocations in all, {} on this GPU ({}, {} \
             resident, {} used by several processes)",
            elapsed.as_secs_f64(),
            allocations.len(),
            on_gpu.len(),
            mib(total),
            resident,
            shared
        );
        // Allocation replay and the adapter counters are not atomic. Allow for
        // changes during capture and a small difference at the boundaries.
        let resident_shares = split(&allocations, |a| a.adapter == gpu.id && a.resident);
        let attributed: u64 = resident_shares.values().map(|s| s.fair).sum();
        let tolerance = TOLERANCE.max(before.max(after) * 3 / 100);
        let range = before.min(after).saturating_sub(tolerance)..=before.max(after) + tolerance;
        check(
            range.contains(&attributed),
            format!(
                "resident fair shares {}, adapter dedicated + shared {} before, {} after",
                mib(attributed),
                mib(before),
                mib(after)
            ),
            failures,
        );
        let shares = split(&allocations, |a| a.adapter == gpu.id);
        let of = |h: &Helper| shares.get(&h.pid).copied().unwrap_or_default();
        let resident_of = |h: &Helper| resident_shares.get(&h.pid).map_or(0, |s| s.fair);
        let base = of(idle);
        let over = |s: GpuMemoryShare, f: fn(GpuMemoryShare) -> u64| f(s).saturating_sub(f(base));
        for (label, helper, fair, full, owned) in [
            ("private buffer", private, SIZE, SIZE, SIZE),
            ("shared texture, creator", creator, SIZE / 2, SIZE, SIZE),
            ("shared texture, opener", opener, SIZE / 2, SIZE, 0),
        ] {
            let s = of(helper);
            let got_resident = resident_of(helper).saturating_sub(resident_of(idle));
            let (got_fair, got_full, got_owned) = (
                over(s, |s| s.fair),
                over(s, |s| s.full),
                over(s, |s| s.owned),
            );
            check(
                got_resident.abs_diff(fair) <= TOLERANCE
                    && got_fair.abs_diff(fair) <= TOLERANCE
                    && got_full.abs_diff(full) <= TOLERANCE
                    && got_owned.abs_diff(owned) <= TOLERANCE,
                format!(
                    "{label}: fair resident {}, allocated {} (expected {} each), full {} ({}), owned {} ({})",
                    mib(got_resident),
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
        if gpu.integrated {
            let mut scan = privileged.scan(&Default::default())?;
            scan.add_device_allocations(&allocations, &[gpu.id], &[]);
            for helper in [creator, opener] {
                let p = scan
                    .processes
                    .iter()
                    .find(|p| p.pid == helper.pid)
                    .context("shared texture helper missing from memory scan")?;
                let exclusive = resident_shares
                    .get(&p.pid)
                    .context("missing texture user")?
                    .exclusive;
                let released = p.freed_if_ended() - p.usage.private_total() - p.exclusive_shared;
                check(
                    released <= exclusive && p.usage.device == resident_of(helper),
                    format!(
                        "shared texture: device {}, exclusive {}, added to Freed {}",
                        mib(p.usage.device),
                        mib(exclusive),
                        mib(released)
                    ),
                    failures,
                );
            }
        }
        // For information: per adapter, what the trace says is allocated and
        // resident against what the kernel's statistics say is resident.
        let mut adapters: Vec<u64> = allocations.iter().map(|a| a.adapter).collect();
        adapters.sort_unstable();
        adapters.dedup();
        println!(
            "  per adapter (trace: allocated / resident; statistics: shared system RAM only):"
        );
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
        let mut top: Vec<_> = shares.iter().collect();
        top.sort_by_key(|(_, s)| std::cmp::Reverse(s.full));
        println!("  largest users (fair / full / owned | resident fair | Windows' shared usage):");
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

    fn run(trace: bool) -> Result<()> {
        let gpus = rwpi_data::collectors::gpu::adapters();
        if gpus.is_empty() {
            println!("gpu_usage: skipped, no GPU");
            return Ok(());
        }
        let name = format!("Local\\RWPI-gpu-test-{}", std::process::id());
        let idle = start("idle", &name)?;
        let private = start("private", &name)?;
        let creator = start("share-create", &name)?;
        let opener = start("share-open", &name)?;
        let busy = start("busy", &name)?;
        let mut failures = 0;

        // Use the same sample for memory and running time.
        let mut map = ProcessMap::new();
        let mut cpu = AppCpuCollector::new()?;
        let mut collector = AppGpuCollector::new(&gpus);
        let mut privileged = rwpi_data::service::source::privileged_for_tests()?;
        let first = cpu.sample(None, &mut map, privileged.as_mut())?;
        collector.sample(&first).context("initial GPU sample")?;
        let mut recorder = ProcessHistoryCollector::default();
        let mut history = ProcessHistory::default();
        let interval = Duration::from_secs(1);
        // Match the service's start-to-start interval. Sleeping a full second
        // after a cold scan can turn the second sample into a history gap.
        let started = Instant::now();
        history.push(recorder.sample(interval)?, Window::Five);
        std::thread::sleep(interval.saturating_sub(started.elapsed()));
        history.push(recorder.sample(interval)?, Window::Five);
        let second = cpu.sample(None, &mut map, privileged.as_mut())?;
        let apps = collector.sample(&second).context("GPU use per process")?;
        let recorded = |h: &Helper| {
            let id = apps.processes.keys().find(|id| id.pid == h.pid)?;
            history.points(&[*id], false, None).last()?.usage
        };
        let usage = |h: &Helper| {
            apps.processes
                .iter()
                .find(|(id, _)| id.pid == h.pid)
                .map(|(_, u)| u)
                .with_context(|| format!("no GPU counters for helper {}", h.pid))
        };
        // The default D3D11 adapter need not be the first one DXCore listed.
        let (engine, busy_share) = apps
            .busiest(usage(&busy)?)
            .context("no GPU work charged to busy helper")?;
        let gpu = &gpus[apps.engines[engine].gpu];
        let idle_usage = usage(&idle)?;
        let idle_share = apps.busiest(idle_usage).map_or(0., |(_, share)| share);
        println!("GPU: {}", gpu.name);
        let memory = |u: &GpuProcess| {
            if gpu.integrated {
                u.shared
            } else {
                u.dedicated
            }
        };
        let base = memory(idle_usage);
        println!(
            "memory per process ({} usage), idle helper {}:",
            if gpu.integrated {
                "shared"
            } else {
                "dedicated"
            },
            mib(base)
        );
        for (label, helper) in [
            ("private buffer", &private),
            ("shared texture, creator", &creator),
            ("shared texture, opener (counted again)", &opener),
        ] {
            let extra = memory(usage(helper)?).saturating_sub(base);
            let bytes = recorded(helper)
                .and_then(|u| u.gpu_memory)
                .context("GPU memory history")?;
            let retained = bytes[usize::from(gpu.integrated)].saturating_sub(base);
            check(
                retained.abs_diff(SIZE) <= TOLERANCE,
                format!("history {label}: {} over idle", mib(retained)),
                &mut failures,
            );
            check(
                extra.abs_diff(SIZE) <= TOLERANCE,
                format!("{label}: {} over idle, expected {}", mib(extra), mib(SIZE)),
                &mut failures,
            );
        }

        println!(
            "running time over {:.1} s (busiest engine's share):",
            apps.interval.as_secs_f64()
        );
        check(
            busy_share >= BUSY_SHARE,
            format!("busy helper: {:.1}%", busy_share * 100.),
            &mut failures,
        );
        let gpu_percent = recorded(&busy)
            .and_then(|u| u.rates?.gpu)
            .context("GPU history")?;
        check(
            gpu_percent >= BUSY_SHARE * 100.,
            format!("history busy helper: {gpu_percent:.1}%"),
            &mut failures,
        );
        check(
            idle_share <= IDLE_SHARE,
            format!("idle helper: {:.1}%", idle_share * 100.),
            &mut failures,
        );

        if privileged.elevated() || trace {
            check_split(
                privileged.as_mut(),
                gpu,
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
