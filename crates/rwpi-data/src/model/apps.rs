//! Grouping of processes into what a user recognises: applications, Windows
//! services, Windows components and the kernel.
//!
//! Every process first gets a kind of its own:
//! - kernel: the System process and the minimal processes the kernel creates
//!   (Registry, Secure System, Memory Compression);
//! - service: it hosts at least one running Windows service;
//! - Windows component: its image is in the Windows directory;
//! - application: anything else.
//!
//! Applications then take in the processes they start (renderers, helpers, language
//! servers, consoles), recursively, so an application is everything that goes away
//! when it is closed. A child with a visible window of its own and a different image
//! than its parent is a separate program that was merely launched from it, and
//! starts its own group. Services take in their children too, except generic hosts
//! (`svchost.exe`), which start unrelated COM servers and apps. Windows components
//! such as Explorer start almost every user program, so they take in nothing.
//!
//! Top-level processes of the same kind and image form one group, e.g. several
//! independently started instances of one program.

use std::collections::HashMap;

/// PID of the System process, which hosts kernel threads.
pub const SYSTEM_PID: u32 = 4;

/// Processes without a user-mode image that the kernel creates as children of System.
const KERNEL_PROCESSES: [&str; 3] = ["Registry", "Secure System", "Memory Compression"];

/// Whether a process belongs to the kernel: System itself or a minimal process the
/// kernel creates under it.
pub fn is_kernel_process(pid: u32, parent_pid: u32, name: &str) -> bool {
    pid == SYSTEM_PID || (parent_pid == SYSTEM_PID && KERNEL_PROCESSES.contains(&name))
}

/// Hosts services from many unrelated DLLs; its children are not part of them.
pub(crate) const GENERIC_SERVICE_HOST: &str = "svchost.exe";

#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub enum AppKind {
    #[default]
    Application,
    Service,
    /// Part of Windows: an image from the Windows directory that is not a service.
    Windows,
    Kernel,
}

impl AppKind {
    pub const ALL: [AppKind; 4] = [
        AppKind::Application,
        AppKind::Service,
        AppKind::Windows,
        AppKind::Kernel,
    ];

    pub fn label(self) -> &'static str {
        match self {
            AppKind::Application => "Application",
            AppKind::Service => "Windows service",
            AppKind::Windows => "Windows component",
            AppKind::Kernel => "Windows kernel",
        }
    }
}

/// A running Windows service.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct Service {
    /// Short name, e.g. `wuauserv`.
    pub name: String,
    /// Name shown in the Services console, e.g. `Windows Update`.
    pub display_name: String,
}

/// What is known about a process's identity and origin.
#[derive(
    Debug,
    Clone,
    Default,
    PartialEq,
    Eq,
    serde::Serialize,
    serde::Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
pub struct ProcessInfo {
    pub pid: u32,
    /// Image file name, e.g. `firefox.exe`.
    pub name: String,
    /// Process that created this one; it may have exited, and its PID may have been
    /// reused by a younger process.
    pub parent_pid: u32,
    /// Creation time in any monotonic unit; used to detect reused parent PIDs.
    pub create_time: u64,
    /// Full path of the image, when known.
    pub path: Option<String>,
    /// File description from the image's version resource, e.g. `Firefox`.
    pub description: Option<String>,
    /// The image is in the Windows directory.
    pub windows_component: bool,
    /// Services running in this process. None if enumeration failed or
    /// the process was only observed through an event.
    pub services: Option<Vec<Service>>,
    /// Owns a visible, titled top-level window.
    pub has_window: bool,
    /// Titles of its windows, front-most first. Windows whose title is empty are
    /// left out but still count for `has_window`.
    pub window_titles: Vec<String>,
    /// Command line, when the process could be queried.
    pub command_line: Option<String>,
}

impl ProcessInfo {
    pub fn hosted_services(&self) -> &[Service] {
        self.services.as_deref().unwrap_or_default()
    }
}

/// Processes that belong together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AppGroup {
    /// Stable identifier across scans, e.g. `app:firefox.exe`.
    pub key: String,
    pub kind: AppKind,
    /// Display name, e.g. `Firefox` or `Windows Update`.
    pub name: String,
    /// Image file name of the main process.
    pub image: String,
    /// Image path of the main process, when known.
    pub path: Option<String>,
    /// Services hosted by the group's main processes, by display name.
    pub services: Vec<Service>,
    /// Indices into the grouped process slice, ascending.
    pub processes: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grouping {
    pub groups: Vec<AppGroup>,
    /// Group index of every process.
    pub group_of: Vec<usize>,
}

