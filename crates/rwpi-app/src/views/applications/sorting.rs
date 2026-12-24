//! Table preferences for each resource page, separately for each grouping.
//! Only explicit choices persist. The defaults adapt to the available metrics.

use anyhow::Context as _;
use std::io::ErrorKind;

use super::{layout::Layout, Column, ColumnSpec, Page, Sort};
use crate::settings::app_data_file;

const FILE: &str = "sorts.txt";

impl Page {
    fn sort_key(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::Network => "network",
            Self::Disk => "disk",
            Self::Gpu => "gpu",
            Self::Npu => "npu",
            Self::Power => "power",
        }
    }
}

#[derive(Debug, Default, PartialEq)]
struct Preferences {
    sort: Option<Sort>,
    live: Layout,
    period: Layout,
}

type Pages = [Preferences; Page::ALL.len()];

#[derive(Default)]
pub(super) struct TablePreferences {
    applications: Pages,
    processes: Pages,
    pub(super) tree: bool,
    changed: bool,
}

impl TablePreferences {
    fn edit(&mut self, processes: bool, page: Page) -> &mut Preferences {
        self.changed = true;
        let orders = if processes {
            &mut self.processes
        } else {
            &mut self.applications
        };
        &mut orders[page as usize]
    }

    fn get(&self, processes: bool, page: Page) -> &Preferences {
        let orders = if processes {
            &self.processes
        } else {
            &self.applications
        };
        &orders[page as usize]
    }

    pub(super) fn set_tree(&mut self, tree: bool) {
        self.tree = tree;
        self.changed = true;
    }

    pub(super) fn set(&mut self, processes: bool, page: Page, sort: Sort) {
        self.edit(processes, page).sort = Some(sort);
    }

    pub(super) fn layout(&self, processes: bool, page: Page, period: bool) -> &Layout {
        let p = self.get(processes, page);
        if period {
            &p.period
        } else {
            &p.live
        }
    }

    pub(super) fn edit_layout(&mut self, processes: bool, page: Page, period: bool) -> &mut Layout {
        let p = self.edit(processes, page);
        if period {
            &mut p.period
        } else {
            &mut p.live
        }
    }

    pub(super) fn reset_layout(&mut self, processes: bool, page: Page, period: bool) {
        *self.edit_layout(processes, page, period) = Layout::default();
    }

    pub(super) fn order(&self, processes: bool, page: Page, columns: &[ColumnSpec]) -> Sort {
        let available = |column| columns.iter().any(|spec| spec.column == column);
        // Period, hardware and elevation can all change which metrics are
        // available. Keep the preference for when its column returns.
        if let Some(sort) = self.get(processes, page).sort {
            if matches!(sort.column, Column::Kind | Column::User | Column::Name)
                || available(sort.column)
            {
                return sort;
            }
        }
        Sort::by(match page {
            Page::Summary | Page::Memory => Column::Freed,
            Page::Cpu => Column::Cpu,
            Page::Network if available(Column::Network) => Column::Network,
            Page::Network => Column::Connections,
            Page::Disk if available(Column::Disk) => Column::Disk,
            Page::Disk => Column::FileIo,
            Page::Gpu => Column::Gpu,
            Page::Npu => Column::Npu,
            Page::Power => Column::Power,
        })
    }

