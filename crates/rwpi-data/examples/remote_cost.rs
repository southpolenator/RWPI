//! For every data provider source, compares reading it directly through the
//! Windows API with getting the same value from another process:
//!
//! - **direct**: the collector call, as the provider's worker makes it, in steady
//!   state (samples 1–2 s apart, the first one dropped: it waits out a 200 ms
//!   rate span);
//! - **postcard + pipe**: the first helper protocol: encode, named pipe, decode into the
//!   `rwpi-core` types, acknowledgement;
//! - **rkyv + shared memory**: the service's protocol: encode, write into the
//!   receiver's section, announce it over the pipe, validated access in place
//!   (no decode), acknowledgement.
//!
//! The receiver is a copy of this program. Transfers are timed from before
//! encoding until the receiver's acknowledgement, the median of 50. Run in a
//! release build:
//!
//! ```sh
//! cargo run --release -p rwpi-provider --features rkyv --example remote_cost
//! ```

use std::process::{Child, Command};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use rwpi_data::collectors::app_cpu::AppCpuCollector;
use rwpi_data::collectors::app_disk::AppDiskCollector;
use rwpi_data::collectors::app_gpu::AppGpuCollector;
use rwpi_data::collectors::app_network::AppNetworkCollector;
use rwpi_data::collectors::app_npu::AppNpuCollector;
use rwpi_data::collectors::bluetooth::BluetoothCollector;
use rwpi_data::collectors::cpu::CpuCollector;
use rwpi_data::collectors::disk::DiskCollector;
use rwpi_data::collectors::gpu::GpuCollector;
use rwpi_data::collectors::memory::MemoryCollector;
use rwpi_data::collectors::network::NetworkCollector;
use rwpi_data::collectors::npu::NpuCollector;
use rwpi_data::collectors::working_set::WorkingSetCollector;
use rwpi_data::collectors::{pipe, shm};
use rwpi_data::model::app_cpu::AppsCpu;
use rwpi_data::model::attribution::{attribute, Attribution};
use rwpi_data::model::bluetooth::BluetoothUsage;
use rwpi_data::model::cpu::{CpuSample, CpuUsage};
use rwpi_data::model::disk::{AppsDisk, DiskSample, DiskUsage};
use rwpi_data::model::gpu::{AppsGpu, GpuUsage};
use rwpi_data::model::memory::{MemorySnapshot, MemoryUsage};
use rwpi_data::model::network::{AppsNetwork, NetworkSample, NetworkUsage};
use rwpi_data::model::npu::{AppsNpu, NpuUsage};
use rwpi_data::model::process_map::ProcessMap;
use rwpi_data::provider::apps::PeriodData;

const SYSTEM_SAMPLES: usize = 11;
const APP_PASSES: usize = 6;
const TRANSFERS: usize = 50;
const CAPACITY: usize = 32 << 20;
/// Tag bit of a message announcing data in the shared section.
const IN_SECTION: u8 = 0x80;
const STOP: u8 = 255;

/// Every source: its tag on the wire, name, and type. The receiver dispatches
/// on the tag.
macro_rules! sources {
    ($($tag:literal => $name:literal, $ty:ty;)*) => {
        /// Source names, by tag (tags are 0, 1, 2, … in order).
        const NAMES: &[&str] = &[$($name),*];

        fn decode_postcard(tag: u8, bytes: &[u8]) -> anyhow::Result<()> {
            match tag {
                $($tag => drop(postcard::from_bytes::<$ty>(bytes)?),)*
                _ => bail!("unknown tag {tag}"),
            }
            Ok(())
        }

        fn access_rkyv(tag: u8, bytes: &[u8]) -> anyhow::Result<()> {
            match tag {
                $($tag => {
                    rkyv::access::<rkyv::Archived<$ty>, rkyv::rancor::Error>(bytes)?;
                })*
                _ => bail!("unknown tag {tag}"),
            }
            Ok(())
        }
    };
}

