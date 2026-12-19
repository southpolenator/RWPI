//! Project sorted process rows into a forest. Inserting rows in sort order
//! gives every sibling list (including the roots) the page's existing order.
use std::collections::{HashMap, HashSet};

use super::{
    Ancestry, ApplicationsView, ProcessId, ProcessIdentity, RowCells, Selection, TableRow,
    TableSource,
};
use crate::i18n as tr;
use gpui::{div, prelude::*, px};

#[derive(Clone, Copy, Debug)]
pub(super) struct Branch {
    pub depth: usize,
    /// Nearest selectable parent for keyboard navigation.
    pub parent: Option<ProcessId>,
    /// Immediate parent omitted from the path in compact mode.
    pub skipped: Option<ProcessId>,
    /// Windows reports a PID, but neither this sample nor history identifies it.
    pub missing_parent: Option<u32>,
    /// Leaves have no expander.
    pub expanded: Option<bool>,
}

#[derive(Default)]
pub(super) struct Tree {
    pub branches: HashMap<ProcessId, Branch>,
    /// Totals include filtered processes even under collapsed branches.
    pub all: Vec<TableRow>,
    pub opened: HashSet<ProcessId>,
}

impl ApplicationsView {
    pub(super) fn ancestor_row(&self, row: usize, id: ProcessId) -> Option<RowCells> {
        let ancestor = self.ancestry.exited.get(&id)?;
        let branch = self.tree.as_ref()?.branches.get(&id)?;
        let label = format!("{} · {}", ancestor.name, tr::exited_lower());
        let tip = format!("{label} · PID {}", id.pid);
        let name = super::name_cell()
            .id(("exited-ancestor", row))
            .pl(px(8.
                + super::EXPANDER * (branch.depth + 1) as f32
                + if self.processes { 0. } else { super::KIND_ICON }))
            .tooltip(self.row_tooltip(tip.clone()))
            .child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .child(if self.processes { label } else { tip }),
            );
        let pid = if self.processes {
            crate::components::table::cell(id.pid.to_string(), true)
        } else {
            div()
        };
        Some(RowCells::new(name, None, pid).dim(true))
    }

    pub(super) fn process_branch(&self, selection: &Selection) -> Option<(ProcessId, Branch)> {
        let Selection::Process(id) = selection else {
            return None;
        };
        Some((*id, *self.tree.as_ref()?.branches.get(id)?))
    }

    pub(super) fn set_branch(&mut self, id: ProcessId, expanded: bool) {
        if expanded {
            self.list.collapsed.remove(&id);
        } else {
            self.list.collapsed.insert(id);
            // A mouse collapse can hide the keyboard cursor.
            if let (Some(tree), Some(Selection::Process(cursor))) =
                (&self.tree, self.list.cursor.as_ref())
            {
                let mut cursor = *cursor;
                while let Some(parent) = tree.branches.get(&cursor).and_then(|b| b.parent) {
                    if parent == id {
                        self.list.cursor = Some(Selection::Process(id));
                        break;
                    }
                    cursor = parent;
                }
            }
        }
    }
}

