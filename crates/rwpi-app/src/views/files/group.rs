//! Build summaries from the current period without changing its attribution.
use super::{Arc, HashMap, HashSet, Row};

pub(super) type PathKey = (Option<u32>, Arc<str>);

#[derive(Clone, Default)]
pub(super) enum Branch {
    #[default]
    Single,
    Summary(Arc<Summary>),
    Child(usize),
}

pub(super) struct Summary {
    pub names: String,
    pub pids: String,
    pub expanded: bool,
}

impl Row {
    pub(super) fn path_key(&self) -> PathKey {
        (self.stats.disk, self.path.clone())
    }

    pub(super) fn is_child(&self) -> bool {
        matches!(self.branch, Branch::Child(_))
    }

    pub(super) fn summary(&self) -> Option<&Summary> {
        match &self.branch {
            Branch::Summary(s) => Some(s),
            _ => None,
        }
    }
}

pub(super) fn rows(all: &[Row], query: &str, expanded: &HashSet<PathKey>) -> Arc<Vec<Row>> {
    let mut groups: HashMap<PathKey, Vec<&Row>> = HashMap::new();
    let mut result = Vec::with_capacity(all.len());
    for row in all {
        // Unknown paths may be entirely unrelated, even on the same disk.
        if row.path.is_empty() {
            result.push(row.clone());
        } else {
            groups.entry(row.path_key()).or_default().push(row);
        }
    }
    for (key, mut members) in groups {
        // A process or thread search must also narrow the summary's totals.
        // Keep one nonmatching row for the table's unfiltered path count.
        let first = members[0];
        if !query.is_empty() {
            members.retain(|row| row.matches(query));
        }
        if members.len() < 2 {
            result.push(members.first().copied().unwrap_or(first).clone());
            continue;
        }
        members.sort_unstable_by_key(|row| {
            (
                row.pid == 4,
                row.pid,
                row.owner.as_ref().map(|o| o.id.create_time),
            )
        });
        let open = expanded.contains(&key);
        let parent = result.len();
        let mut summary = Row {
            branch: Branch::Summary(Arc::new(Summary {
                names: members
                    .iter()
                    .map(|r| r.process())
                    .collect::<Vec<_>>()
                    .join(", "),
                pids: members
                    .iter()
                    .map(|r| r.pid.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                expanded: open,
            })),
            owner: None,
            // Sort by the first displayed PID. The summary has no single
            // owner, so process actions belong to its children.
            pid: members[0].pid,
            pending: None,
            stats: Default::default(),
            ..first.clone()
        };
        for member in &members {
            summary.stats.add(member.stats);
        }
        result.push(summary);
        if open {
            result.extend(members.into_iter().map(|row| Row {
                branch: Branch::Child(parent),
                ..row.clone()
            }));
        }
    }
    Arc::new(result)
}

// The table sorted both levels by the chosen column. Preserve that order
// within each group even when the user reverses the sort direction.
pub(super) fn arrange(all: &[Row], sorted: &mut Vec<usize>) {
    let mut children: HashMap<usize, Vec<usize>> = HashMap::new();
    for &i in sorted.iter() {
        if let Branch::Child(parent) = all[i].branch {
            children.entry(parent).or_default().push(i);
        }
    }
    if children.is_empty() {
        return;
    }
    let mut ordered = Vec::with_capacity(sorted.len());
    for &i in sorted.iter() {
        if !all[i].is_child() {
            ordered.push(i);
            if let Some(group) = children.remove(&i) {
                ordered.extend(group);
            }
        }
    }
    *sorted = ordered;
}

#[cfg(test)]
mod tests {
    use super::super::{export, totals, tr, Col, ListColumn, ListTable, Owner, ProcessId};
    use super::*;
    use rwpi_data::model::disk::{DiskBytes, FileStats};
    use rwpi_data::model::memory::format_bytes;

    fn request(pid: u32, path: &str, read: u64) -> Row {
        let bytes = DiskBytes { read, written: 0 };
        Row {
            branch: Branch::Single,
            pid,
            owner: Some(Arc::new(Owner {
                id: ProcessId {
                    pid,
                    create_time: 1,
                },
                process: if pid == 4 {
                    "System"
                } else {
                    "HandBrake.Worker"
                }
                .into(),
                application: String::new(),
                key: String::new(),
            })),
            path: path.into(),
            original: None,
            pending: None,
            span: None,
            stats: FileStats {
                bytes,
                reads: 1,
                paging: if pid == 4 {
                    bytes
                } else {
                    DiskBytes::default()
                },
                ..Default::default()
            },
        }
    }

    fn table() -> ListTable<Col> {
        ListTable::new((Col::Total, true), None, tr::no_matching_files)
    }

    #[test]
    fn shared_path_keeps_attribution_and_totals_during_expansion_and_sorting() {
        let input = [
            request(4, r"D:\movie.mp4", 4096),
            request(42, r"D:\movie.mp4", 4096),
            request(4, r"C:\pagefile.sys", 6144),
        ];
        let mut list = table();
        let columns = vec![Col::File, Col::Process, Col::Pid, Col::Total];
        list.set_rows(rows(&input, "", &HashSet::new()), columns.clone());
        let summary = list.listed().next().unwrap();
        assert_eq!(summary.process(), "HandBrake.Worker, System");
        assert_eq!(Col::Pid.text(summary), "42, 4");
        assert!(summary.owner.is_none());
        assert_eq!(summary.stats.bytes.read, 8192);
        assert_eq!(summary.stats.paging.read, 4096);
        let key = summary.identity();
        let open = HashSet::from([summary.path_key()]);
        assert_eq!(
            export::listed(&list, &HashSet::new(), true).lines().count(),
            3
        );
        list.set_rows(rows(&input, "", &open), columns);
        for position in [0, 1] {
            let visible: Vec<_> = list.listed().collect();
            assert_eq!(visible.len(), 4);
            assert!(visible[position].identity() == key);
            let children = &visible[position + 1..position + 3];
            assert!(children
                .iter()
                .all(|r| r.is_child() && r.file() == "movie.mp4"));
            assert!(children
                .iter()
                .any(|r| r.pid == 4 && r.stats.paging.read == 4096));
            assert!(children
                .iter()
                .any(|r| r.pid == 42 && r.stats.paging.is_empty()));
            assert_eq!(totals(&list)[0].value, "2");
            assert_eq!(totals(&list)[3].value, format_bytes(14336));
            let csv = export::listed(&list, &HashSet::new(), true);
            assert_eq!(csv.lines().count(), 4);
            assert!(!csv.contains("HandBrake.Worker, System"));
            let selected = HashSet::from([key.clone(), children[0].identity()]);
            let tsv = export::listed(&list, &selected, false);
            assert_eq!(tsv.lines().count(), 2);
            assert!(tsv.contains("HandBrake.Worker, System"));
            list.sort_clicked(3);
        }
    }

    #[test]
    fn search_recomputes_summaries_and_keeps_system_only_files() {
        let input = [
            request(4, "movie", 16),
            request(42, "movie", 20),
            request(43, "movie", 30),
            request(4, "ntfs", 7),
        ];
        for (query, count, total) in [
            ("pid:4", 2, 23),
            ("handbrake", 1, 50),
            ("pid:42", 1, 20),
            ("missing", 0, 0),
        ] {
            let mut list = table();
            list.set_filter(move |r| r.summary().is_some() || r.matches(query));
            list.set_rows(
                rows(&input, query, &HashSet::new()),
                vec![Col::File, Col::Total],
            );
            assert_eq!(list.listed().count(), count);
            assert_eq!(totals(&list)[3].value, format_bytes(total));
        }
    }

    #[test]
    fn identical_basenames_unknowns_and_separate_disks_stay_apart() {
        let mut input = [
            request(4, "", 1),
            request(42, "", 2),
            request(4, r"C:\video", 3),
            request(42, r"D:\video", 4),
            request(43, r"C:\video", 5),
        ];
        input[2].stats.disk = Some(0);
        input[3].stats.disk = Some(0);
        input[4].stats.disk = Some(1);
        let result = rows(&input, "", &HashSet::new());
        assert_eq!(result.len(), input.len());
        assert!(result.iter().all(|r| r.summary().is_none()));
    }
}