sources! {
    0 => "CPU: loads and speeds", CpuUsage;
    1 => "CPU: full sample", CpuSample;
    2 => "RAM: usage counters", MemoryUsage;
    3 => "RAM: snapshot", MemorySnapshot;
    4 => "Network: throughput", NetworkUsage;
    5 => "Network: full sample", NetworkSample;
    6 => "Disk: activity", DiskUsage;
    7 => "Disk: full sample", DiskSample;
    8 => "GPU: use", GpuUsage;
    9 => "NPU: use", NpuUsage;
    10 => "Bluetooth: traffic", BluetoothUsage;
    11 => "Apps: CPU sample", AppsCpu;
    12 => "Apps: period (since clear)", PeriodData;
    13 => "Apps: memory scan + attribution", Attribution;
    14 => "Apps: network", AppsNetwork;
    15 => "Apps: disk", AppsDisk;
    16 => "Apps: GPU", AppsGpu;
    17 => "Apps: NPU", AppsNpu;
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--receive") {
        return receive(&args[1]);
    }
    let mut remote = Remote::start()?;
    println!(
        "elevated: {}\n",
        rwpi_data::collectors::elevation::is_elevated()
    );
    println!("| Source | Direct (Windows API) | Size postcard / rkyv | postcard + pipe | rkyv + shared memory | Remote ÷ direct (rkyv) |");
    println!("|---|---|---|---|---|---|");
    system_sources(&mut remote)?;
    app_sources(&mut remote)?;
    remote.stop()
}

/// Wall times of `SYSTEM_SAMPLES` calls 1 s apart, the first dropped.
#[derive(Default)]
struct Times(Vec<Duration>);

impl Times {
    fn time<T>(&mut self, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
        let start = Instant::now();
        let value = f()?;
        self.0.push(start.elapsed());
        Ok(value)
    }

    fn median(&self) -> Duration {
        let mut steady: Vec<Duration> = self.0.iter().skip(1).copied().collect();
        steady.sort();
        steady.get(steady.len() / 2).copied().unwrap_or_default()
    }
}

fn system_sources(remote: &mut Remote) -> anyhow::Result<()> {
    let mut cpu = CpuCollector::new()?;
    let mut cpu_full = CpuCollector::new()?;
    let mut memory = MemoryCollector::new()?;
    let mut memory_full = MemoryCollector::new()?;
    let mut network = NetworkCollector::new()?;
    let mut network_full = NetworkCollector::new()?;
    let mut disk = DiskCollector::new()?;
    let mut disk_full = DiskCollector::new()?;
    let gpus = rwpi_data::collectors::gpu::adapters();
    let mut gpu = (!gpus.is_empty()).then(|| GpuCollector::new(gpus));
    let npus = rwpi_data::collectors::npu::adapters();
    let mut npu = (!npus.is_empty()).then(|| NpuCollector::new(npus));
    let mut bluetooth = if rwpi_data::collectors::bluetooth::radios().is_empty() {
        None
    } else {
        BluetoothCollector::new().ok()
    };
    let mut t: [Times; 11] = Default::default();
    let mut last = None;
    for _ in 0..SYSTEM_SAMPLES {
        let values = (
            t[0].time(|| cpu.usage())?,
            t[1].time(|| cpu_full.sample())?,
            t[2].time(|| memory.usage())?,
            t[3].time(|| memory_full.snapshot())?,
            t[4].time(|| network.usage())?,
            t[5].time(|| network_full.sample())?,
            t[6].time(|| disk.usage())?,
            t[7].time(|| disk_full.sample())?,
            gpu.as_mut().map(|c| t[8].time(|| c.usage())).transpose()?,
            npu.as_mut().map(|c| t[9].time(|| c.usage())).transpose()?,
            bluetooth
                .as_mut()
                .map(|c| t[10].time(|| c.usage()))
                .transpose()?,
        );
        last = Some(values);
        std::thread::sleep(Duration::from_secs(1));
    }
    let v = last.context("no samples")?;
    remote.report(0, &t[0], &v.0)?;
    remote.report(1, &t[1], &v.1)?;
    remote.report(2, &t[2], &v.2)?;
    remote.report(3, &t[3], &v.3)?;
    remote.report(4, &t[4], &v.4)?;
    remote.report(5, &t[5], &v.5)?;
    remote.report(6, &t[6], &v.6)?;
    remote.report(7, &t[7], &v.7)?;
    match &v.8 {
        Some(value) => remote.report(8, &t[8], value)?,
        None => println!("| GPU: use | no GPU | | | | |"),
    }
    match &v.9 {
        Some(value) => remote.report(9, &t[9], value)?,
        None => println!("| NPU: use | no NPU | | | | |"),
    }
    match &v.10 {
        Some(value) => remote.report(10, &t[10], value)?,
        None => println!("| Bluetooth: traffic | no radio | | | | |"),
    }
    Ok(())
}

