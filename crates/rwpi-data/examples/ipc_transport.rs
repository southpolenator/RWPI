//! Compares ways of moving the helper's readings to the UI between two
//! processes: this program (the sender, as the helper) starts a copy of itself
//! (the receiver, as the UI) and sends messages of the sizes readings have,
//! each acknowledged before the next. Reports, per message, the time until the
//! receiver holds the bytes and the CPU time of both processes. Run in a release
//! build:
//!
//! ```sh
//! cargo run --release -p rwpi-collectors --example ipc_transport
//! ```

#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    imp::main()
}

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
mod imp {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::os::windows::fs::OpenOptionsExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, Context};
    use rwpi_data::collectors::pipe;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
        MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
    };
    use windows::Win32::System::Threading::{
        CreateEventW, GetCurrentProcess, GetProcessTimes, OpenEventW, SetEvent,
        WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE, SYNCHRONIZATION_SYNCHRONIZE,
    };

    /// Message sizes: a small message, a CPU sample, Summary's pass, a full reading.
    const SIZES: [usize; 4] = [4 << 10, 180 << 10, 560 << 10, 750 << 10];
    /// Bytes moved per size and transport, so CPU times (which advance in clock
    /// ticks) add up to far more than a tick.
    const VOLUME: usize = 8 << 30;
    /// Shared memory section size: the largest message and its length.
    const SECTION: usize = 1 << 20;

    const TRANSPORTS: [&str; 4] = ["pipe", "pipe-sync", "shm", "tcp"];

    fn describe(transport: &str) -> &'static str {
        match transport {
            "pipe" => "Named pipe, message mode, overlapped (rwpi_data::collectors::pipe)",
            "pipe-sync" => {
                "Named pipe, receiver reads it synchronously as bytes (std File), length prefix"
            }
            "shm" => "Shared memory section + two events, copied out",
            _ => "TCP over loopback (127.0.0.1), length prefix",
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// This process's user + kernel time.
    fn cpu_time() -> Duration {
        let (mut c, mut e, mut k, mut u) = Default::default();
        // SAFETY: a pseudo-handle and four valid out-pointers.
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Duration::from_nanos((ticks(k) + ticks(u)) * 100)
    }

    pub fn main() -> anyhow::Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.first().map(String::as_str) == Some("--receive") {
            return receive(&args[1], &args[2], args[3].parse()?, args[4].parse()?);
        }
        println!(
            "| Transport | Message | Time per message | Sender CPU | Receiver CPU | Throughput |"
        );
        println!("|---|---|---|---|---|---|");
        for transport in TRANSPORTS {
            for size in SIZES {
                send(transport, size)?;
            }
        }
        Ok(())
    }

    fn send(transport: &str, size: usize) -> anyhow::Result<()> {
        let count = (VOLUME / size).clamp(500, 50_000);
        let name = format!("RWPI-bench-{}-{transport}-{size}", std::process::id());
        let message: Vec<u8> = (0..size).map(|i| (i * 31 % 251) as u8).collect();
        let exe = std::env::current_exe()?;
        let start_child = |endpoint: &str| {
            Command::new(&exe)
                .args([
                    "--receive",
                    transport,
                    endpoint,
                    &size.to_string(),
                    &count.to_string(),
                ])
                .stdout(Stdio::piped())
                .spawn()
                .context("cannot start the receiver")
        };
        let (child, elapsed, cpu) = match transport {
            "pipe" | "pipe-sync" => {
                let full = format!(r"\\.\pipe\{name}");
                let mut listener = pipe::Listener::create(&full)?;
                let child = start_child(&full)?;
                let connection = listener.accept()?.context("the receiver left")?;
                let (mut reader, mut writer) = (connection.reader, connection.writer);
                if transport == "pipe" {
                    measure(count, || {
                        writer.write(&message)?;
                        reader.read()?.context("no acknowledgement")?;
                        Ok(())
                    })
                    .map(|(e, c)| (child, e, c))?
                } else {
                    // The receiver reads the message pipe as a byte stream; the
                    // sender writes a length and the bytes as one message each.
                    let mut framed = (size as u32).to_le_bytes().to_vec();
                    framed.extend_from_slice(&message);
                    measure(count, || {
                        writer.write(&framed)?;
                        reader.read()?.context("no acknowledgement")?;
                        Ok(())
                    })
                    .map(|(e, c)| (child, e, c))?
                }
            }
            "shm" => {
                let section = Section::create(&name)?;
                let ready = event(&format!("Local\\{name}-ready"), false)?;
                let done = event(&format!("Local\\{name}-done"), false)?;
                let child = start_child(&name)?;
                measure(count, || {
                    // SAFETY: the view is SECTION bytes; the receiver does not
                    // touch it until `ready` is set, nor the sender until `done`.
                    unsafe {
                        let base = section.base();
                        base.cast::<u32>().write_unaligned(size as u32);
                        std::ptr::copy_nonoverlapping(message.as_ptr(), base.add(4), size);
                        SetEvent(ready)?;
                        WaitForSingleObject(done, INFINITE);
                    }
                    Ok(())
                })
                .map(|(e, c)| (child, e, c))?
            }
            _ => {
                let listener = TcpListener::bind("127.0.0.1:0")?;
                let child = start_child(&listener.local_addr()?.to_string())?;
                let (mut stream, _) = listener.accept()?;
                stream.set_nodelay(true)?;
                let mut ack = [0u8];
                measure(count, || {
                    stream.write_all(&(size as u32).to_le_bytes())?;
                    stream.write_all(&message)?;
                    stream.read_exact(&mut ack)?;
                    Ok(())
                })
                .map(|(e, c)| (child, e, c))?
            }
        };
        let output = child.wait_with_output()?;
        let receiver_cpu: f64 = String::from_utf8_lossy(&output.stdout).trim().parse()?;
        let n = count as f64;
        let ms = |d: Duration| d.as_secs_f64() * 1e3 / n;
        println!(
            "| {} | {} KB | {:.3} ms | {:.3} ms | {:.3} ms | {:.1} GB/s |",
            describe(transport),
            size >> 10,
            ms(elapsed),
            ms(cpu),
            receiver_cpu / n,
            (size * count) as f64 / elapsed.as_secs_f64() / 1e9,
        );
        Ok(())
    }

    /// Runs `step` `count` times; returns the wall and CPU time it took.
    fn measure(
        count: usize,
        mut step: impl FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<(Duration, Duration)> {
        let (wall, cpu) = (Instant::now(), cpu_time());
        for _ in 0..count {
            step()?;
        }
        Ok((wall.elapsed(), cpu_time() - cpu))
    }

    /// The receiver: takes `count` messages into owned buffers (as a decoder
    /// needs them), acknowledges each, and prints its CPU time in ms.
    fn receive(transport: &str, endpoint: &str, size: usize, count: usize) -> anyhow::Result<()> {
        let start = cpu_time();
        let check = |got: usize| {
            if got != size {
                bail!("got {got} bytes, expected {size}");
            }
            Ok(())
        };
        match transport {
            "pipe" => {
                let (mut reader, mut writer, _) = pipe::connect(endpoint)?.context("no sender")?;
                for _ in 0..count {
                    let message = reader.read()?.context("sender left")?.to_vec();
                    check(message.len())?;
                    writer.write(&[1])?;
                }
            }
            "pipe-sync" => {
                // A plain synchronous handle, as `std::fs::File` opens it; byte
                // reads of a message pipe return as much as fits.
                // The rights the pipe grants (not FILE_APPEND_DATA, which
                // `write(true)` would ask for).
                let mut file = std::fs::OpenOptions::new()
                    .access_mode(0x0012_0183)
                    .open(endpoint)?;
                for _ in 0..count {
                    let mut len = [0u8; 4];
                    file.read_exact(&mut len)?;
                    let mut message = vec![0u8; u32::from_le_bytes(len) as usize];
                    file.read_exact(&mut message)?;
                    check(message.len())?;
                    file.write_all(&[1])?;
                }
            }
            "shm" => {
                let section = Section::open(endpoint)?;
                let ready = open_event(&format!("Local\\{endpoint}-ready"))?;
                let done = open_event(&format!("Local\\{endpoint}-done"))?;
                for _ in 0..count {
                    // SAFETY: as in the sender; the sender wrote the length and
                    // the bytes before setting `ready`.
                    let message = unsafe {
                        WaitForSingleObject(ready, INFINITE);
                        let base = section.base();
                        let len = base.cast::<u32>().read_unaligned() as usize;
                        std::slice::from_raw_parts(base.add(4), len.min(SECTION - 4)).to_vec()
                    };
                    check(message.len())?;
                    // SAFETY: an event handle opened above.
                    unsafe { SetEvent(done) }?;
                }
            }
            _ => {
                let mut stream = TcpStream::connect(endpoint)?;
                stream.set_nodelay(true)?;
                for _ in 0..count {
                    let mut len = [0u8; 4];
                    stream.read_exact(&mut len)?;
                    let mut message = vec![0u8; u32::from_le_bytes(len) as usize];
                    stream.read_exact(&mut message)?;
                    check(message.len())?;
                    stream.write_all(&[1])?;
                }
            }
        }
        println!("{}", (cpu_time() - start).as_secs_f64() * 1e3);
        Ok(())
    }

    /// A named shared-memory section, mapped.
    struct Section {
        handle: HANDLE,
        view: MEMORY_MAPPED_VIEW_ADDRESS,
    }

    impl Section {
        fn create(name: &str) -> anyhow::Result<Self> {
            let name = wide(&format!("Local\\{name}-section"));
            // SAFETY: a pagefile-backed section of SECTION bytes; `name` is
            // NUL-terminated.
            let handle = unsafe {
                CreateFileMappingW(
                    INVALID_HANDLE_VALUE,
                    None,
                    PAGE_READWRITE,
                    0,
                    SECTION as u32,
                    PCWSTR(name.as_ptr()),
                )
            }?;
            Self::map(handle)
        }

        fn open(name: &str) -> anyhow::Result<Self> {
            let name = wide(&format!("Local\\{name}-section"));
            // SAFETY: `name` is NUL-terminated.
            let handle =
                unsafe { OpenFileMappingW(FILE_MAP_ALL_ACCESS.0, false, PCWSTR(name.as_ptr())) }?;
            Self::map(handle)
        }

        fn map(handle: HANDLE) -> anyhow::Result<Self> {
            // SAFETY: `handle` is a section of SECTION bytes.
            let view = unsafe { MapViewOfFile(handle, FILE_MAP_ALL_ACCESS, 0, 0, SECTION) };
            if view.Value.is_null() {
                bail!("MapViewOfFile failed");
            }
            Ok(Self { handle, view })
        }

        fn base(&self) -> *mut u8 {
            self.view.Value.cast()
        }
    }

    impl Drop for Section {
        fn drop(&mut self) {
            // SAFETY: mapped and opened in `map`, not used after this.
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.handle);
            }
        }
    }

    /// A named auto-reset event.
    fn event(name: &str, initial: bool) -> anyhow::Result<HANDLE> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated.
        Ok(unsafe { CreateEventW(None, false, initial, PCWSTR(name.as_ptr())) }?)
    }

    fn open_event(name: &str) -> anyhow::Result<HANDLE> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated.
        Ok(unsafe {
            OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE,
                false,
                PCWSTR(name.as_ptr()),
            )
        }?)
    }
}
