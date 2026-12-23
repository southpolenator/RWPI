//! Windows' energy estimate per process: E3 names applications, not processes
//! (an image path, the same path with a service host's group and service, a
//! package's full name, or a kernel component), so each record is matched to
//! the processes it names and shared out between them by processor time.
//!
//! Names as E3 gives them (measured):
//!
//! - `\Device\HarddiskVolume3\…\Code.exe`: an image, as an NT path.
//! - `\Device\HarddiskVolume3\Windows\System32\svchost.exe [LocalService] [bthserv]`:
//!   a service host's group and service; `[NetworkService]` or `[RPCSS]` alone is a
//!   group (or a service in a host of its own).
//! - `Microsoft.Todos_2.182.9283.0_x64__8wekyb3d8bbwe`: a package's full name
//!   (name, version, architecture, resource ID, publisher ID); its programs are
//!   in a folder of that name (`WindowsApps`), or of name and publisher ID
//!   (`SystemApps`).
//! - `System`, `System Interrupts`, `Registry`, `MemCompression`: the kernel.
//!   Interrupts are no process's.
//!
//! One name can have several records in one estimate (measured: Zed twice);
//! they add up.

use std::collections::HashMap;

use crate::model::apps::ProcessInfo;
use crate::model::power::{EnergyComponents, EnergyCycle};
use crate::model::process_map::ProcessId;

/// Each process's share of the estimate, in W for the latest cycle or Wh
/// for a period. All amounts in one instance have the same unit.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AppsEnergy {
    /// Amount by component per process instance; processes the estimate does
    /// not name are missing.
    pub processes: HashMap<ProcessId, EnergyComponents>,
    /// Share of the applications no process is known for (exited since, or
    /// interrupts).
    pub unmatched: f64,
    /// Every application in the estimate.
    pub total: f64,
    /// The interval the estimate covers (milliseconds).
    pub duration_ms: u64,
}

impl AppsEnergy {
    /// The sum for `processes` by component; `None` when the
    /// estimate names none of them.
    pub fn components_of(
        &self,
        processes: impl IntoIterator<Item = ProcessId>,
    ) -> Option<EnergyComponents> {
        processes
            .into_iter()
            .filter_map(|id| self.processes.get(&id))
            .fold(None, |sum, c| {
                let mut sum = sum.unwrap_or_default();
                sum.add_share(c, 1.);
                Some(sum)
            })
    }

    /// The sum for `processes`; `None` when the estimate names none
    /// of them.
    pub fn of(&self, processes: impl IntoIterator<Item = ProcessId>) -> Option<f64> {
        self.components_of(processes).map(|c| c.total())
    }
}

/// Integrate each estimate once, even across delayed batches and service
/// reconnects. Gaps between observed cycles contribute no energy.
pub(crate) struct EnergyPeriod {
    through: u64,
    pub wh: std::sync::Arc<AppsEnergy>,
}

impl EnergyPeriod {
    pub(crate) fn new(since: u64) -> Self {
        Self {
            through: since,
            wh: Default::default(),
        }
    }

    pub(crate) fn record(&mut self, ended_at: u64, watts: &AppsEnergy) {
        // Assume constant power within the part of a cycle after Clear.
        let ms = watts
            .duration_ms
            .min(ended_at.saturating_sub(self.through) / 10_000);
        if ms == 0 {
            return;
        }
        self.through = ended_at;
        let hours = ms as f64 / 3_600_000.;
        let wh = std::sync::Arc::make_mut(&mut self.wh);
        wh.duration_ms += ms;
        wh.total += watts.total * hours;
        wh.unmatched += watts.unmatched * hours;
        for (&id, components) in &watts.processes {
            wh.processes
                .entry(id)
                .or_default()
                .add_share(components, hours);
        }
    }
}

/// A process to match records with, and its weight in sharing a record with
/// other processes it names (its processor time).
pub struct EnergyProcess<'a> {
    pub info: &'a ProcessInfo,
    pub weight: f64,
}