impl Tree {
    pub(super) fn arrange(
        source: &impl TableSource,
        rows: &mut Vec<TableRow>,
        collapsed: &HashSet<ProcessId>,
        reveal: Option<&Selection>,
        ancestry: Option<&Ancestry>,
        show_ancestors: bool,
    ) -> Self {
        let mut tree = Self::default();
        let all = std::mem::take(rows);
        rows.reserve(all.len());
        // Application headers delimit independent forests. Processes has
        // no headers, so the parent may belong to another application.
        let mut nodes = Vec::new();
        // Look up parents in the entire sample. A parent outside the current
        // application or hidden by a filter is still a known process.
        let mut sample = HashMap::<u32, Vec<ProcessIdentity>>::new();
        for app in 0..source.app_count() {
            for &index in source.app(app).processes {
                let p = source.process(index);
                sample.entry(p.pid).or_default().push(p);
            }
        }
        let mut history = History {
            sample,
            ancestry,
            show_ancestors,
            app: None,
        };
        for &row in &all {
            match row {
                TableRow::Process { process, .. } => nodes.push((row, source.process(process))),
                TableRow::App(app) => {
                    tree.append(&nodes, rows, collapsed, reveal, &history);
                    history.app = Some(source.app(app).key);
                    rows.push(row);
                    nodes.clear();
                }
                TableRow::Ancestor(_) | TableRow::Totals | TableRow::Exited { .. } => {
                    unreachable!("tree rows list individual processes")
                }
            }
        }
        tree.append(&nodes, rows, collapsed, reveal, &history);
        tree.all = all;
        tree
    }

    fn append(
        &mut self,
        entries: &[(TableRow, ProcessIdentity)],
        rows: &mut Vec<TableRow>,
        collapsed: &HashSet<ProcessId>,
        reveal: Option<&Selection>,
        history: &History,
    ) {
        if entries.is_empty() {
            return;
        }
        let mut nodes: Vec<_> = entries.iter().map(|(row, p)| (*row, p.id())).collect();
        let indices: HashMap<_, _> = nodes
            .iter()
            .enumerate()
            .map(|(i, &(_, id))| (id, i))
            .collect();
        let direct: Vec<_> = entries
            .iter()
            .map(|(_, child)| history.parent(child))
            .collect();
        let mut parents: Vec<_> = direct
            .iter()
            .map(|id| id.and_then(|id| indices.get(&id).copied()))
            .collect();
        let order = history.connect(&mut nodes, &mut parents, indices);
        break_cycles(&mut parents, &nodes);

        if let Some(Selection::Process(id)) = reveal {
            if let Some(i) = nodes.iter().position(|(_, p)| p == id) {
                let mut parent = parents[i];
                while let Some(j) = parent {
                    self.opened.insert(nodes[j].1);
                    parent = parents[j];
                }
            }
        }

        let mut children = vec![Vec::new(); nodes.len()];
        let mut stack = Vec::new();
        for i in order.into_iter().rev() {
            match parents[i] {
                Some(j) => children[j].push(i),
                None => stack.push((i, 0, None)),
            }
        }
        // Walk iteratively so a long chain cannot exhaust the call stack.
        while let Some((i, depth, parent)) = stack.pop() {
            let (row, id) = nodes[i];
            let context = matches!(row, TableRow::Ancestor(_));
            let skipped = if !context && !history.show_ancestors && direct[i].is_none() {
                history.ancestry.and_then(|a| {
                    a.parents
                        .get(&id)
                        .copied()
                        .filter(|direct| a.exited.contains_key(direct))
                })
            } else {
                None
            };
            let missing_parent = if !context && depth == 0 && direct[i].is_none() {
                let pid = entries[i].1.parent_pid;
                (pid != 0
                    && pid != id.pid
                    && !history
                        .ancestry
                        .is_some_and(|a| a.parents.contains_key(&id)))
                .then_some(pid)
            } else {
                None
            };
            let expanded = (!context && !children[i].is_empty())
                .then(|| !collapsed.contains(&id) || self.opened.contains(&id));
            self.branches.insert(
                id,
                Branch {
                    depth,
                    parent,
                    skipped,
                    missing_parent,
                    expanded,
                },
            );
            rows.push(row);
            if context || expanded == Some(true) {
                let next_parent = if context { parent } else { Some(id) };
                stack.extend(children[i].iter().map(|&j| (j, depth + 1, next_parent)));
            }
        }
    }
}

struct History<'a> {
    sample: HashMap<u32, Vec<ProcessIdentity<'a>>>,
    ancestry: Option<&'a Ancestry>,
    show_ancestors: bool,
    app: Option<&'a str>,
}