    pub(super) fn load() -> Self {
        let Some(path) = app_data_file(FILE) else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", path.display());
                Self::default()
            }
        }
    }

    pub(super) fn save(&self) -> anyhow::Result<()> {
        if !self.changed {
            return Ok(());
        }
        let path = app_data_file(FILE).context("APPDATA is not set")?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .with_context(|| format!("cannot create {}", dir.display()))?;
        }
        std::fs::write(&path, self.format())
            .with_context(|| format!("cannot write {}", path.display()))
    }

    fn parse(text: &str) -> Self {
        let mut saved = Self::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "process_tree" {
                saved.tree = value.trim() == "on";
                continue;
            }
            let Some((group, page)) = key.trim().split_once('.') else {
                continue;
            };
            let orders = match group {
                "applications" => &mut saved.applications,
                "processes" => &mut saved.processes,
                _ => continue,
            };
            let (page, section) = page.split_once('.').unwrap_or((page, ""));
            let Some(page) = Page::ALL.into_iter().find(|p| p.sort_key() == page) else {
                continue;
            };
            let prefs = &mut orders[page as usize];
            if !section.is_empty() {
                match section {
                    "live" => prefs.live = Layout::parse(value),
                    "period" => prefs.period = Layout::parse(value),
                    _ => {}
                }
                continue;
            }
            let mut fields = value.split_whitespace();
            let Some(column) = fields.next().and_then(Column::from_key) else {
                continue;
            };
            let descending = match (fields.next(), fields.next()) {
                (Some("asc"), None) => false,
                (Some("desc"), None) => true,
                _ => continue,
            };
            prefs.sort = Some(Sort { column, descending });
        }
        saved
    }

    fn format(&self) -> String {
        let mut text = String::new();
        if self.tree {
            text.push_str("process_tree = on\n");
        }
        for (group, orders) in [
            ("applications", &self.applications),
            ("processes", &self.processes),
        ] {
            for page in Page::ALL {
                let prefs = &orders[page as usize];
                if let Some(sort) = prefs.sort {
                    let direction = if sort.descending { "desc" } else { "asc" };
                    text.push_str(&format!(
                        "{group}.{} = {} {direction}\n",
                        page.sort_key(),
                        sort.column.key()
                    ));
                }
                for (section, layout) in [("live", &prefs.live), ("period", &prefs.period)] {
                    if let Some(value) = layout.format() {
                        text.push_str(&format!(
                            "{group}.{}.{section} = {value}\n",
                            page.sort_key()
                        ));
                    }
                }
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::super::{col, cpu, network};
    use super::*;

    #[test]
    fn tree_mode_is_opt_in_and_shared_between_lists() {
        let mut prefs = TablePreferences::parse("applications.cpu = Cpu desc");
        assert!(!prefs.tree);
        prefs.set_tree(true);
        let mut saved = TablePreferences::parse(&prefs.format());
        assert!(saved.tree);
        saved.set_tree(false);
        assert!(!TablePreferences::parse(&saved.format()).tree);
    }

    #[test]
    fn layouts_are_per_list_page_and_period_and_keep_legacy_sorts() {
        let mut saved = TablePreferences::parse("applications.cpu = Name asc\n");
        *saved.edit_layout(false, Page::Cpu, false) = Layout::parse("Name:220 Cpu Processes Bar");
        *saved.edit_layout(false, Page::Cpu, true) = Layout::parse("Name CpuTime:90 Cpu");
        *saved.edit_layout(true, Page::Cpu, false) = Layout::parse("Name Pid:75 Cpu");
        assert!(saved.changed);
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(restored.applications, saved.applications);
        assert_eq!(restored.processes, saved.processes);
        assert_eq!(
            restored.layout(false, Page::Memory, false),
            &Layout::default()
        );
        assert_eq!(
            restored.order(false, Page::Cpu, &cpu::columns()).column,
            Column::Name
        );
        assert!(!restored.changed);
    }

    #[test]
    fn reset_removes_only_the_selected_layout_on_save() {
        let other = "process_tree = on\n\
                     applications.summary = Cpu desc\n\
                     applications.summary.period = Name Npu:84 Cpu\n\
                     applications.cpu.live = Name Cpu:96\n\
                     processes.summary.live = Name Pid:75 Gpu\n";
        let mut saved = TablePreferences::parse(&format!(
            "{other}applications.summary.live = Kind Name:240 Gpu:120 Cpu\n"
        ));
        saved.reset_layout(false, Page::Summary, false);
        assert!(saved.changed);
        assert_eq!(saved.format(), other);
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(
            restored.layout(false, Page::Summary, false),
            &Layout::default()
        );
    }

    #[test]
    fn round_trips_both_lists_and_all_pages_independently() {
        let mut saved = TablePreferences::default();
        for page in Page::ALL {
            let descending = (page as usize).is_multiple_of(2);
            saved.set(
                true,
                page,
                Sort {
                    column: Column::Pid,
                    descending,
                },
            );
            saved.set(
                false,
                page,
                Sort {
                    column: Column::Name,
                    descending: !descending,
                },
            );
        }
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(restored.applications, saved.applications);
        assert_eq!(restored.processes, saved.processes);
        assert!(!restored.changed);
    }

    #[test]
    fn restores_column_identity_and_direction_even_when_columns_change() {
        let sort = Sort::by(Column::Cpu).clicked(Column::Cpu);
        let mut saved = TablePreferences::default();
        saved.set(false, Page::Cpu, sort);
        saved.set(true, Page::Cpu, Sort::by(Column::User));
        saved.set(false, Page::Network, Sort::by(Column::Received));
        let restored = TablePreferences::parse(&saved.format());
        let mut columns = cpu::columns();
        columns.reverse();
        assert_eq!(restored.order(false, Page::Cpu, &columns), sort);
        assert_eq!(
            restored.order(true, Page::Cpu, &columns),
            Sort::by(Column::User)
        );
        assert_eq!(
            restored.order(false, Page::Network, &network::columns(false)),
            Sort::by(Column::Connections)
        );
        assert_eq!(
            restored.order(false, Page::Network, &network::columns(true)),
            Sort::by(Column::Received)
        );
    }

    #[test]
    fn missing_invalid_and_out_of_page_choices_leave_usable_defaults() {
        let saved = TablePreferences::parse(
            "applications.cpu = Missing desc\napplications.gpu = User wrong\nprocesses.other = Gpu desc\napplications.disk = Threads asc\nprocesses.memory = Name asc\n"
        );
        assert_eq!(
            saved.order(false, Page::Cpu, &cpu::columns()),
            Sort::by(Column::Cpu)
        );
        assert_eq!(saved.order(false, Page::Gpu, &[]), Sort::by(Column::Gpu));
        let file = col(Column::FileIo, "File I/O", 40.);
        assert_eq!(
            saved.order(false, Page::Disk, &[file]),
            Sort::by(Column::FileIo)
        );
        assert_eq!(
            saved.order(true, Page::Memory, &[]),
            Sort {
                column: Column::Name,
                descending: false
            }
        );
    }
}
