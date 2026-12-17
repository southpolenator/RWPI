//! End-to-end check of NPU memory in Applications › Memory: is a model loaded
//! for the NPU counted once, and does closing an application give back as much
//! RAM as its "freed if closed" says?
//!
//! The NPU's memory is RAM. Windows reports per process how much of it a process
//! holds for the NPU (PDH `GPU Process Memory\Shared Usage`; elevated, RWPI
//! splits the graphics kernel's allocations instead), and RWPI adds what of it
//! is not among the process's shared memory without a file to the scan's
//! figures. The scan also sees the model file a runtime mapped. Should the NPU's
//! figure include pages the scan counted already, they count twice.
//!
//! Each helper is a copy of this binary under its own name (its own
//! application) that runs a model on the NPU with OpenVINO, as Windows' own AI
//! features do: OpenVINO reads the weights (`.bin`, `SIZE` bytes of FP16)
//! through a mapping of the file by default, and the NPU plugin compiles the
//! model and puts it into the NPU's memory. The model is one matrix
//! multiplication, whose result the helper checks (the NPU ran it, on the
//! weights as written):
//!
//! - `idle`: the same on a tiny model, the baseline (OpenVINO, the NPU's
//!   driver and compiler loaded);
//! - `mmap`: OpenVINO's default; the model and the compiled model kept;
//! - `mmap-released`: the same, but the model is released once compiled, as a
//!   program that only runs the compiled model would;
//! - `no-mmap`: weights read into memory (`ENABLE_MMAP` = `NO`).
//!
//! The runner scans as the app does (process map, scan, device memory added as
//! in `provider::apps`), prints each helper's breakdown, and closes the helpers
//! one at a time: what closing one gives back (the system's memory in use
//! before and after, as Task Manager's) must match what RWPI said it frees.
//! A model counted twice is off by `SIZE`.
//!
//! Skipped without an NPU or without OpenVINO: it is found through
//! `RWPI_OPENVINO_DIR` (the folder with `openvino_c.dll`), the
//! `INTEL_OPENVINO_DIR` an OpenVINO installation sets, or the `PATH`.
//!
//! Runs without the libtest harness (`harness = false`): the binary is the
//! runner and, with arguments, a launcher or a helper.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    imp::main()
}

#[cfg(not(windows))]
fn main() {
    println!("npu_memory: skipped, NPUs are read on Windows only");
}

#[cfg(windows)]
mod imp {
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::fs::{self, File};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::path::{Path, PathBuf};
    use std::process::{ChildStdin, ChildStdout, Command, ExitCode, Stdio};
    use std::time::{Duration, Instant};

    use anyhow::{bail, ensure, Context, Result};
    use rwpi_data::collectors::app_cpu::AppCpuCollector;
    use rwpi_data::collectors::graphics::DeviceMemory;
    use rwpi_data::collectors::privileged::{Privileged, ScanRequest};
    use rwpi_data::model::attribution::{AppAttribution, Attribution};
    use rwpi_data::model::process_map::ProcessMap;
    use windows::core::{HSTRING, PCSTR};
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::System::LibraryLoader::{
        GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
    };
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

    const MIB: u64 = 1 << 20;
    /// The model's weights: a K × N matrix of FP16 values, 128 MiB.
    const K: usize = 8192;
    const N: usize = 8192;
    const SIZE: u64 = (K * N * 2) as u64;
    /// The idle helper's model: 32 KiB.
    const TINY: usize = 128;
    /// Allowed difference between what RWPI says closing a helper frees and
    /// what closing it gives back: page tables, kernel stacks and the driver's
    /// own memory leave with a process too, and other programs allocate and
    /// free meanwhile. A model counted twice is off by `SIZE`.
    const TOLERANCE: u64 = 40 * MIB;
    /// Readings of the memory in use per measurement, whose median is taken.
    const READINGS: usize = 7;
    const ENV_DIR: &str = "RWPI_NPU_TEST_DIR";
    const ENV_OPENVINO: &str = "RWPI_OPENVINO_DIR";