impl History<'_> {
    fn parent(&self, child: &ProcessIdentity) -> Option<ProcessId> {
        self.sample
            .get(&child.parent_pid)?
            .iter()
            .filter(|p| p.is_parent_of(child))
            .max_by_key(|p| p.create_time)
            .map(ProcessIdentity::id)
    }

    // Fill gaps only. A measured row always takes precedence over retained
    // history, and a missing live process (e.g. filtered out) ends the path.
    fn connect(
        &self,
        nodes: &mut Vec<(TableRow, ProcessId)>,
        parents: &mut Vec<Option<usize>>,
        mut indices: HashMap<ProcessId, usize>,
    ) -> Vec<usize> {
        let Some(history) = self.ancestry.filter(|a| !a.exited.is_empty()) else {
            return (0..nodes.len()).collect();
        };
        let mut order = Vec::with_capacity(nodes.len());
        for i in 0..nodes.len() {
            order.push(i);
            if parents[i].is_some() {
                continue;
            }
            let mut child = i;
            let mut current = nodes[i].1;
            // A malformed chain of equal timestamps can cycle entirely in history.
            for _ in 0..=history.exited.len() {
                let Some(&parent) = history.parents.get(&current) else {
                    break;
                };
                if let Some(&j) = indices.get(&parent) {
                    parents[child] = Some(j);
                    break;
                }
                let Some(exited) = history.exited.get(&parent) else {
                    break;
                };
                if self.app.is_some_and(|key| key != exited.app_key) {
                    break;
                }
                if self.show_ancestors {
                    // A context row occupies its first sorted child's position.
                    let j = nodes.len();
                    indices.insert(parent, j);
                    nodes.push((TableRow::Ancestor(parent), parent));
                    parents[child] = Some(j);
                    parents.push(None);
                    order.push(j);
                    child = j;
                }
                current = parent;
            }
        }
        order
    }
}

