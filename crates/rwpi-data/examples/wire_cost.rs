//! Compares encodings of what the helper sends the UI: takes live readings of
//! every per-application part (as the Applications pages ask for them) and times
//! encoding and decoding each with several formats. Run in a release build:
//!
//! ```sh
//! cargo run --release -p rwpi-provider --features rkyv --example wire_cost
//! ```

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rwpi_data::collectors::privileged::Host;
use rwpi_data::model::app_cpu::AppsCpu;
use rwpi_data::model::attribution::Attribution;
use rwpi_data::model::disk::AppsDisk;
use rwpi_data::model::gpu::{AppsGpu, GpuAllocation};
use rwpi_data::model::network::AppsNetwork;
use rwpi_data::model::npu::AppsNpu;
use rwpi_data::provider::apps::{self, AppPart, Control, PeriodData, Reading};
use rwpi_data::provider::channel;
use rwpi_data::provider::worker::Schedule;

const READINGS: usize = 5;
const REPEAT: u32 = 20;

/// A reading without its instant, for rkyv (which has no "skip with a default
/// function"); the same data the serde formats encode.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
struct Payload {
    cpu: Option<AppsCpu>,
    period: Option<PeriodData>,
    memory: Option<Attribution>,
    network: Option<AppsNetwork>,
    disk: Option<AppsDisk>,
    npu: Option<AppsNpu>,
    gpu: Option<AppsGpu>,
    gpu_memory: Option<Vec<GpuAllocation>>,
    reset: bool,
}

/// One format's figures for one reading.
#[derive(Default, Clone, Copy)]
struct Cost {
    bytes: usize,
    encode: Duration,
    decode: Duration,
}

const FORMATS: [&str; 7] = [
    "postcard (serde, varint)",
    "bincode 2 standard (serde, varint)",
    "bincode 2 legacy (serde, fixed-width)",
    "MessagePack (rmp-serde, compact)",
    "JSON (serde_json)",
    "rkyv: validated access, no decode",
    "rkyv: validated access + decode",
];

fn main() -> anyhow::Result<()> {
    let (tx, rx) = channel::channel();
    let control = Arc::new(Mutex::new(Control::default()));
    let worker = apps::spawn(control, tx, || Box::new(Host::new().client()));
    let every = Schedule::Every(Duration::from_secs(3));
    let _demands: Vec<_> = [
        AppPart::Cpu,
        AppPart::Period,
        AppPart::Memory,
        AppPart::Network,
        AppPart::Disk,
        AppPart::Gpu,
        AppPart::Npu,
        AppPart::GpuMemory,
    ]
    .into_iter()
    .map(|part| worker.demand(part as usize, every))
    .collect();
    println!(
        "elevated: {}; {READINGS} full readings, each encoded and decoded {REPEAT} times\n",
        rwpi_data::collectors::elevation::is_elevated()
    );
    let mut totals = [Cost::default(); FORMATS.len()];
    let mut errors: [Option<String>; FORMATS.len()] = Default::default();
    let mut taken = 0;
    while taken < READINGS {
        let Some(readings) = rx.recv_blocking() else {
            anyhow::bail!("the worker stopped");
        };
        for reading in readings {
            // The first pass has no period yet; only full readings compare.
            if reading.period.is_none() || reading.memory.is_none() {
                continue;
            }
            taken += 1;
            let costs = measure(reading);
            for (i, cost) in costs.into_iter().enumerate() {
                match cost {
                    Ok(cost) => {
                        totals[i].bytes += cost.bytes;
                        totals[i].encode += cost.encode;
                        totals[i].decode += cost.decode;
                    }
                    Err(e) => errors[i] = Some(e),
                }
            }
        }
    }
    println!("| Format | Size | Encode | Decode | Encode + decode |\n|---|---|---|---|---|");
    let n = READINGS as u32;
    for (i, name) in FORMATS.iter().enumerate() {
        if let Some(e) = &errors[i] {
            println!("| {name} | fails: {e} | | | |");
            continue;
        }
        let t = totals[i];
        let ms = |d: Duration| d.as_secs_f64() * 1e3 / f64::from(n);
        println!(
            "| {name} | {} KB | {:.2} ms | {:.2} ms | {:.2} ms |",
            (t.bytes / READINGS).div_ceil(1024),
            ms(t.encode),
            ms(t.decode),
            ms(t.encode + t.decode),
        );
    }
    Ok(())
}