/// What an E3 record names.
#[derive(Debug, PartialEq, Eq)]
enum Named<'a> {
    /// An image (NT path), and the bracketed names after it: a service host's
    /// group and service, or one of them.
    Image { path: &'a str, tags: Vec<&'a str> },
    /// A package's full name, split into its name and publisher ID.
    Package {
        full: &'a str,
        name: &'a str,
        publisher: &'a str,
    },
    /// A kernel component, by its process name (none for interrupts).
    Kernel(&'a str),
}

fn named(app: &str) -> Named<'_> {
    if app.starts_with('\\') {
        let (path, rest) = app.split_once(" [").unwrap_or((app, ""));
        let tags = rest
            .split(['[', ']'])
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        return Named::Image { path, tags };
    }
    // Name_Version_Architecture_ResourceId_PublisherId: five parts, the
    // resource ID often empty ("__").
    let parts: Vec<&str> = app.split('_').collect();
    if parts.len() == 5 && !parts[0].is_empty() && !parts[4].is_empty() {
        return Named::Package {
            full: app,
            name: parts[0],
            publisher: parts[4],
        };
    }
    Named::Kernel(match app {
        "MemCompression" => "Memory Compression",
        other => other,
    })
}

/// Shares `cycle`'s application records out between `processes`; `to_dos`
/// turns E3's NT paths into the processes' (`C:\…`).
pub fn split_energy(
    cycle: &EnergyCycle,
    processes: &[EnergyProcess],
    to_dos: impl Fn(&str) -> Option<String>,
) -> AppsEnergy {
    let lower = |s: &str| s.to_lowercase();
    let mut by_path: HashMap<String, Vec<usize>> = HashMap::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, p) in processes.iter().enumerate() {
        if cycle.ended_at != 0 && p.info.create_time > cycle.ended_at {
            continue;
        }
        match &p.info.path {
            Some(path) => by_path.entry(lower(path)).or_default().push(i),
            None => by_name.entry(lower(&p.info.name)).or_default().push(i),
        }
    }
    let mut energy = AppsEnergy {
        duration_ms: cycle.duration_ms,
        ..AppsEnergy::default()
    };
    for record in cycle.records.iter().filter(|r| !r.is_rail()) {
        let power = cycle.power_of(record);
        let watts = power.total();
        if watts <= 0. {
            continue;
        }
        energy.total += watts;
        let candidates: Vec<usize> = match named(&record.app) {
            Named::Image { path, tags } => {
                let of_image = to_dos(path)
                    .and_then(|dos| by_path.get(&lower(&dos)))
                    .cloned()
                    .unwrap_or_default();
                narrow_to_service(of_image, &tags, processes)
            }
            Named::Package {
                full,
                name,
                publisher,
            } => {
                let family = lower(&format!("{name}_{publisher}"));
                let full = lower(full);
                by_path
                    .iter()
                    .filter(|(path, _)| {
                        path.split('\\')
                            .any(|folder| folder == full || folder == family)
                    })
                    .flat_map(|(_, list)| list.iter().copied())
                    .collect()
            }
            Named::Kernel(name) => by_name.get(&lower(name)).cloned().unwrap_or_default(),
        };
        if candidates.is_empty() {
            energy.unmatched += watts;
            continue;
        }
        let weight: f64 = candidates.iter().map(|&i| processes[i].weight).sum();
        for &i in &candidates {
            let share = if weight > 0. {
                processes[i].weight / weight
            } else {
                1. / candidates.len() as f64
            };
            energy
                .processes
                .entry(ProcessId::of(processes[i].info))
                .or_default()
                .add_share(&power, share);
        }
    }
    energy
}