fn app_sources(remote: &mut Remote) -> anyhow::Result<()> {
    let gpus = rwpi_data::collectors::gpu::adapters();
    let npus = rwpi_data::collectors::npu::adapters();
    let mut map = ProcessMap::new();
    let mut cpu = AppCpuCollector::new()?;
    let mut network = AppNetworkCollector::new();
    let mut disk = AppDiskCollector::new();
    let mut gpu = AppGpuCollector::new(&gpus);
    let mut npu = AppNpuCollector::new(&npus);
    let mut scanner = WorkingSetCollector::new()?;
    let host = rwpi_data::collectors::privileged::Host::new();
    let mut p = host.client();
    let mut t: [Times; 7] = Default::default();
    let mut last = None;
    for _ in 0..APP_PASSES {
        network.prepare(&mut p);
        disk.prepare(&mut p);
        gpu.prepare();
        npu.prepare();
        let apps_cpu = t[0].time(|| cpu.sample(None, &mut map, &mut p))?;
        let period = t[1].time(|| {
            let (period_cpu, since) = cpu.period(&mut map).context("no period yet")?;
            Ok(PeriodData {
                network: network.period(&period_cpu, &mut p),
                disk: disk.period(&period_cpu, &mut p),
                npu: npu.period(&period_cpu),
                gpu: gpu.period(&period_cpu),
                cpu: period_cpu,
                since,
            })
        });
        let scan = t[2].time(|| {
            let scan = scanner.scan(&mut map)?;
            Ok(attribute(&scan, map.apps()))
        })?;
        let apps_network = t[3].time(|| network.sample(&apps_cpu, &mut p))?;
        let apps_disk = t[4].time(|| Ok(disk.sample(&apps_cpu, &mut p)))?;
        let apps_gpu = t[5].time(|| Ok(gpu.sample(&apps_cpu)))?;
        let apps_npu = t[6].time(|| Ok(npu.sample(&apps_cpu)))?;
        last = Some((
            apps_cpu,
            period.ok(),
            scan,
            apps_network,
            apps_disk,
            apps_gpu,
            apps_npu,
        ));
        std::thread::sleep(Duration::from_secs(2));
    }
    let v = last.context("no passes")?;
    remote.report(11, &t[0], &v.0)?;
    match &v.1 {
        Some(value) => remote.report(12, &t[1], value)?,
        None => println!("| Apps: period | no second reading | | | | |"),
    }
    remote.report(13, &t[2], &v.2)?;
    remote.report(14, &t[3], &v.3)?;
    match &v.4 {
        Some(value) => remote.report(15, &t[4], value)?,
        None => println!("| Apps: disk | needs elevation (trace) | | | | |"),
    }
    match &v.5 {
        Some(value) => remote.report(16, &t[5], value)?,
        None => println!("| Apps: GPU | no GPU | | | | |"),
    }
    match &v.6 {
        Some(value) => remote.report(17, &t[6], value)?,
        None => println!("| Apps: NPU | no NPU | | | | |"),
    }
    Ok(())
}

/// The receiving copy of this program, connected both ways.
struct Remote {
    child: Child,
    reader: pipe::Reader,
    writer: pipe::Writer,
    /// The receiver's section, as the service has one per client.
    shm: shm::Writer,
}

fn ms(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1e3;
    if ms < 0.1 {
        format!("{:.1} µs", ms * 1e3)
    } else {
        format!("{ms:.2} ms")
    }
}

fn median(mut times: Vec<Duration>) -> Duration {
    times.sort();
    times[times.len() / 2]
}