/// Encodes and decodes `value` `REPEAT` times with `encode` and `decode`.
fn time<T, B: AsRef<[u8]>>(
    value: &T,
    encode: impl Fn(&T) -> Result<B, String>,
    decode: impl Fn(&[u8]) -> Result<(), String>,
) -> Result<Cost, String> {
    let start = Instant::now();
    let mut bytes = encode(value)?;
    for _ in 1..REPEAT {
        bytes = encode(value)?;
    }
    let encode = start.elapsed() / REPEAT;
    let start = Instant::now();
    for _ in 0..REPEAT {
        decode(bytes.as_ref())?;
    }
    Ok(Cost {
        bytes: bytes.as_ref().len(),
        encode,
        decode: start.elapsed() / REPEAT,
    })
}

fn measure(reading: Reading) -> Vec<Result<Cost, String>> {
    let e = |e: &dyn std::fmt::Display| e.to_string();
    let message = reading;
    let standard = bincode::config::standard();
    let legacy = bincode::config::legacy();
    let mut costs = vec![
        time(
            &message,
            |m| postcard::to_allocvec(m).map_err(|x| e(&x)),
            |b| {
                postcard::from_bytes::<Reading>(b)
                    .map(drop)
                    .map_err(|x| e(&x))
            },
        ),
        time(
            &message,
            |m| bincode::serde::encode_to_vec(m, standard).map_err(|x| e(&x)),
            |b| {
                bincode::serde::decode_from_slice::<Reading, _>(b, standard)
                    .map(drop)
                    .map_err(|x| e(&x))
            },
        ),
        time(
            &message,
            |m| bincode::serde::encode_to_vec(m, legacy).map_err(|x| e(&x)),
            |b| {
                bincode::serde::decode_from_slice::<Reading, _>(b, legacy)
                    .map(drop)
                    .map_err(|x| e(&x))
            },
        ),
        time(
            &message,
            |m| rmp_serde::to_vec(m).map_err(|x| e(&x)),
            |b| {
                rmp_serde::from_slice::<Reading>(b)
                    .map(drop)
                    .map_err(|x| e(&x))
            },
        ),
        time(
            &message,
            |m| serde_json::to_vec(m).map_err(|x| e(&x)),
            |b| {
                serde_json::from_slice::<Reading>(b)
                    .map(drop)
                    .map_err(|x| e(&x))
            },
        ),
    ];
    let r = message;
    let payload = Payload {
        cpu: r.cpu,
        period: r.period,
        memory: r.memory,
        network: r.network,
        disk: r.disk,
        npu: r.npu,
        gpu: r.gpu,
        gpu_memory: r.gpu_memory,
        reset: r.reset,
    };
    let encode = |p: &Payload| rkyv::to_bytes::<rkyv::rancor::Error>(p).map_err(|x| e(&x));
    // A pipe delivers bytes into an unaligned buffer; rkyv needs them aligned,
    // so the copy is part of its decoding.
    let aligned = |b: &[u8]| {
        let mut v = rkyv::util::AlignedVec::<16>::with_capacity(b.len());
        v.extend_from_slice(b);
        v
    };
    costs.push(time(&payload, encode, |b| {
        let v = aligned(b);
        rkyv::access::<ArchivedPayload, rkyv::rancor::Error>(&v)
            .map(drop)
            .map_err(|x| e(&x))
    }));
    costs.push(time(&payload, encode, |b| {
        let v = aligned(b);
        let archived =
            rkyv::access::<ArchivedPayload, rkyv::rancor::Error>(&v).map_err(|x| e(&x))?;
        rkyv::deserialize::<Payload, rkyv::rancor::Error>(archived)
            .map(drop)
            .map_err(|x| e(&x))
    }));
    costs
}