/// Groups processes into applications, services, Windows components and kernel.
pub fn group_processes(processes: &[ProcessInfo]) -> Grouping {
    let index: HashMap<u32, usize> = processes
        .iter()
        .enumerate()
        .map(|(i, p)| (p.pid, i))
        .collect();
    let parents = processes
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let &j = index.get(&p.parent_pid)?;
            // A parent created after its child is a different process that reused
            // the PID of the real, exited parent.
            (j != i && processes[j].create_time <= p.create_time).then_some(j)
        })
        .collect();
    let mut resolver = Resolver {
        processes,
        kinds: processes.iter().map(own_kind).collect(),
        parents,
        roots: vec![None; processes.len()],
        visiting: vec![false; processes.len()],
    };
    let roots: Vec<usize> = (0..processes.len()).map(|i| resolver.root(i)).collect();
    let kinds = resolver.kinds;

    // The oldest top-level process names the group.
    let mut top_level: Vec<usize> = (0..processes.len()).filter(|&i| roots[i] == i).collect();
    top_level.sort_by_key(|&i| (processes[i].create_time, processes[i].pid));
    let mut groups: Vec<AppGroup> = Vec::new();
    let mut group_index: HashMap<String, usize> = HashMap::new();
    let mut group_of_root = vec![0; processes.len()];
    for r in top_level {
        let p = &processes[r];
        let kind = kinds[r];
        let key = group_key(p, kind);
        let g = *group_index.entry(key.clone()).or_insert_with(|| {
            let mut services = p.hosted_services().to_vec();
            services.sort_by_key(|s| (s.display_name.to_lowercase(), s.name.to_lowercase()));
            groups.push(AppGroup {
                key,
                kind,
                name: display_name(p, kind, &services),
                image: p.name.clone(),
                path: p.path.clone(),
                services,
                processes: Vec::new(),
            });
            groups.len() - 1
        });
        group_of_root[r] = g;
    }

    let group_of: Vec<usize> = roots.iter().map(|&r| group_of_root[r]).collect();
    for (i, &g) in group_of.iter().enumerate() {
        groups[g].processes.push(i);
    }
    Grouping { groups, group_of }
}

fn own_kind(p: &ProcessInfo) -> AppKind {
    if is_kernel_process(p.pid, p.parent_pid, &p.name) {
        AppKind::Kernel
    } else if !p.hosted_services().is_empty() {
        AppKind::Service
    } else if p.windows_component {
        AppKind::Windows
    } else {
        AppKind::Application
    }
}

fn group_key(p: &ProcessInfo, kind: AppKind) -> String {
    let id = match kind {
        AppKind::Service => p
            .hosted_services()
            .iter()
            .map(|s| s.name.to_lowercase())
            .min()
            .unwrap_or_else(|| p.name.to_lowercase()),
        _ => p.name.to_lowercase(),
    };
    let prefix = match kind {
        AppKind::Application => "app",
        AppKind::Service => "service",
        AppKind::Windows => "windows",
        AppKind::Kernel => "kernel",
    };
    format!("{prefix}:{id}")
}

fn display_name(p: &ProcessInfo, kind: AppKind, services: &[Service]) -> String {
    match kind {
        AppKind::Kernel if p.pid == SYSTEM_PID => "NT Kernel & System".into(),
        AppKind::Kernel => p.name.clone(),
        AppKind::Service => match services {
            [] => p.name.clone(),
            [only] => service_name(only).into(),
            [first, rest @ ..] => format!("{} and {} more", service_name(first), rest.len()),
        },
        AppKind::Application | AppKind::Windows => p
            .description
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
            // Some images describe themselves by file name, e.g. `LockApp.exe`.
            .map_or_else(|| strip_exe(&p.name), strip_exe)
            .into(),
    }
}

/// Display name of a service. Per-user service instances repeat their session
/// suffix in the display name (`Clipboard User Service_278d8c`); it is dropped.
pub fn service_name(s: &Service) -> &str {
    if s.display_name.is_empty() {
        return &s.name;
    }
    let suffix = s
        .name
        .rsplit_once('_')
        .map(|(_, id)| id)
        .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_hexdigit()));
    suffix
        .and_then(|id| s.display_name.strip_suffix(id)?.strip_suffix('_'))
        .unwrap_or(&s.display_name)
}

/// `firefox.exe` → `firefox`.
fn strip_exe(name: &str) -> &str {
    match name.len().checked_sub(4) {
        Some(stem) if name.is_char_boundary(stem) && name[stem..].eq_ignore_ascii_case(".exe") => {
            &name[..stem]
        }
        _ => name,
    }
}

struct Resolver<'a> {
    processes: &'a [ProcessInfo],
    kinds: Vec<AppKind>,
    parents: Vec<Option<usize>>,
    /// Top-level process of each resolved process's group.
    roots: Vec<Option<usize>>,
    /// Processes on the current resolution path; guards against parent cycles.
    visiting: Vec<bool>,
}