impl Remote {
    fn start() -> anyhow::Result<Self> {
        let name = format!("RWPI-remote-cost-{}", std::process::id());
        let pipe_name = format!(r"\\.\pipe\{name}");
        let mut listener = pipe::Listener::create(&pipe_name)?;
        let child = Command::new(std::env::current_exe()?)
            .args(["--receive", &name])
            .spawn()
            .context("cannot start the receiver")?;
        let mut connection = listener.accept()?.context("the receiver left")?;
        // As the service does: a section only the receiver may read.
        let shm = shm::Writer::create(CAPACITY)?;
        let handle = shm.share_with(connection.pid)?;
        connection.writer.write(&handle.to_le_bytes())?;
        Ok(Self {
            child,
            reader: connection.reader,
            writer: connection.writer,
            shm,
        })
    }

    /// Transfers `value` both ways and prints its row.
    fn report<T>(&mut self, tag: u8, direct: &Times, value: &T) -> anyhow::Result<()>
    where
        T: serde::Serialize
            + for<'a> rkyv::Serialize<
                rkyv::api::high::HighSerializer<
                    rkyv::util::AlignedVec,
                    rkyv::ser::allocator::ArenaHandle<'a>,
                    rkyv::rancor::Error,
                >,
            >,
    {
        let (mut by_pipe, mut by_shm) = (Vec::new(), Vec::new());
        let (mut postcard_size, mut rkyv_size) = (0, 0);
        for _ in 0..TRANSFERS {
            let start = Instant::now();
            let mut bytes = vec![tag];
            bytes.extend_from_slice(&postcard::to_allocvec(value)?);
            postcard_size = bytes.len() - 1;
            self.writer.write(&bytes)?;
            self.reader.read()?.context("no acknowledgement")?;
            by_pipe.push(start.elapsed());

            // The service's way: into the section, announced over the pipe.
            let start = Instant::now();
            let archived = rkyv::to_bytes::<rkyv::rancor::Error>(value)?;
            rkyv_size = archived.len();
            let len = self.shm.write(&[&archived])?;
            let mut announce = vec![tag | IN_SECTION];
            announce.extend_from_slice(&(len as u64).to_le_bytes());
            self.writer.write(&announce)?;
            self.reader.read()?.context("no acknowledgement")?;
            by_shm.push(start.elapsed());
        }
        let (direct, by_pipe, by_shm) = (direct.median(), median(by_pipe), median(by_shm));
        println!(
            "| {} | {} | {} / {} KB | {} | {} | {:.2}× |",
            NAMES[tag as usize],
            ms(direct),
            postcard_size.div_ceil(1024),
            rkyv_size.div_ceil(1024),
            ms(by_pipe),
            ms(by_shm),
            by_shm.as_secs_f64() / direct.as_secs_f64(),
        );
        Ok(())
    }

    fn stop(mut self) -> anyhow::Result<()> {
        self.writer.write(&[STOP])?;
        let status = self.child.wait()?;
        if !status.success() {
            bail!("the receiver failed: {status}");
        }
        Ok(())
    }
}

/// The receiver: decodes what comes over the pipe, accesses in place what is
/// announced in the section, and acknowledges each.
fn receive(name: &str) -> anyhow::Result<()> {
    let (mut reader, mut writer, _) =
        pipe::connect(&format!(r"\\.\pipe\{name}"))?.context("no sender")?;
    let handle = reader.read()?.context("no section")?;
    let handle = u64::from_le_bytes(handle.try_into().context("not a handle")?);
    let shm = shm::Reader::open(handle, CAPACITY)?;
    loop {
        let message = reader.read()?.context("the sender left")?;
        let (&tag, body) = message.split_first().context("empty message")?;
        if tag == STOP {
            return Ok(());
        }
        if tag & IN_SECTION != 0 {
            let len = u64::from_le_bytes(body.try_into().context("not a length")?);
            access_rkyv(tag & !IN_SECTION, shm.read(len as usize)?)?;
        } else {
            decode_postcard(tag, body)?;
        }
        writer.write(&[1])?;
    }
}
