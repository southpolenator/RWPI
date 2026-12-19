//! The one map of processes to applications that every per-application figure is
//! grouped by, so CPU, memory and every other page agree on which application a
//! process belongs to.
//!
//! [`ProcessMap`] is updated in place from every reading of the process list (each
//! reading is a complete list, so an instance missing from it has exited) and from
//! processes known only from exit tracking. Whoever computes per-application data
//! first updates the map from the reading the data comes from and then groups by
//! [`ProcessMap::apps`], so every process in the data is in the map. Exited
//! processes stay in the map for a while, and as long as a running process descends
//! from them, so a child keeps its application when its parent exits.

use std::collections::{HashMap, HashSet};

use crate::model::apps::{group_processes, AppGroup, ProcessInfo};
use crate::model::roles::process_roles;

/// How long an exited process stays in the map at least (FILETIME units: 10 s).
pub const EXITED_RETENTION: u64 = 10 * 10_000_000;

/// A process instance: PIDs are reused, a PID with its creation time is not.
#[derive(
    Debug,
    Clone,
    Copy,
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
#[rkyv(derive(Hash, PartialEq, Eq))]
pub struct ProcessId {
    pub pid: u32,
    pub create_time: u64,
}

impl ProcessId {
    pub fn of(info: &ProcessInfo) -> Self {
        Self {
            pid: info.pid,
            create_time: info.create_time,
        }
    }
}

/// Applications and their processes at one moment.
#[derive(Debug, Clone, Default)]
pub struct AppMap {
    /// `AppGroup::processes` index the list the map was made of.
    groups: Vec<AppGroup>,
    roles: Vec<Option<String>>,
    group_of: Vec<usize>,
    index: HashMap<ProcessId, usize>,
}

/// The applications of a list of processes, from an [`AppMap`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Membership {
    /// Only applications with a process in the list; `AppGroup::processes`
    /// index the list.
    pub groups: Vec<AppGroup>,
    /// Index into `groups` of every process in the list.
    pub group_of: Vec<usize>,
    /// Role of every process in the list; see [`crate::model::roles`].
    pub roles: Vec<Option<String>>,
}

impl AppMap {
    /// The applications of `processes` grouped all together; how the map groups,
    /// and a map for a one-off list.
    pub fn of(processes: &[ProcessInfo]) -> Self {
        let grouping = group_processes(processes);
        let roles = process_roles(processes, &grouping);
        let ids: Vec<ProcessId> = processes.iter().map(ProcessId::of).collect();
        Self {
            index: ids.iter().enumerate().map(|(i, &id)| (id, i)).collect(),
            groups: grouping.groups,
            roles,
            group_of: grouping.group_of,
        }
    }

    pub fn groups(&self) -> &[AppGroup] {
        &self.groups
    }

    /// The application of a process, by index into [`groups`](Self::groups).
    pub fn group_of(&self, id: ProcessId) -> Option<usize> {
        self.index.get(&id).map(|&i| self.group_of[i])
    }

    /// The applications of `processes`, in the order they appear. A process not
    /// in the map (which its maintainer prevents) is grouped on its own by the
    /// same rules.
    pub fn membership(&self, processes: &[ProcessInfo]) -> Membership {
        let mut groups: Vec<AppGroup> = Vec::new();
        let mut by_key: HashMap<String, usize> = HashMap::new();
        let mut group_of = Vec::with_capacity(processes.len());
        let mut roles = Vec::with_capacity(processes.len());
        for (i, info) in processes.iter().enumerate() {
            let alone;
            let (group, role) = match self.index.get(&ProcessId::of(info)) {
                Some(&m) => (&self.groups[self.group_of[m]], self.roles[m].clone()),
                None => {
                    alone = AppMap::of(std::slice::from_ref(info));
                    (&alone.groups[0], alone.roles[0].clone())
                }
            };
            let g = match by_key.get(&group.key) {
                Some(&g) => g,
                None => {
                    groups.push(AppGroup {
                        processes: Vec::new(),
                        ..group.clone()
                    });
                    by_key.insert(group.key.clone(), groups.len() - 1);
                    groups.len() - 1
                }
            };
            groups[g].processes.push(i);
            group_of.push(g);
            roles.push(role);
        }
        Membership {
            groups,
            group_of,
            roles,
        }
    }
}

