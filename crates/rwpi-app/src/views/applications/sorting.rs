//! The sort chosen on each resource page, separately for each grouping.
//! Only explicit choices persist. The defaults adapt to the available metrics.

use anyhow::Context as _;
use std::io::ErrorKind;

use super::{Column, ColumnSpec, Page, Sort};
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

type PageSorts = [Option<Sort>; Page::ALL.len()];

#[derive(Default)]
pub(super) struct SavedSorts {
    applications: PageSorts,
    processes: PageSorts,
    changed: bool,
}

impl SavedSorts {
    pub(super) fn set(&mut self, processes: bool, page: Page, sort: Sort) {
        let orders = if processes {
            &mut self.processes
        } else {
            &mut self.applications
        };
        orders[page as usize] = Some(sort);
        self.changed = true;
    }

    pub(super) fn order(&self, processes: bool, page: Page, columns: &[ColumnSpec]) -> Sort {
        let orders = if processes {
            &self.processes
        } else {
            &self.applications
        };
        let available = |column| columns.iter().any(|spec| spec.column == column);
        // Period, hardware and elevation can all change which metrics are
        // available. Keep the preference for when its column returns.
        if let Some(sort) = orders[page as usize] {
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
            let Some((group, page)) = key.trim().split_once('.') else {
                continue;
            };
            let orders = match group {
                "applications" => &mut saved.applications,
                "processes" => &mut saved.processes,
                _ => continue,
            };
            let Some(page) = Page::ALL.into_iter().find(|p| p.sort_key() == page) else {
                continue;
            };
            let mut fields = value.split_whitespace();
            let Some(column) = fields.next().and_then(Column::from_key) else {
                continue;
            };
            let descending = match (fields.next(), fields.next()) {
                (Some("asc"), None) => false,
                (Some("desc"), None) => true,
                _ => continue,
            };
            orders[page as usize] = Some(Sort { column, descending });
        }
        saved
    }

    fn format(&self) -> String {
        let mut text = String::new();
        for (group, orders) in [
            ("applications", &self.applications),
            ("processes", &self.processes),
        ] {
            for page in Page::ALL {
                if let Some(sort) = orders[page as usize] {
                    let direction = if sort.descending { "desc" } else { "asc" };
                    text.push_str(&format!(
                        "{group}.{} = {} {direction}\n",
                        page.sort_key(),
                        sort.column.key()
                    ));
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
    fn round_trips_both_lists_and_all_pages_independently() {
        let mut saved = SavedSorts::default();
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
        let restored = SavedSorts::parse(&saved.format());
        assert_eq!(restored.applications, saved.applications);
        assert_eq!(restored.processes, saved.processes);
        assert!(!restored.changed);
    }

    #[test]
    fn restores_column_identity_and_direction_even_when_columns_change() {
        let sort = Sort::by(Column::Cpu).clicked(Column::Cpu);
        let mut saved = SavedSorts::default();
        saved.set(false, Page::Cpu, sort);
        saved.set(true, Page::Cpu, Sort::by(Column::User));
        saved.set(false, Page::Network, Sort::by(Column::Received));
        let restored = SavedSorts::parse(&saved.format());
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
        let saved = SavedSorts::parse(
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