    /// How a helper loads its model.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    enum Load {
        Idle,
        Mmap,
        MmapReleased,
        NoMmap,
    }

    impl Load {
        const ALL: [Load; 4] = [Load::Idle, Load::Mmap, Load::MmapReleased, Load::NoMmap];

        fn name(self) -> &'static str {
            match self {
                Load::Idle => "idle",
                Load::Mmap => "mmap",
                Load::MmapReleased => "mmap-released",
                Load::NoMmap => "no-mmap",
            }
        }

        fn parse(name: &str) -> Result<Self> {
            Load::ALL
                .into_iter()
                .find(|l| l.name() == name)
                .with_context(|| format!("unknown helper {name}"))
        }

        /// Its model's files, without the extension. Each helper has its own:
        /// pages of a file another application maps are not freed by closing
        /// one of them.
        fn model(self) -> String {
            format!("model-{}", self.name())
        }

        fn size(self) -> (usize, usize) {
            match self {
                Load::Idle => (TINY, TINY),
                _ => (K, N),
            }
        }

        fn exe(self) -> String {
            format!("rwpi-npu-{}.exe", self.name())
        }
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let result = match args.first().map(String::as_str) {
            Some("launch") => launch(&args[1..]),
            Some("helper") => helper(&args[1..]),
            // Arguments libtest would accept, e.g. a name filter, are ignored.
            _ => {
                return match run() {
                    Ok(()) => {
                        println!("npu_memory: all checks passed");
                        ExitCode::SUCCESS
                    }
                    Err(e) => {
                        println!("npu_memory: FAILED: {e:#}");
                        ExitCode::FAILURE
                    }
                };
            }
        };
        match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                // The runner reads this instead of the ready line.
                println!("error: {e:#}");
                ExitCode::FAILURE
            }
        }
    }

    // ---- the model -------------------------------------------------------------

    /// FP16 bits of a small whole number (0–15), exact in FP16.
    fn half(v: u16) -> u16 {
        if v == 0 {
            return 0;
        }
        let e = 15 - v.leading_zeros() as u16;
        ((e + 15) << 10) | ((v << (10 - e)) & 0x3ff)
    }

    /// Weight (k, n), 0–15. Varies along every page, so no two pages are alike
    /// (Windows combines identical private pages).
    fn weight(k: usize, n: usize) -> u16 {
        let mut x = ((k as u64) << 32) | n as u64;
        x ^= x >> 33;
        x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
        x ^= x >> 33;
        (x & 15) as u16
    }

    /// The model in OpenVINO's format: `input` (1 × k) × `weights` (k × n).
    fn model_xml(k: usize, n: usize) -> String {
        let bytes = k * n * 2;
        format!(
            r#"<?xml version="1.0"?>
<net name="rwpi_npu_test" version="11">
  <layers>
    <layer id="0" name="input" type="Parameter" version="opset1">
      <data shape="1,{k}" element_type="f16"/>
      <output><port id="0" precision="FP16"><dim>1</dim><dim>{k}</dim></port></output>
    </layer>
    <layer id="1" name="weights" type="Const" version="opset1">
      <data element_type="f16" shape="{k},{n}" offset="0" size="{bytes}"/>
      <output><port id="0" precision="FP16"><dim>{k}</dim><dim>{n}</dim></port></output>
    </layer>
    <layer id="2" name="matmul" type="MatMul" version="opset1">
      <data transpose_a="false" transpose_b="false"/>
      <input>
        <port id="0" precision="FP16"><dim>1</dim><dim>{k}</dim></port>
        <port id="1" precision="FP16"><dim>{k}</dim><dim>{n}</dim></port>
      </input>
      <output><port id="2" precision="FP16"><dim>1</dim><dim>{n}</dim></port></output>
    </layer>
    <layer id="3" name="output" type="Result" version="opset1">
      <input><port id="0" precision="FP16"><dim>1</dim><dim>{n}</dim></port></input>
    </layer>
  </layers>
  <edges>
    <edge from-layer="0" from-port="0" to-layer="2" to-port="0"/>
    <edge from-layer="1" from-port="0" to-layer="2" to-port="1"/>
    <edge from-layer="2" from-port="2" to-layer="3" to-port="0"/>
  </edges>
</net>
"#
        )
    }

    fn write_model(dir: &Path, load: Load) -> Result<()> {
        let (k, n) = load.size();
        fs::write(dir.join(format!("{}.xml", load.model())), model_xml(k, n))?;
        let file = File::create(dir.join(format!("{}.bin", load.model())))?;
        let mut writer = io::BufWriter::new(file);
        let mut row = vec![0u8; n * 2];
        for k in 0..k {
            for (i, bytes) in row.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                bytes.copy_from_slice(&half(weight(k, i)).to_le_bytes());
            }
            writer.write_all(&row)?;
        }
        // On disk, so mapping it later finds clean pages, not modified ones.
        writer.into_inner()?.sync_all()?;
        Ok(())
    }

    /// The input: 1 at the first and last row, so the result is the sum of the
    /// weights' first and last row, which shows the NPU read them as written.
    fn input(k: usize) -> Vec<u16> {
        let mut a = vec![0u16; k];
        a[0] = half(1);
        a[k - 1] = half(1);
        a
    }

    fn expected(k: usize, n: usize) -> u16 {
        half(weight(0, n) + weight(k - 1, n))
    }

    // ---- OpenVINO's C API, loaded at run time ------------------------------------

    /// Where OpenVINO's C library is; `None` if it is not found.
    fn openvino_library() -> Option<PathBuf> {
        let explicit = std::env::var_os(ENV_OPENVINO).map(PathBuf::from);
        let installed = std::env::var_os("INTEL_OPENVINO_DIR")
            .map(|d| PathBuf::from(d).join(r"runtime\bin\intel64\Release"));
        let on_path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
            .unwrap_or_default();
        explicit
            .into_iter()
            .chain(installed)
            .chain(on_path)
            .map(|d| d.join("openvino_c.dll"))
            .find(|p| p.is_file())
    }

    type Status = i32;
    type CoreCreate = unsafe extern "C" fn(*mut *mut c_void) -> Status;
    type CoreSetProperty = unsafe extern "C" fn(*const c_void, *const c_char, ...) -> Status;
    type CoreReadModel = unsafe extern "C" fn(
        *const c_void,
        *const c_char,
        *const c_char,
        *mut *mut c_void,
    ) -> Status;
    type CoreCompileModel = unsafe extern "C" fn(
        *const c_void,
        *const c_void,
        *const c_char,
        usize,
        *mut *mut c_void,
        ...
    ) -> Status;
    type CreateInferRequest = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> Status;
    type TensorByIndex = unsafe extern "C" fn(*const c_void, usize, *mut *mut c_void) -> Status;
    type Infer = unsafe extern "C" fn(*mut c_void) -> Status;
    type TensorData = unsafe extern "C" fn(*const c_void, *mut *mut c_void) -> Status;
    type Free = unsafe extern "C" fn(*mut c_void);
    type LastError = unsafe extern "C" fn() -> *const c_char;

    /// `ov_available_devices_t`.
    #[repr(C)]
    struct Devices {
        devices: *mut *mut c_char,
        size: usize,
    }
    type AvailableDevices = unsafe extern "C" fn(*const c_void, *mut Devices) -> Status;
    type DevicesFree = unsafe extern "C" fn(*mut Devices);

    /// The functions of OpenVINO's C API this test uses.
    struct OpenVino {
        core_create: CoreCreate,
        core_free: Free,
        set_property: CoreSetProperty,
        available_devices: AvailableDevices,
        devices_free: DevicesFree,
        read_model: CoreReadModel,
        model_free: Free,
        compile_model: CoreCompileModel,
        compiled_model_free: Free,
        create_infer_request: CreateInferRequest,
        infer_request_free: Free,
        input_tensor: TensorByIndex,
        output_tensor: TensorByIndex,
        infer: Infer,
        tensor_data: TensorData,
        tensor_free: Free,
        last_error: LastError,
    }

    impl OpenVino {
        fn load(library: &Path) -> Result<Self> {
            // Its dependencies (openvino.dll, tbb12.dll, the plugins) are next
            // to it.
            // SAFETY: loading a library runs its initialization; OpenVINO's is
            // sound to run.
            let module: HMODULE = unsafe {
                LoadLibraryExW(
                    &HSTRING::from(library.as_os_str()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
                )
            }
            .with_context(|| format!("loading {}", library.display()))?;
            macro_rules! function {
                ($name:literal, $ty:ty) => {{
                    // SAFETY: the module stays loaded until the process ends;
                    // the name is NUL-terminated.
                    let f = unsafe { GetProcAddress(module, PCSTR(concat!($name, "\0").as_ptr())) }
                        .with_context(|| format!("{} has no {}", library.display(), $name))?;
                    // SAFETY: the function has the signature of OpenVINO's C
                    // API (openvino/c/*.h), which the field's type declares.
                    unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f) }
                }};
            }
            Ok(Self {
                core_create: function!("ov_core_create", CoreCreate),
                core_free: function!("ov_core_free", Free),
                set_property: function!("ov_core_set_property", CoreSetProperty),
                available_devices: function!("ov_core_get_available_devices", AvailableDevices),
                devices_free: function!("ov_available_devices_free", DevicesFree),
                read_model: function!("ov_core_read_model", CoreReadModel),
                model_free: function!("ov_model_free", Free),
                compile_model: function!("ov_core_compile_model", CoreCompileModel),
                compiled_model_free: function!("ov_compiled_model_free", Free),
                create_infer_request: function!(
                    "ov_compiled_model_create_infer_request",
                    CreateInferRequest
                ),
                infer_request_free: function!("ov_infer_request_free", Free),
                input_tensor: function!(
                    "ov_infer_request_get_input_tensor_by_index",
                    TensorByIndex
                ),
                output_tensor: function!(
                    "ov_infer_request_get_output_tensor_by_index",
                    TensorByIndex
                ),
                infer: function!("ov_infer_request_infer", Infer),
                tensor_data: function!("ov_tensor_data", TensorData),
                tensor_free: function!("ov_tensor_free", Free),
                last_error: function!("ov_get_last_err_msg", LastError),
            })
        }

        /// Fails with OpenVINO's message unless `status` is OK.
        fn ok(&self, status: Status, what: &str) -> Result<()> {
            if status == 0 {
                return Ok(());
            }
            // SAFETY: OpenVINO returns its last error as a C string or null.
            let message = unsafe {
                let m = (self.last_error)();
                if m.is_null() {
                    String::new()
                } else {
                    CStr::from_ptr(m).to_string_lossy().into_owned()
                }
            };
            bail!("{what}: status {status}: {}", message.trim())
        }

        fn core(&self) -> Result<*mut c_void> {
            let mut core = std::ptr::null_mut();
            // SAFETY: a valid out-pointer.
            self.ok(unsafe { (self.core_create)(&mut core) }, "ov_core_create")?;
            Ok(core)
        }

        /// Whether OpenVINO can use an NPU.
        fn has_npu(&self, core: *const c_void) -> Result<bool> {
            let mut devices = Devices {
                devices: std::ptr::null_mut(),
                size: 0,
            };
            // SAFETY: a live core and a valid out-structure, freed below.
            unsafe {
                self.ok(
                    (self.available_devices)(core, &mut devices),
                    "ov_core_get_available_devices",
                )?;
                let names: Vec<String> = (0..devices.size)
                    .map(|i| {
                        CStr::from_ptr(*devices.devices.add(i))
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                (self.devices_free)(&mut devices);
                Ok(names.iter().any(|n| n.starts_with("NPU")))
            }
        }
    }

    // ---- helpers ---------------------------------------------------------------

    fn env_dir() -> Result<PathBuf> {
        Ok(std::env::var_os(ENV_DIR)
            .with_context(|| format!("{ENV_DIR} not set"))?
            .into())
    }

    /// Starts a helper with this process's stdio and exits, so the helper is a
    /// top-level process whose parent no longer exists. Otherwise it would be
    /// grouped into the runner's application.
    fn launch(args: &[String]) -> Result<()> {
        let load = Load::parse(args.first().context("helper name")?)?;
        Command::new(env_dir()?.join(load.exe()))
            .args(["helper", load.name()])
            .spawn()
            .context("start helper")?;
        Ok(())
    }

    fn c_path(path: &Path) -> Result<CString> {
        Ok(CString::new(
            path.to_str().context("a path OpenVINO can take")?,
        )?)
    }

    /// Loads the model as `load` says, compiles it for the NPU, runs it once
    /// and checks the result, reports `ready <pid>` and waits until stdin is
    /// closed.
    fn helper(args: &[String]) -> Result<()> {
        let load = Load::parse(args.first().context("helper name")?)?;
        let dir = env_dir()?;
        let library = openvino_library().context("OpenVINO not found")?;
        let ov = OpenVino::load(&library)?;
        let core = ov.core()?;
        if load == Load::NoMmap {
            let (key, value) = (c"ENABLE_MMAP", c"NO");
            // SAFETY: a live core; one key and value, as the function reads.
            ov.ok(
                unsafe { (ov.set_property)(core, std::ptr::null(), key.as_ptr(), value.as_ptr()) },
                "ov_core_set_property(ENABLE_MMAP)",
            )?;
        }
        let xml = c_path(&dir.join(format!("{}.xml", load.model())))?;
        let bin = c_path(&dir.join(format!("{}.bin", load.model())))?;
        let mut model = std::ptr::null_mut();
        // SAFETY: a live core, NUL-terminated paths, a valid out-pointer.
        ov.ok(
            unsafe { (ov.read_model)(core, xml.as_ptr(), bin.as_ptr(), &mut model) },
            "ov_core_read_model",
        )?;
        let mut compiled = std::ptr::null_mut();
        // SAFETY: a live core and model, no properties.
        ov.ok(
            unsafe { (ov.compile_model)(core, model, c"NPU".as_ptr(), 0, &mut compiled) },
            "ov_core_compile_model(NPU)",
        )?;
        if load != Load::Mmap {
            // SAFETY: the model is not used again.
            unsafe { (ov.model_free)(model) };
            model = std::ptr::null_mut();
        }
        let mut request = std::ptr::null_mut();
        // SAFETY: a live compiled model and a valid out-pointer.
        ov.ok(
            unsafe { (ov.create_infer_request)(compiled, &mut request) },
            "ov_compiled_model_create_infer_request",
        )?;

        let (k, n) = load.size();
        // SAFETY: the request is live; the tensors are FP16 of the model's
        // shapes, 1 × k in and 1 × n out, and freed after use.
        unsafe {
            let mut tensor = std::ptr::null_mut();
            ov.ok((ov.input_tensor)(request, 0, &mut tensor), "input tensor")?;
            let mut data = std::ptr::null_mut();
            ov.ok((ov.tensor_data)(tensor, &mut data), "input data")?;
            let a = input(k);
            std::ptr::copy_nonoverlapping(a.as_ptr(), data.cast::<u16>(), k);
            (ov.tensor_free)(tensor);

            ov.ok((ov.infer)(request), "ov_infer_request_infer")?;

            ov.ok((ov.output_tensor)(request, 0, &mut tensor), "output tensor")?;
            ov.ok((ov.tensor_data)(tensor, &mut data), "output data")?;
            let out = std::slice::from_raw_parts(data.cast::<u16>(), n);
            let wrong = (0..n).find(|&i| out[i] != expected(k, i));
            (ov.tensor_free)(tensor);
            if let Some(i) = wrong {
                bail!(
                    "the NPU's result {i} is {:#06x}, expected {:#06x}",
                    out[i],
                    expected(k, i)
                );
            }
        }

        println!("ready {}", std::process::id());
        io::stdout().flush()?;
        io::stdin().read_to_end(&mut Vec::new())?;
        // SAFETY: each object is freed once, the request before its model.
        unsafe {
            (ov.infer_request_free)(request);
            (ov.compiled_model_free)(compiled);
            if !model.is_null() {
                (ov.model_free)(model);
            }
            (ov.core_free)(core);
        }
        Ok(())
    }

    // ---- runner ----------------------------------------------------------------

    /// A helper; it exits when `stdin` is closed.
    struct Running {
        load: Load,
        pid: u32,
        stdin: Option<ChildStdin>,
        stdout: BufReader<ChildStdout>,
    }

    impl Running {
        /// Closes the helper and waits until it has exited (its stdout ends).
        fn close(&mut self) {
            drop(self.stdin.take());
            let _ = io::copy(&mut self.stdout, &mut io::sink());
        }
    }

    /// The temporary directory and the helpers running from it; stops the
    /// helpers and deletes the directory when dropped, also on failure.
    struct Fleet {
        dir: PathBuf,
        running: Vec<Running>,
    }

    impl Drop for Fleet {
        fn drop(&mut self) {
            for r in &mut self.running {
                r.close();
            }
            // Image files stay locked briefly after their process exits.
            for _ in 0..50 {
                if fs::remove_dir_all(&self.dir).is_ok() || !self.dir.exists() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            eprintln!("could not delete {}", self.dir.display());
        }
    }

    impl Fleet {
        fn start(&mut self, load: Load) -> Result<u32> {
            let started = Instant::now();
            let mut launcher = Command::new(std::env::current_exe()?)
                .args(["launch", load.name()])
                .env(ENV_DIR, &self.dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("start launcher")?;
            let stdin = launcher.stdin.take().context("launcher stdin")?;
            let mut stdout = BufReader::new(launcher.stdout.take().context("launcher stdout")?);
            let mut line = String::new();
            stdout.read_line(&mut line)?;
            launcher.wait()?;
            let pid: u32 = line
                .trim()
                .strip_prefix("ready ")
                .and_then(|p| p.parse().ok())
                .with_context(|| {
                    format!(
                        "helper {} did not get ready: {:?}",
                        load.name(),
                        line.trim()
                    )
                })?;
            println!(
                "  {:13} ran its model on the NPU (pid {pid}, {:.1} s)",
                load.name(),
                started.elapsed().as_secs_f64()
            );
            self.running.push(Running {
                load,
                pid,
                stdin: Some(stdin),
                stdout,
            });
            Ok(pid)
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

    /// The system's memory in use, as Task Manager's: installed RAM less what is
    /// available (free and standby). The median of a few readings.
    fn in_use() -> Result<u64> {
        let mut readings = Vec::with_capacity(READINGS);
        for _ in 0..READINGS {
            let mut status = MEMORYSTATUSEX {
                dwLength: size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            // SAFETY: a valid structure with its length set.
            unsafe { GlobalMemoryStatusEx(&mut status) }?;
            readings.push(status.ullTotalPhys - status.ullAvailPhys);
            std::thread::sleep(Duration::from_millis(30));
        }
        readings.sort_unstable();
        Ok(readings[READINGS / 2])
    }

    /// Scans as the app does (`provider::apps::collect`): the process list into
    /// the map, the scan grouped by it, then the device memory the scan cannot
    /// see: elevated, the fair share of resident allocations of adapters whose
    /// memory is RAM; else the NPUs' per-process counters.
    fn scan(
        privileged: &mut dyn Privileged,
        npus: &[u64],
        ram_adapters: &[u64],
    ) -> Result<Attribution> {
        let mut map = ProcessMap::new();
        AppCpuCollector::new()?.update_map(&mut map, privileged)?;
        let mut attribution = privileged.scan(&ScanRequest {
            processes: map.known(),
            recheck: None,
            match_contents: true,
            classify_private: true,
        })?;
        let by_pid: HashMap<u32, u64> = if privileged.elevated() {
            let allocations = privileged.gpu_allocations()?;
            rwpi_data::model::gpu::split(&allocations, |a| {
                a.resident && ram_adapters.contains(&a.adapter)
            })
            .into_iter()
            .map(|(pid, share)| (pid, share.fair))
            .collect()
        } else {
            DeviceMemory::new(npus)?.by_pid()?
        };
        attribution.add_device_memory(&by_pid);
        Ok(attribution)
    }

    fn app_of(attribution: &Attribution, pid: u32) -> Result<&AppAttribution> {
        attribution
            .apps
            .iter()
            .find(|a| {
                a.processes
                    .iter()
                    .any(|&i| attribution.processes[i].pid == pid)
            })
            .with_context(|| format!("no application contains pid {pid}"))
    }

    /// Where the Intel NPU driver caches compiled models, below
    /// `%LOCALAPPDATA%`; it maps the cached file and the NPU runs from it.
    const DRIVER_CACHE: &str = r"\Intel\NPU\";

    /// The application's mapped files the Intel NPU driver cached, NT paths.
    fn driver_cache_files<'a>(
        attribution: &'a Attribution,
        app: &AppAttribution,
    ) -> Vec<&'a rwpi_data::model::attribution::ModuleUsage> {
        app.modules
            .iter()
            .map(|m| &attribution.modules[m.module])
            .filter(|m| m.path.contains(DRIVER_CACHE))
            .collect()
    }

    /// The application's figures, and how much of its model file and of the
    /// driver's cached compiled model the scan saw in its working set.
    fn describe(attribution: &Attribution, app: &AppAttribution, model: &str) -> String {
        let u = &app.usage;
        let file = app
            .modules
            .iter()
            .map(|m| &attribution.modules[m.module])
            .find(|m| m.file_name().eq_ignore_ascii_case(model))
            .map_or(0, |m| m.resident);
        let cached: u64 = driver_cache_files(attribution, app)
            .iter()
            .map(|m| m.resident)
            .sum();
        format!(
            "freed {} = private {} + shared within app {} + NPU memory in no working \
             set {}\n                (NPU memory {}, of which maybe in the working set \
             {}; in the working set: model file {}, the driver's compiled model {})",
            mib(app.freed_if_closed()),
            mib(u.private_total()),
            mib(u.shared_within_app.fair),
            mib(u.device_unmapped),
            mib(u.device),
            mib(u.device_uncertain),
            mib(file),
            mib(cached),
        )
    }

    /// Deletes the compiled models the NPU driver cached for the helpers'
    /// models (`nt_paths`, mapped by them), so the test leaves nothing behind.
    fn delete_driver_cache(nt_paths: &[String]) {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else {
            return;
        };
        let root = PathBuf::from(local).join(DRIVER_CACHE.trim_matches('\\'));
        for nt in nt_paths {
            let Some((_, rest)) = nt.split_once(DRIVER_CACHE) else {
                continue;
            };
            // The driver keeps a cached model in a folder of its own, with a
            // small file beside it.
            if let Some(folder) = root.join(rest).parent() {
                let _ = fs::remove_dir_all(folder);
            }
        }
    }

    fn run() -> Result<()> {
        let npus = rwpi_data::collectors::npu::adapters();
        let Some(npu) = npus.first() else {
            println!("npu_memory: skipped, no NPU");
            return Ok(());
        };
        let Some(library) = openvino_library() else {
            println!(
                "npu_memory: skipped, OpenVINO not found (set {ENV_OPENVINO} to the folder \
                 with openvino_c.dll)"
            );
            return Ok(());
        };
        let ov = OpenVino::load(&library)?;
        let core = ov.core()?;
        let has_npu = ov.has_npu(core);
        // SAFETY: created above, not used again.
        unsafe { (ov.core_free)(core) };
        if !has_npu? {
            println!(
                "npu_memory: skipped, OpenVINO ({}) has no NPU",
                library.display()
            );
            return Ok(());
        }
        println!(
            "NPU: {}; OpenVINO: {}; model {}",
            npu.name,
            library.display(),
            mib(SIZE)
        );
        let npu_ids: Vec<u64> = npus.iter().map(|n| n.id).collect();
        let ram_adapters: Vec<u64> = rwpi_data::collectors::gpu::adapters()
            .iter()
            .filter(|g| g.integrated)
            .map(|g| g.id)
            .chain(npu_ids.iter().copied())
            .collect();

        let dir = std::env::temp_dir().join(format!("rwpi-npu-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let mut fleet = Fleet {
            dir,
            running: Vec::new(),
        };
        let exe = std::env::current_exe()?;
        for load in Load::ALL {
            fs::copy(&exe, fleet.dir.join(load.exe()))?;
            write_model(&fleet.dir, load)?;
        }
        for load in Load::ALL {
            fleet.start(load)?;
        }

        let mut privileged = rwpi_data::service::source::privileged_for_tests()?;
        println!(
            "scanning ({}: NPU memory from {})",
            if privileged.elevated() {
                "elevated"
            } else {
                "unelevated"
            },
            if privileged.elevated() {
                "the graphics kernel's allocations"
            } else {
                "the NPU's per-process counters"
            }
        );
        let attribution = scan(privileged.as_mut(), &npu_ids, &ram_adapters)?;
        // Per helper: what RWPI says closing it frees, and how much more it may.
        let mut said: HashMap<Load, (u64, u64)> = HashMap::new();
        let mut cache_files = Vec::new();
        let idle = app_of(&attribution, fleet.running[0].pid)?.freed_if_closed();
        for r in &fleet.running {
            let app = app_of(&attribution, r.pid)?;
            said.insert(
                r.load,
                (app.freed_if_closed(), app.usage.sharing_uncertainty()),
            );
            cache_files.extend(
                driver_cache_files(&attribution, app)
                    .iter()
                    .map(|m| m.path.clone()),
            );
            println!(
                "  {:13} {}",
                r.load.name(),
                describe(&attribution, app, &format!("{}.bin", r.load.model()))
            );
            if r.load != Load::Idle {
                let over = app.freed_if_closed().saturating_sub(idle);
                println!(
                    "                {} over the idle helper: {:.2} × the model",
                    mib(over),
                    over as f64 / SIZE as f64
                );
            }
        }

        // What closing each helper gives back, one at a time, the idle one last.
        // RWPI's figure is a lower bound: never more than closing gives back,
        // which a model counted twice would make it. Closing gives back more
        // than it says, and not only the uncertainty it marks ("*"): measured
        // 40–90 MiB more for the idle helper, memory in no working set (the
        // process's kernel memory, the NPU driver's for its context) besides
        // what other programs do meanwhile; so that side is only shown.
        println!("closing each helper (memory in use before and after):");
        let mut failures = 0;
        let mut order: Vec<usize> = (1..fleet.running.len()).collect();
        order.push(0);
        for i in order {
            let load = fleet.running[i].load;
            let npu_before = rwpi_data::collectors::graphics::ram_resident(&npu_ids)?;
            let before = in_use()?;
            fleet.running[i].close();
            // Let the system finish taking the process down.
            std::thread::sleep(Duration::from_millis(500));
            let after = in_use()?;
            let npu_after = rwpi_data::collectors::graphics::ram_resident(&npu_ids)?;
            let returned = before.saturating_sub(after);
            let (freed, uncertain) = said[&load];
            check(
                returned + TOLERANCE >= freed,
                format!(
                    "{}: RWPI said {} (up to {} more uncertain), closing gave back {}; the \
                     NPU's memory in RAM went down {}",
                    load.name(),
                    mib(freed),
                    mib(uncertain),
                    mib(returned),
                    mib(npu_before.saturating_sub(npu_after)),
                ),
                &mut failures,
            );
        }

        drop(fleet);
        delete_driver_cache(&cache_files);
        ensure!(failures == 0, "{failures} checks failed");
        Ok(())
    }
}
