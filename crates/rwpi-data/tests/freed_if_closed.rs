//! End-to-end check of per-application attribution, in particular "freed if closed".
//!
//! The test binary doubles as the applications under test: it copies itself under
//! distinct names into a temporary directory and starts process trees that allocate
//! and map known amounts of memory (private pages, a shared data file, a shared PE
//! image, a pagefile-backed section). A real working-set scan is then attributed and
//! every application is compared with an idle copy of itself (same processes, nothing
//! allocated), which cancels runtime overhead; the difference must match what the
//! processes were told to make resident.
//!
//! Runs without the libtest harness (`harness = false` in Cargo.toml) so that the
//! binary's `main` can act as runner, launcher or helper depending on its arguments.

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    imp::main()
}

#[cfg(not(windows))]
fn main() {
    println!("freed_if_closed: skipped, working-set scanning is Windows-only");
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::fmt;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::process::{ChildStdin, ChildStdout, Command, ExitCode, Stdio};
    use std::time::Duration;

    use anyhow::{bail, ensure, Context, Result};
    use rwpi_data::collectors::working_set::WorkingSetCollector;
    use rwpi_data::model::attribution::{attribute, AppAttribution, Attribution, MemoryUse};
    use rwpi_data::model::process_map::ProcessMap;
    use windows::core::HSTRING;
    use windows::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
    use windows::Win32::System::Memory::{
        CreateFileMappingW, MapViewOfFile, OpenFileMappingW, VirtualQuery, FILE_MAP_ALL_ACCESS,
        FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MEM_COMMIT, PAGE_GUARD, PAGE_NOACCESS,
        PAGE_READONLY, PAGE_READWRITE, SEC_IMAGE,
    };

    const MIB: usize = 1 << 20;
    /// Size of every private allocation, data file and section.
    const SIZE: usize = 32 * MIB;
    /// Allowed difference between measured and expected amounts. The loaded and idle
    /// copies run slightly different code, so their heaps and resident code differ
    /// by a few pages; a misclassified allocation is off by at least `SIZE / 3`.
    const TOLERANCE: f64 = 1.0 * MIB as f64;
    const PAGE: usize = 4096;
    /// `GENERIC_READ | GENERIC_EXECUTE`; an image section needs execute access.
    const IMAGE_FILE_ACCESS: u32 = 0x8000_0000 | 0x2000_0000;

    const ENV_DIR: &str = "RWPI_FREED_DIR";
    const ENV_TAG: &str = "RWPI_FREED_TAG";

    /// Which copy of the binary a process runs; different images are different
    /// programs to the grouping.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Image {
        Main,
        /// Started by `Main` as a helper; still part of its application.
        Worker,
        /// An unrelated program.
        Other,
    }

    impl Image {
        const ALL: [Image; 3] = [Image::Main, Image::Worker, Image::Other];

        fn suffix(self) -> &'static str {
            match self {
                Image::Main => "",
                Image::Worker => "-worker",
                Image::Other => "-other",
            }
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum SectionUse {
        /// Create the scenario's pagefile-backed section and write every page.
        Create,
        /// Open the section created by an earlier process and read every page.
        Open,
    }

    /// What one process does. Idle copies only start their children.
    #[derive(Clone, Copy)]
    struct Role {
        image: Image,
        /// Allocate and write `SIZE` bytes of private memory.
        private: bool,
        /// Map and read the scenario's data file and PE image.
        files: bool,
        section: Option<SectionUse>,
        /// Roles of the processes this one starts.
        children: &'static [usize],
    }

    const MAIN: Role = Role {
        image: Image::Main,
        private: false,
        files: false,
        section: None,
        children: &[],
    };

    /// Multiples of `SIZE` and of the resident size of the shared PE image.
    #[derive(Clone, Copy)]
    struct Amount {
        data: f64,
        image: f64,
    }

    const fn data(data: f64) -> Amount {
        Amount { data, image: 0.0 }
    }

    const fn files(share: f64) -> Amount {
        Amount {
            data: share,
            image: share,
        }
    }

    const NONE: Amount = data(0.0);

    impl Amount {
        fn bytes(self, image_bytes: u64) -> f64 {
            self.data * SIZE as f64 + self.image * image_bytes as f64
        }
    }

    /// Expected difference between the loaded and the idle copy of an application.
    #[derive(Clone, Copy)]
    struct Expect {
        /// Index into `Scenario::launches` of a process of the application.
        launch: usize,
        processes: usize,
        private: Amount,
        within_app: Amount,
        with_other_apps: Amount,
        unknown: Amount,
        freed: Amount,
    }

    const EXPECT: Expect = Expect {
        launch: 0,
        processes: 1,
        private: NONE,
        within_app: NONE,
        with_other_apps: NONE,
        unknown: NONE,
        freed: NONE,
    };

    struct Scenario {
        name: &'static str,
        roles: &'static [Role],
        /// Roles started by the runner, in order, each as a top-level process.
        launches: &'static [usize],
        expect: &'static [Expect],
    }

    const SCENARIOS: &[Scenario] = &[
        Scenario {
            name: "single",
            roles: &[Role {
                private: true,
                ..MAIN
            }],
            launches: &[0],
            expect: &[Expect {
                private: data(1.0),
                freed: data(1.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "single-section",
            roles: &[Role {
                section: Some(SectionUse::Create),
                ..MAIN
            }],
            launches: &[0],
            expect: &[Expect {
                within_app: data(1.0),
                freed: data(1.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "tree-private",
            roles: &[
                Role {
                    private: true,
                    children: &[1],
                    ..MAIN
                },
                Role {
                    private: true,
                    children: &[2],
                    ..MAIN
                },
                Role {
                    image: Image::Worker,
                    private: true,
                    ..MAIN
                },
            ],
            launches: &[0],
            expect: &[Expect {
                processes: 3,
                private: data(3.0),
                freed: data(3.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "tree-shared-files",
            roles: &[
                Role {
                    files: true,
                    children: &[1],
                    ..MAIN
                },
                Role {
                    files: true,
                    children: &[2],
                    ..MAIN
                },
                Role {
                    image: Image::Worker,
                    files: true,
                    ..MAIN
                },
            ],
            launches: &[0],
            expect: &[Expect {
                processes: 3,
                within_app: files(1.0),
                freed: files(1.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "instances-shared-files",
            roles: &[Role {
                files: true,
                ..MAIN
            }],
            launches: &[0, 0],
            expect: &[Expect {
                processes: 2,
                within_app: files(1.0),
                freed: files(1.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "apps-shared-files",
            roles: &[
                Role {
                    private: true,
                    files: true,
                    ..MAIN
                },
                Role {
                    image: Image::Other,
                    files: true,
                    ..MAIN
                },
            ],
            launches: &[0, 1],
            expect: &[
                Expect {
                    launch: 0,
                    private: data(1.0),
                    with_other_apps: files(0.5),
                    freed: data(1.0),
                    ..EXPECT
                },
                Expect {
                    launch: 1,
                    with_other_apps: files(0.5),
                    ..EXPECT
                },
            ],
        },
        Scenario {
            name: "tree-and-app-shared-files",
            roles: &[
                Role {
                    files: true,
                    children: &[1],
                    ..MAIN
                },
                Role {
                    image: Image::Worker,
                    files: true,
                    ..MAIN
                },
                Role {
                    image: Image::Other,
                    files: true,
                    ..MAIN
                },
            ],
            launches: &[0, 2],
            expect: &[
                Expect {
                    launch: 0,
                    processes: 2,
                    with_other_apps: files(2.0 / 3.0),
                    ..EXPECT
                },
                Expect {
                    launch: 1,
                    with_other_apps: files(1.0 / 3.0),
                    ..EXPECT
                },
            ],
        },
        Scenario {
            name: "tree-shared-section",
            roles: &[
                Role {
                    section: Some(SectionUse::Create),
                    children: &[1],
                    ..MAIN
                },
                Role {
                    image: Image::Worker,
                    section: Some(SectionUse::Open),
                    ..MAIN
                },
            ],
            launches: &[0],
            expect: &[Expect {
                processes: 2,
                within_app: data(1.0),
                freed: data(1.0),
                ..EXPECT
            }],
        },
        Scenario {
            name: "apps-shared-section",
            roles: &[
                Role {
                    section: Some(SectionUse::Create),
                    ..MAIN
                },
                Role {
                    image: Image::Other,
                    section: Some(SectionUse::Open),
                    ..MAIN
                },
            ],
            launches: &[0, 1],
            expect: &[
                Expect {
                    launch: 0,
                    with_other_apps: data(0.5),
                    ..EXPECT
                },
                Expect {
                    launch: 1,
                    with_other_apps: data(0.5),
                    ..EXPECT
                },
            ],
        },
        Scenario {
            name: "tree-and-app-shared-section",
            roles: &[
                Role {
                    section: Some(SectionUse::Create),
                    children: &[1],
                    ..MAIN
                },
                Role {
                    image: Image::Worker,
                    section: Some(SectionUse::Open),
                    ..MAIN
                },
                Role {
                    image: Image::Other,
                    section: Some(SectionUse::Open),
                    ..MAIN
                },
            ],
            launches: &[0, 2],
            expect: &[
                Expect {
                    launch: 0,
                    processes: 2,
                    with_other_apps: data(2.0 / 3.0),
                    ..EXPECT
                },
                Expect {
                    launch: 1,
                    with_other_apps: data(1.0 / 3.0),
                    ..EXPECT
                },
            ],
        },
    ];

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Variant {
        Idle,
        Loaded,
    }

    impl Variant {
        const ALL: [Variant; 2] = [Variant::Idle, Variant::Loaded];

        fn name(self) -> &'static str {
            match self {
                Variant::Idle => "idle",
                Variant::Loaded => "loaded",
            }
        }

        fn parse(s: &str) -> Result<Self> {
            Self::ALL
                .into_iter()
                .find(|v| v.name() == s)
                .with_context(|| format!("unknown variant {s:?}"))
        }
    }

    /// A small number unique to the scenario, starting at 1.
    fn scenario_number(scenario: &Scenario) -> u8 {
        let index = SCENARIOS
            .iter()
            .position(|s| s.name == scenario.name)
            .expect("scenarios come from SCENARIOS");
        u8::try_from(index + 1).expect("fewer than 255 scenarios")
    }

    fn scenario(name: &str) -> Result<&'static Scenario> {
        SCENARIOS
            .iter()
            .find(|s| s.name == name)
            .with_context(|| format!("unknown scenario {name:?}"))
    }

    /// Every copy has its own name, so every scenario and variant is its own
    /// application, and its own file, so no two share image pages.
    fn exe_name(scenario: &Scenario, variant: Variant, image: Image) -> String {
        format!(
            "rwpi-{}-{}{}.exe",
            scenario.name,
            variant.name(),
            image.suffix()
        )
    }

    fn data_file(dir: &Path, scenario: &Scenario) -> PathBuf {
        dir.join(format!("{}.dat", scenario.name))
    }

    fn image_file(dir: &Path, scenario: &Scenario) -> PathBuf {
        dir.join(format!("{}.img", scenario.name))
    }

    fn section_name(tag: &str, scenario: &Scenario) -> String {
        format!("Local\\rwpi-freed-{tag}-{}", scenario.name)
    }

    pub fn main() -> ExitCode {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let result = match args.first().map(String::as_str) {
            Some("launch") => launch(&args[1..]),
            Some("helper") => helper(&args[1..]),
            // Arguments libtest would accept, e.g. a name filter, are ignored.
            _ => return run(),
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

    // ---------------------------------------------------------------- processes

    fn role_args(args: &[String]) -> Result<(&'static Scenario, Variant, usize)> {
        let [scenario_name, variant, role] = args else {
            bail!("expected <scenario> <variant> <role>, got {args:?}");
        };
        let scenario = scenario(scenario_name)?;
        let role: usize = role.parse().context("role index")?;
        ensure!(role < scenario.roles.len(), "no role {role}");
        Ok((scenario, Variant::parse(variant)?, role))
    }

    fn helper_command(dir: &Path, scenario: &Scenario, variant: Variant, role: usize) -> Command {
        let exe = dir.join(exe_name(scenario, variant, scenario.roles[role].image));
        let mut cmd = Command::new(exe);
        cmd.args(["helper", scenario.name, variant.name(), &role.to_string()]);
        cmd
    }

    fn env_dir() -> Result<PathBuf> {
        Ok(std::env::var_os(ENV_DIR)
            .with_context(|| format!("{ENV_DIR} not set"))?
            .into())
    }

    /// Starts a helper with this process's stdio and exits, so the helper is a
    /// top-level process whose parent no longer exists, like a program started from
    /// Explorer. Otherwise it would be grouped into the runner's application.
    fn launch(args: &[String]) -> Result<()> {
        let (scenario, variant, role) = role_args(args)?;
        helper_command(&env_dir()?, scenario, variant, role)
            .spawn()
            .context("start helper")?;
        Ok(())
    }

    /// Makes the role's memory resident, starts its children, reports
    /// `ready <pid> <image bytes>` and waits until stdin is closed.
    fn helper(args: &[String]) -> Result<()> {
        let (scenario, variant, role_index) = role_args(args)?;
        let role = scenario.roles[role_index];
        let dir = env_dir()?;
        let tag = std::env::var(ENV_TAG).with_context(|| format!("{ENV_TAG} not set"))?;

        let mut keep_private = Vec::new();
        let mut image_bytes = 0;
        if variant == Variant::Loaded {
            if role.private {
                // Writing every byte makes every page resident and private.
                keep_private = vec![1u8; SIZE];
            }
            if role.files {
                let view = map_file(&data_file(&dir, scenario), PAGE_READONLY)?;
                touch(view, SIZE, None);
                let image = map_file(&image_file(&dir, scenario), PAGE_READONLY | SEC_IMAGE)?;
                image_bytes = touch_allocation(image);
            }
            match role.section {
                // Every scenario writes different contents, as different shared
                // buffers would hold.
                Some(SectionUse::Create) => touch(
                    create_section(&tag, scenario)?,
                    SIZE,
                    Some(scenario_number(scenario)),
                ),
                Some(SectionUse::Open) => touch(open_section(&tag, scenario)?, SIZE, None),
                None => {}
            }
        }

        let mut children = Vec::new();
        for &child in role.children {
            let mut process = helper_command(&dir, scenario, variant, child)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("start child")?;
            let stdout = process.stdout.take().context("child stdout")?;
            let mut stdout = BufReader::new(stdout);
            read_ready(&mut stdout)?;
            children.push(process);
        }

        println!("ready {} {image_bytes}", std::process::id());
        io::stdout().flush()?;
        // Wait for the runner to close stdin.
        io::stdin().read_to_end(&mut Vec::new())?;

        for mut child in children {
            drop(child.stdin.take());
            child.wait()?;
        }
        std::hint::black_box(&keep_private);
        Ok(())
    }

    /// Maps a whole file read-only; the mapping stays until the process exits.
    fn map_file(
        path: &Path,
        protection: windows::Win32::System::Memory::PAGE_PROTECTION_FLAGS,
    ) -> Result<*mut u8> {
        let file = OpenOptions::new()
            .access_mode(IMAGE_FILE_ACCESS)
            .open(path)
            .with_context(|| format!("open {}", path.display()))?;
        // SAFETY: the file handle is valid for the call; the returned section handle
        // is deliberately left open for the life of the process.
        let section = unsafe {
            CreateFileMappingW(HANDLE(file.as_raw_handle()), None, protection, 0, 0, None)
        }
        .with_context(|| format!("map {}", path.display()))?;
        map_view(section, FILE_MAP_READ)
    }

    fn create_section(tag: &str, scenario: &Scenario) -> Result<*mut u8> {
        // SAFETY: a pagefile-backed section with a valid name; the handle stays open
        // for the life of the process.
        let section = unsafe {
            CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                None,
                PAGE_READWRITE,
                0,
                SIZE as u32,
                &HSTRING::from(section_name(tag, scenario)),
            )
        }
        .context("create section")?;
        map_view(section, FILE_MAP_ALL_ACCESS)
    }

    fn open_section(tag: &str, scenario: &Scenario) -> Result<*mut u8> {
        // SAFETY: the name is a valid string; the handle stays open for the life of
        // the process.
        let section = unsafe {
            OpenFileMappingW(
                FILE_MAP_READ.0,
                false,
                &HSTRING::from(section_name(tag, scenario)),
            )
        }
        .context("open section")?;
        map_view(section, FILE_MAP_READ)
    }

    fn map_view(
        section: HANDLE,
        access: windows::Win32::System::Memory::FILE_MAP,
    ) -> Result<*mut u8> {
        // SAFETY: `section` is a valid section handle; the whole section is mapped.
        let view = unsafe { MapViewOfFile(section, access, 0, 0, 0) };
        ensure!(!view.Value.is_null(), "MapViewOfFile failed");
        Ok(view.Value.cast())
    }

    /// Reads one byte of every page, or writes `fill` to it, so that every page is
    /// resident.
    fn touch(view: *mut u8, len: usize, fill: Option<u8>) {
        let mut sum = 0u8;
        for offset in (0..len).step_by(PAGE) {
            // SAFETY: `view` maps at least `len` bytes, writable when `fill` is set.
            unsafe {
                let p = view.add(offset);
                if let Some(fill) = fill {
                    p.write_volatile(fill);
                } else {
                    sum = sum.wrapping_add(p.read_volatile());
                }
            }
        }
        std::hint::black_box(sum);
    }

    /// Reads every accessible page of a mapped image; returns the bytes touched.
    fn touch_allocation(base: *mut u8) -> u64 {
        let mut touched = 0;
        let mut address = base;
        loop {
            let mut mbi = MEMORY_BASIC_INFORMATION::default();
            // SAFETY: `mbi` is a valid, writable MEMORY_BASIC_INFORMATION.
            let written = unsafe {
                VirtualQuery(
                    Some(address as *const c_void),
                    &mut mbi,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if written == 0 || mbi.AllocationBase != base.cast() {
                return touched;
            }
            let readable = mbi.State == MEM_COMMIT
                && mbi.Protect != PAGE_NOACCESS
                && (mbi.Protect & PAGE_GUARD).0 == 0;
            if readable {
                touch(address, mbi.RegionSize, None);
                touched += mbi.RegionSize as u64;
            }
            // SAFETY: stays within, or one past the end of, the queried region.
            address = unsafe { address.add(mbi.RegionSize) };
        }
    }

    fn read_ready(stdout: &mut impl BufRead) -> Result<(u32, u64)> {
        let mut line = String::new();
        stdout.read_line(&mut line)?;
        let mut words = line.split_whitespace();
        match (words.next(), words.next(), words.next()) {
            (Some("ready"), Some(pid), Some(image)) => Ok((pid.parse()?, image.parse()?)),
            _ => bail!("helper did not start: {:?}", line.trim()),
        }
    }

    // ------------------------------------------------------------------- runner

    /// A top-level helper; it exits, with its children, when `stdin` is closed.
    struct Running {
        pid: u32,
        stdin: Option<ChildStdin>,
        stdout: BufReader<ChildStdout>,
    }

    /// The temporary directory and the helpers running from it; stops the helpers
    /// and deletes the directory when dropped, also on failure.
    struct Fleet {
        dir: PathBuf,
        running: Vec<Running>,
    }

    impl Drop for Fleet {
        fn drop(&mut self) {
            for r in &mut self.running {
                drop(r.stdin.take());
            }
            for r in &mut self.running {
                // EOF once the helper and its children have exited.
                let _ = io::copy(&mut r.stdout, &mut io::sink());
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
        fn start(
            &mut self,
            scenario: &Scenario,
            variant: Variant,
            role: usize,
        ) -> Result<(u32, u64)> {
            let exe = std::env::current_exe()?;
            let mut launcher = Command::new(exe)
                .args(["launch", scenario.name, variant.name(), &role.to_string()])
                .env(ENV_DIR, &self.dir)
                .env(ENV_TAG, std::process::id().to_string())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .context("start launcher")?;
            let stdin = launcher.stdin.take().context("launcher stdin")?;
            let stdout = launcher.stdout.take().context("launcher stdout")?;
            let mut running = Running {
                pid: 0,
                stdin: Some(stdin),
                stdout: BufReader::new(stdout),
            };
            let ready = read_ready(&mut running.stdout);
            launcher.wait()?;
            let (pid, image_bytes) = ready
                .with_context(|| format!("{} {} role {role}", scenario.name, variant.name()))?;
            running.pid = pid;
            self.running.push(running);
            Ok((pid, image_bytes))
        }
    }

    fn prepare(dir: &Path) -> Result<()> {
        fs::create_dir_all(dir)?;
        let exe = std::env::current_exe()?;
        for scenario in SCENARIOS {
            for variant in Variant::ALL {
                for image in Image::ALL {
                    if scenario.roles.iter().any(|r| r.image == image) {
                        fs::copy(&exe, dir.join(exe_name(scenario, variant, image)))?;
                    }
                }
            }
            if scenario.roles.iter().any(|r| r.files) {
                // Zero-length valid data: pages read as zeros without disk reads.
                File::create(data_file(dir, scenario))?.set_len(SIZE as u64)?;
                fs::copy(&exe, image_file(dir, scenario))?;
            }
        }
        Ok(())
    }

    /// The sharing breakdown of an application, as compared by the test.
    #[derive(Clone, Copy, Default)]
    struct Measured {
        private: f64,
        within_app: f64,
        with_other_apps: f64,
        unknown: f64,
        freed: f64,
    }

    impl Measured {
        fn of(app: &AppAttribution) -> Self {
            let u: &MemoryUse = &app.usage;
            Self {
                private: u.private_total() as f64,
                within_app: u.shared_within_app.fair as f64,
                with_other_apps: u.shared_with_other_apps.fair as f64,
                unknown: u.shared_unknown.fair as f64,
                freed: app.freed_if_closed() as f64,
            }
        }
    }

    struct Mib(f64);

    impl fmt::Display for Mib {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{:8.2} MiB", self.0 / MIB as f64)
        }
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

    fn run() -> ExitCode {
        match run_checks() {
            Ok(0) => {
                println!("freed_if_closed: all checks passed");
                ExitCode::SUCCESS
            }
            Ok(failures) => {
                println!("freed_if_closed: {failures} check(s) failed");
                ExitCode::FAILURE
            }
            Err(e) => {
                println!("freed_if_closed: error: {e:#}");
                ExitCode::FAILURE
            }
        }
    }

    fn run_checks() -> Result<usize> {
        let dir = std::env::temp_dir().join(format!("rwpi-freed-{}", std::process::id()));
        let mut fleet = Fleet {
            dir,
            running: Vec::new(),
        };
        prepare(&fleet.dir)?;

        // pids[scenario][variant][launch], and the resident image size per scenario.
        let mut pids = Vec::new();
        let mut image_bytes = Vec::new();
        for scenario in SCENARIOS {
            let mut image = 0;
            let mut by_variant = Vec::new();
            for variant in Variant::ALL {
                let mut launched = Vec::new();
                for &role in scenario.launches {
                    let (pid, bytes) = fleet.start(scenario, variant, role)?;
                    image = image.max(bytes);
                    launched.push(pid);
                }
                by_variant.push(launched);
            }
            pids.push(by_variant);
            image_bytes.push(image);
        }

        // "ready" means the allocations are resident. Windows can still fault
        // pages into the last helpers' working sets after they block on stdin.
        // Require a full scan followed by reuse of every helper before comparing
        // the two readings. Never retry an attribution failure.
        for attempt in 1..=3 {
            let mut collector = WorkingSetCollector::new()?;
            let mut map = ProcessMap::new();
            let mut sample = |pass: &str| -> Result<_> {
                let scan = collector.scan(&mut map)?;
                let attribution = attribute(&scan, map.apps());
                let mut helpers = std::collections::HashSet::new();
                for &pid in pids.iter().flatten().flatten() {
                    // Two launches can belong to the same application.
                    helpers.extend(app_of(&attribution, pid)?.processes.iter().copied());
                }
                let reused = helpers
                    .iter()
                    .filter(|&&i| scan.processes[i].reused)
                    .count();
                println!(
                    "\n== {pass}: scanned {} processes ({} reused) in {:.1} s; data size {}; \
                     exact share counts: {}; helper processes reused: {reused} of {}",
                    scan.processes.len(),
                    attribution.reused_processes,
                    scan.duration.as_secs_f64(),
                    Mib(SIZE as f64),
                    scan.share_counts_exact,
                    helpers.len()
                );
                Ok((attribution, reused, helpers.len()))
            };
            let (full, reused, _) = sample("full scan")?;
            ensure!(reused == 0, "full scan reused {reused} helpers");
            let (next, reused, total) = sample("scan reusing unchanged processes")?;
            if reused != total {
                println!("attempt {attempt}: only {reused} of {total} helpers reused");
                continue;
            }
            println!("\nFull scan:");
            let failures = check_scan(&full, &pids, &image_bytes)?;
            println!("\nScan reusing unchanged processes:");
            return Ok(failures + check_scan(&next, &pids, &image_bytes)?);
        }
        bail!("no scan reused every helper in three attempts")
    }

    /// Compares what the loaded copies use beyond the idle ones with what each
    /// scenario expects; returns the number of failed checks.
    fn check_scan(
        attribution: &Attribution,
        pids: &[Vec<Vec<u32>>],
        image_bytes: &[u64],
    ) -> Result<usize> {
        let mut failures = 0;
        for ((scenario, pids), &image) in SCENARIOS.iter().zip(pids).zip(image_bytes) {
            println!("\n{} (image {})", scenario.name, Mib(image as f64));
            for e in scenario.expect {
                let idle = app_of(attribution, pids[0][e.launch])?;
                let loaded = app_of(attribution, pids[1][e.launch])?;
                ensure!(
                    !idle.processes.iter().any(|i| loaded.processes.contains(i)),
                    "idle and loaded copies were grouped together"
                );
                let mut check = |what: &str, ok: bool, line: String| {
                    if !ok {
                        failures += 1;
                    }
                    println!("  {} {what:<16} {line}", if ok { "ok  " } else { "FAIL" });
                };
                for (label, app) in [("idle", idle), ("loaded", loaded)] {
                    check(
                        &format!("{label} processes"),
                        app.processes.len() == e.processes && app.inaccessible_processes == 0,
                        format!(
                            "{} '{}': {} processes ({} inaccessible), expected {}",
                            label,
                            app.image,
                            app.processes.len(),
                            app.inaccessible_processes,
                            e.processes
                        ),
                    );
                }
                let (i, l) = (Measured::of(idle), Measured::of(loaded));
                let rows = [
                    ("private", l.private - i.private, e.private),
                    ("within app", l.within_app - i.within_app, e.within_app),
                    (
                        "with other apps",
                        l.with_other_apps - i.with_other_apps,
                        e.with_other_apps,
                    ),
                    ("sharers unknown", l.unknown - i.unknown, e.unknown),
                    ("freed if closed", l.freed - i.freed, e.freed),
                ];
                for (what, delta, expected) in rows {
                    let expected = expected.bytes(image);
                    check(
                        what,
                        (delta - expected).abs() <= TOLERANCE,
                        format!(
                            "{}: measured {}, expected {}",
                            loaded.image,
                            Mib(delta),
                            Mib(expected)
                        ),
                    );
                }
            }
        }
        Ok(failures)
    }
}