impl Resolver<'_> {
    fn root(&mut self, i: usize) -> usize {
        if let Some(r) = self.roots[i] {
            return r;
        }
        self.visiting[i] = true;
        let joinable = matches!(self.kinds[i], AppKind::Application | AppKind::Windows);
        let root = match self.parents[i] {
            Some(parent) if joinable && !self.visiting[parent] => {
                let r = self.root(parent);
                if self.adopts(r, i, parent) {
                    r
                } else {
                    i
                }
            }
            _ => i,
        };
        self.visiting[i] = false;
        self.roots[i] = Some(root);
        root
    }

    /// Whether the group rooted at `root` takes in `child`, started by `parent`.
    fn adopts(&self, root: usize, child: usize, parent: usize) -> bool {
        let takes_children = match self.kinds[root] {
            AppKind::Application => true,
            AppKind::Service => !self.processes[root]
                .name
                .eq_ignore_ascii_case(GENERIC_SERVICE_HOST),
            AppKind::Windows | AppKind::Kernel => false,
        };
        let child = &self.processes[child];
        let launched_program = child.has_window
            && !child
                .name
                .eq_ignore_ascii_case(&self.processes[parent].name);
        takes_children && !launched_program
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn process(pid: u32, parent_pid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: name.into(),
            parent_pid,
            create_time: u64::from(pid),
            ..Default::default()
        }
    }

    fn windows(pid: u32, parent_pid: u32, name: &str) -> ProcessInfo {
        ProcessInfo {
            windows_component: true,
            ..process(pid, parent_pid, name)
        }
    }

    fn service(name: &str, display_name: &str) -> Service {
        Service {
            name: name.into(),
            display_name: display_name.into(),
        }
    }

    fn group_names(g: &Grouping, procs: &[ProcessInfo]) -> Vec<(AppKind, String, Vec<u32>)> {
        let mut out: Vec<_> = g
            .groups
            .iter()
            .map(|grp| {
                let pids = grp.processes.iter().map(|&i| procs[i].pid).collect();
                (grp.kind, grp.name.clone(), pids)
            })
            .collect();
        out.sort();
        out
    }

    fn group_of_pid<'a>(g: &'a Grouping, procs: &[ProcessInfo], pid: u32) -> &'a AppGroup {
        let i = procs
            .iter()
            .position(|p| p.pid == pid)
            .expect("pid present");
        &g.groups[g.group_of[i]]
    }

    #[test]
    fn kernel_processes_are_separate_kernel_groups() {
        let procs = [
            process(SYSTEM_PID, 0, "System"),
            process(100, SYSTEM_PID, "Registry"),
            windows(200, SYSTEM_PID, "smss.exe"),
        ];
        let g = group_processes(&procs);
        assert_eq!(
            group_names(&g, &procs),
            [
                (AppKind::Windows, "smss".into(), vec![200]),
                (
                    AppKind::Kernel,
                    "NT Kernel & System".into(),
                    vec![SYSTEM_PID]
                ),
                (AppKind::Kernel, "Registry".into(), vec![100]),
            ]
        );
    }

    #[test]
    fn application_takes_in_its_process_tree() {
        let mut firefox = process(10, 1, "firefox.exe");
        firefox.description = Some("Firefox".into());
        firefox.has_window = true;
        let procs = [
            windows(1, 0, "explorer.exe"),
            firefox,
            process(11, 10, "firefox.exe"),
            process(12, 11, "Firefox.exe"),
            windows(13, 10, "conhost.exe"),
            process(14, 13, "crashhelper.exe"),
        ];
        let g = group_processes(&procs);
        let ff = group_of_pid(&g, &procs, 10);
        assert_eq!(ff.kind, AppKind::Application);
        assert_eq!(ff.name, "Firefox");
        assert_eq!(ff.key, "app:firefox.exe");
        assert_eq!(ff.processes, [1, 2, 3, 4, 5]);
        assert_eq!(group_of_pid(&g, &procs, 1).kind, AppKind::Windows);
    }

    #[test]
    fn launched_program_with_window_is_its_own_application() {
        let mut child_window = process(21, 20, "notepad.exe");
        child_window.windows_component = true;
        child_window.has_window = true;
        let mut same_image_window = process(22, 20, "Code.exe");
        same_image_window.has_window = true;
        let procs = [
            process(20, 1, "Code.exe"),
            child_window,
            same_image_window,
            process(23, 21, "helper.exe"),
        ];
        let g = group_processes(&procs);
        assert_eq!(group_of_pid(&g, &procs, 20).processes, [0, 2]);
        let notepad = group_of_pid(&g, &procs, 21);
        assert_eq!(notepad.kind, AppKind::Windows);
        // Windows components do not take in children, so the helper is on its own.
        assert_eq!(notepad.processes, [1]);
        assert_eq!(group_of_pid(&g, &procs, 23).processes, [3]);
    }

    #[test]
    fn windows_components_do_not_take_in_children() {
        let procs = [
            windows(1, 0, "explorer.exe"),
            process(2, 1, "app.exe"),
            windows(3, 1, "cmd.exe"),
        ];
        let g = group_processes(&procs);
        assert_eq!(g.groups.len(), 3);
    }

    #[test]
    fn same_top_level_image_is_one_group() {
        let procs = [
            windows(1, 0, "explorer.exe"),
            process(2, 1, "chrome.exe"),
            process(3, 1, "CHROME.EXE"),
            process(5, 3, "chrome.exe"),
        ];
        let g = group_processes(&procs);
        assert_eq!(group_of_pid(&g, &procs, 2).processes, [1, 2, 3]);
        // Without a description the image name without extension is shown.
        assert_eq!(group_of_pid(&g, &procs, 2).name, "chrome");
    }

    #[test]
    fn services_are_named_by_display_name() {
        let mut host = windows(30, 5, "svchost.exe");
        host.services = Some(vec![
            service("wuauserv", "Windows Update"),
            service("BITS", "Background Intelligent Transfer Service"),
        ]);
        let mut single = windows(31, 5, "svchost.exe");
        single.services = Some(vec![service("Dnscache", "DNS Client")]);
        let procs = [windows(5, 0, "services.exe"), host, single];
        let g = group_processes(&procs);
        let multi = group_of_pid(&g, &procs, 30);
        assert_eq!(multi.kind, AppKind::Service);
        assert_eq!(
            multi.name,
            "Background Intelligent Transfer Service and 1 more"
        );
        assert_eq!(multi.key, "service:bits");
        assert_eq!(multi.services[1].name, "wuauserv");
        assert_eq!(group_of_pid(&g, &procs, 31).name, "DNS Client");
    }

    #[test]
    fn dedicated_service_takes_in_children_but_svchost_does_not() {
        let mut indexer = windows(40, 5, "SearchIndexer.exe");
        indexer.services = Some(vec![service("WSearch", "Windows Search")]);
        let mut dcom = windows(41, 5, "svchost.exe");
        dcom.services = Some(vec![service("DcomLaunch", "DCOM Server Process Launcher")]);
        let procs = [
            windows(5, 0, "services.exe"),
            indexer,
            windows(42, 40, "SearchProtocolHost.exe"),
            dcom,
            windows(43, 41, "WmiPrvSE.exe"),
        ];
        let g = group_processes(&procs);
        assert_eq!(group_of_pid(&g, &procs, 40).processes, [1, 2]);
        assert_eq!(group_of_pid(&g, &procs, 43).kind, AppKind::Windows);
        assert_eq!(group_of_pid(&g, &procs, 41).processes, [3]);
    }

    #[test]
    fn reused_parent_pid_is_ignored() {
        let mut child = process(50, 60, "child.exe");
        child.create_time = 10;
        let mut impostor = process(60, 1, "other.exe");
        impostor.create_time = 20;
        let procs = [child, impostor];
        let g = group_processes(&procs);
        assert_eq!(g.groups.len(), 2);
    }

    #[test]
    fn parent_cycles_terminate() {
        let mut a = process(70, 71, "a.exe");
        let mut b = process(71, 70, "b.exe");
        a.create_time = 5;
        b.create_time = 5;
        let procs = [a, b];
        let g = group_processes(&procs);
        let total: usize = g.groups.iter().map(|grp| grp.processes.len()).sum();
        assert_eq!(total, 2);
    }

    #[test]
    fn per_user_service_suffix_is_dropped() {
        assert_eq!(
            service_name(&service("cbdhsvc_278d8c", "Clipboard User Service_278d8c")),
            "Clipboard User Service"
        );
        assert_eq!(
            service_name(&service("Some_Service", "Some_Service")),
            "Some_Service"
        );
        assert_eq!(service_name(&service("wuauserv", "")), "wuauserv");
    }

    #[test]
    fn description_naming_the_file_drops_extension() {
        let mut p = windows(80, 1, "LockApp.exe");
        p.description = Some("LockApp.exe".into());
        let procs = [p];
        assert_eq!(group_processes(&procs).groups[0].name, "LockApp");
    }

    #[test]
    fn strips_exe_extension() {
        assert_eq!(strip_exe("cargo.exe"), "cargo");
        assert_eq!(strip_exe("Code.EXE"), "Code");
        assert_eq!(strip_exe("vmmem"), "vmmem");
        assert_eq!(strip_exe(".exe"), "");
    }
}