/// Of a service host's processes, those the record's last tag names: the
/// service they run, else the group on their command line (`-k <group>`);
/// all of them when neither tells.
fn narrow_to_service(
    of_image: Vec<usize>,
    tags: &[&str],
    processes: &[EnergyProcess],
) -> Vec<usize> {
    let Some(tag) = tags.last() else {
        return of_image;
    };
    let runs = |i: &usize| {
        processes[*i]
            .info
            .hosted_services()
            .iter()
            .any(|s| s.name.eq_ignore_ascii_case(tag))
    };
    let hosts: Vec<usize> = of_image.iter().copied().filter(runs).collect();
    if !hosts.is_empty() {
        return hosts;
    }
    let group = |i: &usize| {
        processes[*i].info.command_line.as_deref().is_some_and(|c| {
            let mut words = c.split_whitespace();
            while let Some(word) = words.next() {
                if word.eq_ignore_ascii_case("-k") {
                    return words.next().is_some_and(|g| g.eq_ignore_ascii_case(tag));
                }
            }
            false
        })
    };
    let in_group: Vec<usize> = of_image.iter().copied().filter(group).collect();
    if in_group.is_empty() {
        of_image
    } else {
        in_group
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::apps::Service;
    use crate::model::power::EnergyRecord;

    fn info(pid: u32, name: &str, path: Option<&str>) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: name.into(),
            create_time: u64::from(pid),
            path: path.map(Into::into),
            ..ProcessInfo::default()
        }
    }

    fn record(app: &str, cpu: u64) -> EnergyRecord {
        EnergyRecord {
            app: app.into(),
            cpu,
            ..EnergyRecord::default()
        }
    }

    fn to_dos(path: &str) -> Option<String> {
        path.strip_prefix(r"\Device\HarddiskVolume3")
            .map(|rest| format!("C:{rest}"))
    }

    #[test]
    fn period_counts_only_new_time_and_preserves_each_components_energy() {
        let id = ProcessId {
            pid: 4,
            create_time: 1,
        };
        let mut period = EnergyPeriod::new(10_000 * 30_000);
        let sample = AppsEnergy {
            duration_ms: 60_000,
            total: 12.,
            unmatched: 3.,
            processes: HashMap::from([(
                id,
                EnergyComponents {
                    cpu: 6.,
                    display: 2.,
                    other: 1.,
                    ..Default::default()
                },
            )]),
        };
        period.record(10_000 * 15_000, &sample);
        assert_eq!(period.wh.duration_ms, 0);
        period.record(10_000 * 60_000, &sample);
        assert_eq!(period.wh.duration_ms, 30_000);
        let first = period.wh.clone();
        period.record(10_000 * 60_000, &sample);
        period.record(10_000 * 90_000, &sample);
        period.record(10_000 * 240_000, &sample);
        assert_eq!(first.duration_ms, 30_000);
        assert_eq!(period.wh.duration_ms, 120_000);
        assert!((period.wh.total - 0.4).abs() < 1e-9);
        assert!((period.wh.unmatched - 0.1).abs() < 1e-9);
        let c = period.wh.processes[&id];
        assert!((c.cpu - 0.2).abs() < 1e-9);
        assert!((c.display - 2. / 30.).abs() < 1e-9);
        assert!((c.rest() - 1. / 30.).abs() < 1e-9);
        assert_eq!(
            period.wh.of([ProcessId {
                create_time: 2,
                ..id
            }]),
            None
        );
    }

    #[test]
    fn replayed_estimate_cannot_be_charged_to_a_new_process() {
        let old = info(5, "a.exe", Some(r"C:\a.exe"));
        let new = info(15, "a.exe", Some(r"C:\a.exe"));
        let processes = [&old, &new].map(|info| EnergyProcess { info, weight: 1. });
        let cycle = EnergyCycle {
            ended_at: 10,
            duration_ms: 1000,
            records: vec![record(r"\Device\HarddiskVolume3\a.exe", 1000)],
        };
        let split = split_energy(&cycle, &processes, to_dos);
        assert_eq!(split.of([ProcessId::of(&old)]), Some(1.));
        assert_eq!(split.of([ProcessId::of(&new)]), None);
    }

    #[test]
    fn reads_the_kinds_of_names() {
        assert_eq!(
            named(r"\Device\HarddiskVolume3\Windows\System32\svchost.exe [LocalService] [bthserv]"),
            Named::Image {
                path: r"\Device\HarddiskVolume3\Windows\System32\svchost.exe",
                tags: vec!["LocalService", "bthserv"],
            }
        );
        assert_eq!(
            named(r"\Device\HarddiskVolume3\Program Files\Zed\Zed.exe"),
            Named::Image {
                path: r"\Device\HarddiskVolume3\Program Files\Zed\Zed.exe",
                tags: vec![],
            }
        );
        assert_eq!(
            named("Microsoft.Todos_2.182.9283.0_x64__8wekyb3d8bbwe"),
            Named::Package {
                full: "Microsoft.Todos_2.182.9283.0_x64__8wekyb3d8bbwe",
                name: "Microsoft.Todos",
                publisher: "8wekyb3d8bbwe",
            }
        );
        assert_eq!(named("MemCompression"), Named::Kernel("Memory Compression"));
        assert_eq!(
            named("System Interrupts"),
            Named::Kernel("System Interrupts")
        );
    }

    #[test]
    fn records_go_to_the_processes_they_name_shared_by_processor_time() {
        let mut bth = info(10, "svchost.exe", Some(r"C:\Windows\System32\svchost.exe"));
        bth.services = Some(vec![Service {
            name: "bthserv".into(),
            display_name: "Bluetooth Support Service".into(),
        }]);
        let mut rpc = info(11, "svchost.exe", Some(r"C:\Windows\System32\svchost.exe"));
        rpc.command_line = Some(r"C:\Windows\system32\svchost.exe -k RPCSS -p".into());
        let code = [
            info(20, "Code.exe", Some(r"C:\Programs\Code\Code.exe")),
            info(21, "Code.exe", Some(r"C:\Programs\Code\Code.exe")),
        ];
        let todo = info(
            30,
            "Todo.exe",
            Some(
                r"C:\Program Files\WindowsApps\Microsoft.Todos_2.182.9283.0_x64__8wekyb3d8bbwe\Todo.exe",
            ),
        );
        let start = info(
            31,
            "StartMenuExperienceHost.exe",
            Some(
                r"C:\Windows\SystemApps\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\StartMenuExperienceHost.exe",
            ),
        );
        let system = info(4, "System", None);
        let processes: Vec<EnergyProcess> = [
            (&bth, 0.),
            (&rpc, 0.),
            (&code[0], 3.),
            (&code[1], 1.),
            (&todo, 0.),
            (&start, 0.),
            (&system, 0.),
        ]
        .into_iter()
        .map(|(info, weight)| EnergyProcess { info, weight })
        .collect();
        let cycle = EnergyCycle {
            ended_at: 0,
            duration_ms: 1000,
            records: vec![
                record(r"\Device\HarddiskVolume3\Windows\System32\svchost.exe [LocalService] [bthserv]", 100),
                record(r"\Device\HarddiskVolume3\Windows\System32\svchost.exe [RPCSS]", 200),
                record(r"\Device\HarddiskVolume3\Programs\Code\Code.exe", 4000),
                // A second record of one name adds up.
                record(r"\Device\HarddiskVolume3\Programs\Code\Code.exe", 400),
                record("Microsoft.Todos_2.182.9283.0_x64__8wekyb3d8bbwe", 50),
                record("Microsoft.Windows.StartMenuExperienceHost_10.0.26100.4768_neutral_neutral_cw5n1h2txyewy", 60),
                record("System", 70),
                record("System Interrupts", 500),
                record(r"\Device\HarddiskVolume3\Programs\Gone\gone.exe", 30),
                record("EMI_RAPL_Package0_PKG", 9000),
            ],
        };
        let energy = split_energy(&cycle, &processes, to_dos);
        let watts = |info: &ProcessInfo| {
            energy
                .processes
                .get(&ProcessId::of(info))
                .map(EnergyComponents::total)
        };
        let near = |a: Option<f64>, b: f64| a.is_some_and(|a| (a - b).abs() < 1e-9);
        assert!(near(watts(&bth), 0.1), "by the service it runs");
        assert!(near(watts(&rpc), 0.2), "by the group on its command line");
        // 4.4 W shared 3 : 1 by processor time.
        assert!(near(watts(&code[0]), 3.3));
        assert!(near(watts(&code[1]), 1.1));
        assert!(near(watts(&todo), 0.05), "in its package's folder");
        assert!(near(watts(&start), 0.06), "in its package family's folder");
        assert!(near(watts(&system), 0.07));
        assert!(
            (energy.unmatched - 0.53).abs() < 1e-9,
            "interrupts and gone.exe"
        );
        assert!(
            (energy.total - 5.41).abs() < 1e-9,
            "applications, not rails"
        );
        assert!(near(
            energy.of([ProcessId::of(&code[0]), ProcessId::of(&code[1])]),
            4.4
        ));
        assert_eq!(
            energy.of([ProcessId {
                pid: 99,
                create_time: 99
            }]),
            None
        );
    }

    #[test]
    fn a_record_for_processes_without_processor_time_is_shared_evenly() {
        let a = info(1, "a.exe", Some(r"C:\a.exe"));
        let b = info(2, "a.exe", Some(r"C:\a.exe"));
        let processes = [
            EnergyProcess {
                info: &a,
                weight: 0.,
            },
            EnergyProcess {
                info: &b,
                weight: 0.,
            },
        ];
        let cycle = EnergyCycle {
            ended_at: 0,
            duration_ms: 1000,
            records: vec![record(r"\Device\HarddiskVolume3\a.exe", 1000)],
        };
        let energy = split_energy(&cycle, &processes, to_dos);
        assert_eq!(energy.processes[&ProcessId::of(&a)].total(), 0.5);
        assert_eq!(energy.processes[&ProcessId::of(&b)].total(), 0.5);
    }

    #[test]
    fn components_are_kept_per_process_and_add_up_per_application() {
        let a = info(1, "a.exe", Some(r"C:\a.exe"));
        let b = info(2, "a.exe", Some(r"C:\a.exe"));
        let processes = [
            EnergyProcess {
                info: &a,
                weight: 3.,
            },
            EnergyProcess {
                info: &b,
                weight: 1.,
            },
        ];
        let cycle = EnergyCycle {
            ended_at: 0,
            duration_ms: 2000,
            records: vec![EnergyRecord {
                app: r"\Device\HarddiskVolume3\a.exe".into(),
                cpu: 4000,
                gpu: 800,
                display: 2000,
                network: 400,
                loss: 200,
                ..EnergyRecord::default()
            }],
        };
        let energy = split_energy(&cycle, &processes, to_dos);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // 2 W of CPU, 0.4 W GPU, 1 W display, 0.2 W network, 0.1 W losses,
        // shared 3 : 1.
        let pa = energy.processes[&ProcessId::of(&a)];
        assert!(near(pa.cpu, 1.5) && near(pa.display, 0.75), "{pa:?}");
        assert!(near(pa.gpu, 0.3) && near(pa.network, 0.15), "{pa:?}");
        assert!(near(pa.rest(), 0.075), "{pa:?}");
        let both = energy
            .components_of([ProcessId::of(&a), ProcessId::of(&b)])
            .expect("named");
        assert!(near(both.cpu, 2.) && near(both.display, 1.), "{both:?}");
        assert!(near(both.total(), 3.7), "{both:?}");
        assert!(near(energy.total, 3.7));
    }
}