/// Links involving an exited instance. The table already has live parent links.
#[derive(Default)]
pub struct Ancestry {
    pub parents: HashMap<ProcessId, ProcessId>,
    pub exited: HashMap<ProcessId, ExitedAncestor>,
}

pub struct ExitedAncestor {
    pub name: String,
    pub app_key: String,
}

struct Entry {
    /// Last observation or recorded exit, never the later discovery of an absence.
    alive_until: u64,
    info: ProcessInfo,
    /// When it was found to have exited (FILETIME units); `None` while running.
    exited: Option<u64>,
}

/// Every running process and recently exited one, and the applications they form;
/// see the module documentation.
#[derive(Default)]
pub struct ProcessMap {
    entries: HashMap<ProcessId, Entry>,
    apps: AppMap,
}

impl ProcessMap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes in a complete list of the running processes, read at `now` (FILETIME
    /// units): new ones are added, known ones get their current identity (windows
    /// and services change), and those missing have exited.
    pub fn update(&mut self, running: &[ProcessInfo], now: u64) {
        let live: HashSet<ProcessId> = running.iter().map(ProcessId::of).collect();
        for entry in self.entries.values_mut() {
            if entry.exited.is_none() && !live.contains(&ProcessId::of(&entry.info)) {
                entry.exited = Some(now);
            }
        }
        for info in running {
            self.entries.insert(
                ProcessId::of(info),
                Entry {
                    info: info.clone(),
                    exited: None,
                    alive_until: now,
                },
            );
        }
        self.prune(now);
        self.regroup();
    }

    /// Takes in processes known to have exited (from exit tracking); those it
    /// already knows keep what it knows of them.
    pub fn add_exited(&mut self, exited: &[ProcessInfo], now: u64) {
        self.add_exited_at(exited.iter().map(|info| (info, 0)), now);
    }

    pub(crate) fn add_exited_at<'a>(
        &mut self,
        exited: impl Iterator<Item = (&'a ProcessInfo, u64)>,
        now: u64,
    ) {
        let mut added = false;
        for (info, exit_time) in exited {
            let entry = self.entries.entry(ProcessId::of(info)).or_insert_with(|| {
                added = true;
                Entry {
                    info: info.clone(),
                    exited: Some(now),
                    alive_until: exit_time,
                }
            });
            entry.exited.get_or_insert(now);
            if exit_time != 0 {
                entry.alive_until = exit_time;
            }
        }
        if added {
            self.regroup();
        }
    }

    /// Only include links supported by the parent's observed lifetime. A PID
    /// alone cannot bridge a gap between samples, even for a retained entry.
    pub fn ancestry(&self) -> Ancestry {
        let mut result = Ancestry::default();
        if self.entries.values().all(|entry| entry.exited.is_none()) {
            return result;
        }
        let mut by_pid = HashMap::<u32, Vec<ProcessId>>::new();
        for &id in self.entries.keys() {
            if id.create_time != 0 {
                by_pid.entry(id.pid).or_default().push(id);
            }
        }
        for (&child, entry) in &self.entries {
            let pid = entry.info.parent_pid;
            if pid == 0 || pid == child.pid {
                continue;
            }
            let Some(parent) = by_pid
                .get(&pid)
                .into_iter()
                .flatten()
                .copied()
                .filter(|id| id.create_time <= child.create_time)
                .max_by_key(|id| id.create_time)
            else {
                continue;
            };
            let p = &self.entries[&parent];
            if p.exited.is_some() {
                if p.alive_until < child.create_time {
                    continue;
                }
                result
                    .exited
                    .entry(parent)
                    .or_insert_with(|| ExitedAncestor {
                        name: p.info.name.clone(),
                        app_key: self
                            .apps
                            .group_of(parent)
                            .map(|i| self.apps.groups()[i].key.clone())
                            .unwrap_or_default(),
                    });
            } else if entry.exited.is_none() {
                continue;
            }
            result.parents.insert(child, parent);
        }
        result
    }

    pub fn apps(&self) -> &AppMap {
        &self.apps
    }

    pub(crate) fn contains(&self, id: ProcessId) -> bool {
        self.entries.contains_key(&id)
    }

    pub(crate) fn identities(&self) -> impl Iterator<Item = &ProcessInfo> {
        self.entries.values().map(|entry| &entry.info)
    }

    pub fn running(&self) -> impl Iterator<Item = ProcessId> + '_ {
        self.entries
            .iter()
            .filter_map(|(&id, entry)| entry.exited.is_none().then_some(id))
    }

    /// Forgets processes that exited more than [`EXITED_RETENTION`] ago, unless a
    /// running process descends from them.
    fn prune(&mut self, now: u64) {
        let by_pid: HashMap<u32, Vec<&ProcessInfo>> =
            self.entries
                .values()
                .fold(HashMap::new(), |mut by_pid, entry| {
                    by_pid.entry(entry.info.pid).or_default().push(&entry.info);
                    by_pid
                });
        let mut ancestors: HashSet<ProcessId> = HashSet::new();
        for entry in self.entries.values().filter(|e| e.exited.is_none()) {
            let mut child = &entry.info;
            // The parent is the latest process with the parent PID created before
            // the child (PIDs are reused).
            while let Some(parent) = by_pid
                .get(&child.parent_pid)
                .and_then(|same_pid| {
                    same_pid
                        .iter()
                        .filter(|p| p.create_time <= child.create_time && p.pid != child.pid)
                        .max_by_key(|p| p.create_time)
                })
                .copied()
            {
                if !ancestors.insert(ProcessId::of(parent)) {
                    break;
                }
                child = parent;
            }
        }
        self.entries.retain(|id, entry| match entry.exited {
            None => true,
            Some(at) => now.saturating_sub(at) < EXITED_RETENTION || ancestors.contains(id),
        });
    }

    /// Every process the map knows, in the order it groups them:
    /// `AppMap::of(&map.known())` groups exactly as [`ProcessMap::apps`] (what a
    /// scan in the service needs to group as the UI does).
    pub fn known(&self) -> Vec<ProcessInfo> {
        let mut entries: Vec<&Entry> = self.entries.values().collect();
        // Exited processes first: grouping finds parents by PID, and a running
        // process that reused an exited one's PID must win. Otherwise oldest
        // first, so the order (and with it every result) does not depend on the
        // hash map.
        entries.sort_by_key(|e| (e.exited.is_none(), e.info.create_time, e.info.pid));
        entries.into_iter().map(|e| e.info.clone()).collect()
    }

    fn regroup(&mut self) {
        self.apps = AppMap::of(&self.known());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::apps::AppKind;

    fn process(pid: u32, parent_pid: u32, name: &str, create_time: u64) -> ProcessInfo {
        ProcessInfo {
            pid,
            name: name.into(),
            parent_pid,
            create_time,
            ..Default::default()
        }
    }

    fn key_of(map: &ProcessMap, info: &ProcessInfo) -> Option<String> {
        let g = map.apps().group_of(ProcessId::of(info))?;
        Some(map.apps().groups()[g].key.clone())
    }

    #[test]
    fn groups_as_grouping_the_list_does() {
        let procs = vec![
            process(10, 1, "code.exe", 1),
            process(11, 10, "code.exe", 2),
            process(12, 10, "node.exe", 3),
            process(20, 1, "notepad.exe", 4),
        ];
        let mut map = ProcessMap::new();
        map.update(&procs, 100);
        let expected = group_processes(&procs);
        for (i, p) in procs.iter().enumerate() {
            assert_eq!(
                key_of(&map, p),
                Some(expected.groups[expected.group_of[i]].key.clone())
            );
        }
        assert_eq!(map.apps().groups().len(), 2);
    }

    #[test]
    fn a_child_keeps_its_application_when_its_parent_exits() {
        let parent = process(10, 1, "code.exe", 1);
        let child = process(12, 10, "node.exe", 3);
        let mut map = ProcessMap::new();
        map.update(&[parent.clone(), child.clone()], 100);
        assert_eq!(key_of(&map, &child).as_deref(), Some("app:code.exe"));

        // Long after the parent exited, the child still runs.
        map.update(std::slice::from_ref(&child), 200);
        map.update(std::slice::from_ref(&child), 200 + 10 * EXITED_RETENTION);
        assert_eq!(key_of(&map, &child).as_deref(), Some("app:code.exe"));

        // Once the child is gone too, both are forgotten after the retention.
        map.update(&[], 300 + 10 * EXITED_RETENTION);
        assert!(key_of(&map, &child).is_some(), "kept for a while");
        map.update(&[], 300 + 12 * EXITED_RETENTION);
        assert!(key_of(&map, &child).is_none());
        assert!(key_of(&map, &parent).is_none());
    }

    #[test]
    fn an_exited_process_without_running_descendants_is_kept_for_the_retention() {
        let a = process(10, 1, "a.exe", 1);
        let mut map = ProcessMap::new();
        map.update(std::slice::from_ref(&a), 100);
        map.update(&[], 200);
        assert!(key_of(&map, &a).is_some());
        map.update(&[], 200 + EXITED_RETENTION);
        assert!(key_of(&map, &a).is_none());
    }

    #[test]
    fn a_reused_pid_is_a_different_process() {
        let old = process(10, 1, "old.exe", 1);
        let new = process(10, 1, "new.exe", 50);
        let mut map = ProcessMap::new();
        map.update(std::slice::from_ref(&old), 100);
        map.update(std::slice::from_ref(&new), 200);
        assert_eq!(key_of(&map, &old).as_deref(), Some("app:old.exe"));
        assert_eq!(key_of(&map, &new).as_deref(), Some("app:new.exe"));
    }

    #[test]
    fn processes_known_only_from_exit_tracking_are_grouped_under_their_parent() {
        let parent = process(10, 1, "code.exe", 1);
        let short_lived = process(30, 10, "git.exe", 5);
        let mut map = ProcessMap::new();
        map.update(std::slice::from_ref(&parent), 100);
        map.add_exited(std::slice::from_ref(&short_lived), 110);
        assert_eq!(key_of(&map, &short_lived).as_deref(), Some("app:code.exe"));
    }

    #[test]
    fn ancestry_needs_evidence_of_a_parent_alive_at_creation() {
        let root = process(1, 0, "root.exe", 1);
        let parent = process(2, 1, "launcher.exe", 2);
        let child = process(3, 2, "browser.exe", 5);
        let replacement = process(2, 0, "other.exe", 8);
        let mut map = ProcessMap::new();
        map.update(&[root.clone(), parent.clone()], 3);
        let running = [root.clone(), child.clone(), replacement];
        map.update(&running, 10);
        assert!(!map.ancestry().parents.contains_key(&ProcessId::of(&child)));
        map.add_exited_at([(&parent, 6)].into_iter(), 10);
        map.update(&running, 20 + EXITED_RETENTION);
        let chain = map.ancestry();
        let middle = chain.parents[&ProcessId::of(&child)];
        assert_eq!(middle, ProcessId::of(&parent));
        assert_eq!(chain.exited[&middle].name, "launcher.exe");
        assert_eq!(chain.parents[&middle], ProcessId::of(&root));
    }

    #[test]
    fn identity_changes_regroup_a_running_process() {
        let parent = process(10, 1, "code.exe", 1);
        let mut child = process(12, 10, "game.exe", 3);
        let mut map = ProcessMap::new();
        map.update(&[parent.clone(), child.clone()], 100);
        assert_eq!(key_of(&map, &child).as_deref(), Some("app:code.exe"));
        // It opened a window: a program launched from the parent.
        child.has_window = true;
        map.update(&[parent, child.clone()], 200);
        assert_eq!(key_of(&map, &child).as_deref(), Some("app:game.exe"));
    }

    #[test]
    fn membership_lists_the_applications_of_a_list_in_its_order() {
        let procs = vec![
            process(10, 1, "code.exe", 1),
            process(20, 1, "notepad.exe", 2),
            process(11, 10, "code.exe", 3),
        ];
        let mut map = ProcessMap::new();
        map.update(&procs, 100);
        let unknown = process(40, 1, "late.exe", 9);
        let m = map
            .apps()
            .membership(&[procs[2].clone(), unknown, procs[1].clone()]);
        let keys: Vec<&str> = m.groups.iter().map(|g| g.key.as_str()).collect();
        assert_eq!(keys, ["app:code.exe", "app:late.exe", "app:notepad.exe"]);
        assert_eq!(m.group_of, [0, 1, 2]);
        assert!(m.groups.iter().all(|g| g.kind == AppKind::Application));
        assert_eq!(m.groups[0].processes, [0]);
    }
}