// Equal creation timestamps can make a malformed cycle pass lifetime checks.
// Cut one edge deterministically, independent of the current column order.
fn break_cycles(parents: &mut [Option<usize>], nodes: &[(TableRow, ProcessId)]) {
    let mut visited = vec![None; parents.len()];
    for start in 0..parents.len() {
        let mut current = Some(start);
        while let Some(i) = current {
            if visited[i] == Some(start) {
                let mut root = i;
                let mut next = parents[i];
                while let Some(j) = next.filter(|&j| j != i) {
                    if nodes[j].1 < nodes[root].1 {
                        root = j;
                    }
                    next = parents[j];
                }
                parents[root] = None;
                break;
            }
            if visited[i].is_some() {
                break;
            }
            visited[i] = Some(start);
            current = parents[i];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{
        contributors, cpu, processes::process_rows, table_rows, Accounts, AppCpu, AppsCpu, Column,
        ExitInfo, ProcessCpu, RowOptions, Rows, Sort,
    };
    use super::*;

    fn sample(entries: &[(u32, u32, u64)]) -> AppsCpu {
        AppsCpu {
            apps: vec![AppCpu {
                key: "a".into(),
                processes: (0..entries.len()).collect(),
                ..Default::default()
            }],
            processes: entries
                .iter()
                .map(|&(pid, parent_pid, create_time)| ProcessCpu {
                    pid,
                    parent_pid,
                    create_time,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn id(pid: u32, create_time: u64) -> ProcessId {
        ProcessId { pid, create_time }
    }

    fn list(
        cpu: &AppsCpu,
        sort: Sort,
        query: &str,
        collapsed: &HashSet<ProcessId>,
        reveal: Option<ProcessId>,
    ) -> Rows {
        process_rows(
            &cpu::Source { cpu },
            &Accounts::new(),
            None,
            query,
            sort,
            RowOptions {
                selected: reveal.map(Selection::Process).as_ref(),
                collapsed: Some(collapsed),
                reveal: reveal.is_some(),
                ..Default::default()
            },
        )
    }

    fn order(rows: &Rows) -> Vec<(u32, usize)> {
        let tree = rows.tree.as_ref().unwrap();
        rows.targets
            .iter()
            .filter_map(|target| match target.as_ref()?.selection {
                Selection::Process(id) => Some((id.pid, tree.branches[&id].depth)),
                Selection::App(_) => None,
            })
            .collect()
    }

    #[test]
    fn sorting_keeps_subtrees_together_and_only_processes_crosses_applications() {
        let mut data = sample(&[(5, 0, 1), (7, 5, 2), (1, 5, 2), (9, 1, 3), (3, 0, 1)]);
        data.apps[0].processes = vec![0, 1, 2];
        data.apps.push(AppCpu {
            key: "b".into(),
            processes: vec![3, 4],
            ..Default::default()
        });
        let collapsed = HashSet::new();
        let desc = Sort::by(Column::Pid);
        let ascending = list(&data, desc.clicked(Column::Pid), "", &collapsed, None);
        assert_eq!(order(&ascending), [(3, 0), (5, 0), (1, 1), (9, 2), (7, 1)]);
        let descending = list(&data, desc, "", &collapsed, None);
        assert_eq!(order(&descending), [(5, 0), (7, 1), (1, 1), (9, 2), (3, 0)]);
        assert_eq!(order(&list(&data, desc, "9", &collapsed, None)), [(9, 0)]);

        let apps = table_rows(
            &cpu::Source { cpu: &data },
            &Accounts::new(),
            None,
            "",
            Sort::by(Column::Cpu),
            &["a".into(), "b".into()].into(),
            RowOptions {
                collapsed: Some(&collapsed),
                ..Default::default()
            },
        );
        assert_eq!(order(&apps), [(5, 0), (1, 1), (7, 1), (3, 0), (9, 0)]);
        assert_eq!(
            apps.tree.as_ref().unwrap().branches[&id(9, 3)].missing_parent,
            None
        );
        assert_eq!(apps.rows[0], TableRow::App(0));
        assert_eq!(apps.rows[4], TableRow::App(1));
    }

    #[test]
    fn expanded_application_sorts_individual_exits_with_running_siblings() {
        let mut data = sample(&[
            (1, 0, 1),
            (2, 1, 2),
            (3, 1, 2),
            (4, 2, 3),
            (5, 1, 2),
            (6, 1, 2),
        ]);
        for (p, usage) in data
            .processes
            .iter_mut()
            .zip([0.0, 0.3, 0.4, 0.5, 0.2, 0.1])
        {
            p.usage.user = usage;
            if p.pid != 1 && p.pid != 4 {
                p.exit = Some(ExitInfo {
                    time: 5,
                    ..Default::default()
                });
            }
        }
        let app = table_rows(
            &cpu::Source { cpu: &data },
            &Accounts::new(),
            None,
            "",
            Sort::by(Column::Cpu),
            &["a".into()].into(),
            RowOptions {
                collapsed: Some(&HashSet::new()),
                ..Default::default()
            },
        );
        assert_eq!(
            order(&app),
            [(1, 0), (3, 1), (2, 1), (4, 2), (5, 1), (6, 1)]
        );
    }

    #[test]
    fn collapse_survives_refresh_and_jumps_reopen_only_the_path() {
        let mut data = sample(&[(1, 0, 1), (2, 1, 2), (3, 2, 3), (4, 0, 1), (5, 4, 2)]);
        let collapsed = [id(1, 1), id(2, 2), id(4, 1)].into();
        let sort = Sort::by(Column::Pid);
        for _ in 0..2 {
            let rows = list(&data, sort, "", &collapsed, None);
            assert_eq!(order(&rows), [(4, 0), (1, 0)]);
            let tree = rows.tree.unwrap();
            assert_eq!(tree.branches[&id(1, 1)].expanded, Some(false));
            assert_eq!(contributors(&data.apps, &tree.all, true).count(), 5);
            data.processes.reverse();
        }
        let jump = list(&data, sort, "", &collapsed, Some(id(3, 3)));
        assert_eq!(order(&jump), [(4, 0), (1, 0), (2, 1), (3, 2)]);
        assert_eq!(jump.focus, Some(TableRow::Process { app: 0, process: 2 }));
        assert_eq!(
            jump.tree.unwrap().opened,
            HashSet::from([id(1, 1), id(2, 2)])
        );
    }

    #[test]
    fn exited_parent_and_reused_pid_have_distinct_children() {
        let mut data = sample(&[(8, 0, 1), (9, 8, 2), (8, 0, 4), (10, 8, 5), (11, 8, 3)]);
        data.processes[0].exit = Some(ExitInfo {
            time: 2,
            ..Default::default()
        });
        let sort = Sort::by(Column::Pid);
        let rows = list(&data, sort, "", &HashSet::new(), None);
        let tree = rows.tree.unwrap();
        assert_eq!(tree.branches[&id(9, 2)].parent, Some(id(8, 1)));
        assert_eq!(tree.branches[&id(10, 5)].parent, Some(id(8, 4)));
        assert_eq!(tree.branches[&id(11, 3)].parent, None);

        data.apps[0].processes.remove(0);
        let refreshed = list(&data, sort, "", &[id(8, 1)].into(), None);
        assert_eq!(order(&refreshed), [(11, 0), (9, 0), (8, 0), (10, 1)]);
    }

    #[test]
    fn retained_ancestors_bridge_multiple_exits_without_adding_actions_or_totals() {
        use rwpi_data::model::{apps::ProcessInfo, process_map::ProcessMap};

        let mut map = ProcessMap::new();
        let processes: Vec<_> = [(1, 0), (2, 1), (3, 2), (4, 3), (5, 3)]
            .into_iter()
            .map(|(pid, parent_pid)| ProcessInfo {
                pid,
                parent_pid,
                create_time: u64::from(pid),
                name: format!("p{pid}.exe"),
                ..Default::default()
            })
            .collect();
        map.update(&processes, 10);
        let live = [
            processes[0].clone(),
            processes[3].clone(),
            processes[4].clone(),
        ];
        map.update(&live, 20);
        let history = map.ancestry();
        let data = sample(&[(1, 0, 1), (4, 3, 4), (5, 3, 5), (3, 0, 7)]);
        let render = |show_ancestors, collapsed: &HashSet<ProcessId>| {
            process_rows(
                &cpu::Source { cpu: &data },
                &Accounts::new(),
                None,
                "",
                Sort::by(Column::Pid),
                RowOptions {
                    collapsed: Some(collapsed),
                    ancestry: Some(&history),
                    show_ancestors,
                    ..Default::default()
                },
            )
        };
        let compact = render(false, &HashSet::new());
        assert_eq!(order(&compact), [(3, 0), (1, 0), (5, 1), (4, 1)]);
        let branch = compact.tree.unwrap().branches[&id(4, 4)];
        assert_eq!(branch.parent, Some(id(1, 1)));
        assert_eq!(branch.skipped, Some(id(3, 3)));

        let shown = render(true, &HashSet::new());
        assert_eq!(order(&shown), [(3, 0), (1, 0), (5, 3), (4, 3)]);
        assert_eq!(shown.rows.len(), 6);
        assert_eq!(
            shown.rows[2..4],
            [TableRow::Ancestor(id(2, 2)), TableRow::Ancestor(id(3, 3))]
        );
        assert!(shown.targets[2..4].iter().all(Option::is_none));
        let tree = shown.tree.unwrap();
        assert_eq!(tree.branches[&id(4, 4)].parent, Some(id(1, 1)));
        assert_eq!(tree.branches[&id(4, 4)].skipped, None);
        assert_eq!(contributors(&data.apps, &tree.all, true).count(), 4);
        for show in [true, false] {
            let hidden = render(show, &[id(1, 1)].into());
            assert_eq!(hidden.rows.len(), 2);
        }
    }

    #[test]
    fn a_measured_exit_takes_precedence_over_retained_history() {
        use rwpi_data::model::process_map::ExitedAncestor;
        let mut data = sample(&[(1, 0, 1), (2, 1, 2), (3, 2, 3)]);
        data.processes[1].exit = Some(ExitInfo {
            time: 4,
            ..Default::default()
        });
        let history = Ancestry {
            parents: [(id(3, 3), id(2, 2)), (id(2, 2), id(1, 1))].into(),
            exited: [(
                id(2, 2),
                ExitedAncestor {
                    name: "old.exe".into(),
                    app_key: "a".into(),
                },
            )]
            .into(),
        };
        let app = |show_ancestors| {
            table_rows(
                &cpu::Source { cpu: &data },
                &Accounts::new(),
                None,
                "",
                Sort::by(Column::Cpu),
                &["a".into()].into(),
                RowOptions {
                    collapsed: Some(&HashSet::new()),
                    ancestry: Some(&history),
                    show_ancestors,
                    ..Default::default()
                },
            )
        };
        for show in [true, false] {
            let rows = app(show);
            assert_eq!(order(&rows), [(1, 0), (2, 1), (3, 2)]);
            assert_eq!(rows.rows.len(), 4);
        }
    }

    #[test]
    fn missing_launcher_is_marked_in_both_modes_without_inferring_explorer() {
        let data = sample(&[(11340, 0, 1), (11644, 24372, 2), (9044, 11644, 3)]);
        for show_ancestors in [false, true] {
            let rows = process_rows(
                &cpu::Source { cpu: &data },
                &Accounts::new(),
                None,
                "",
                Sort::by(Column::Pid),
                RowOptions {
                    collapsed: Some(&HashSet::new()),
                    ancestry: Some(&Ancestry::default()),
                    show_ancestors,
                    ..Default::default()
                },
            );
            assert_eq!(order(&rows), [(11644, 0), (9044, 1), (11340, 0)]);
            let tree = rows.tree.unwrap();
            assert_eq!(tree.branches[&id(11644, 2)].missing_parent, Some(24372));
            assert_eq!(tree.branches[&id(9044, 3)].missing_parent, None);
        }
    }

    #[test]
    fn unknown_parents_are_distinct_from_hidden_or_reused_parents() {
        let data = sample(&[
            (11340, 0, 1),
            (11644, 24372, 2),
            (4, 11644, 3),
            (24372, 0, 4),
        ]);
        let sort = Sort::by(Column::Pid);
        let roots = list(&data, sort, "", &HashSet::new(), None).tree.unwrap();
        let browser = roots.branches[&id(11644, 2)];
        assert_eq!(browser.depth, 0);
        assert_eq!(browser.missing_parent, Some(24372));
        assert_eq!(roots.branches[&id(11340, 1)].missing_parent, None);
        let filtered = list(&data, sort, "4", &HashSet::new(), None).tree.unwrap();
        assert_eq!(filtered.branches[&id(4, 3)].depth, 0);
        assert_eq!(filtered.branches[&id(4, 3)].missing_parent, None);
    }

    #[test]
    fn cycles_with_equal_timestamps_do_not_hide_rows_or_depend_on_sort_order() {
        let data = sample(&[(3, 2, 1), (2, 1, 1), (1, 3, 1)]);
        let sort = Sort::by(Column::Pid);
        for sort in [sort, sort.clicked(Column::Pid)] {
            let rows = list(&data, sort, "", &HashSet::new(), None);
            assert_eq!(order(&rows), [(1, 0), (2, 1), (3, 2)]);
        }
    }
}
