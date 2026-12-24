//! Tables share a column selection across groupings, with independent widths and sorts.
//! Only explicit choices persist. The defaults adapt to the available metrics.

use anyhow::Context as _;
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

use super::{
    layout::{Layout, Visibility},
    Column, ColumnSpec, Page, Present, Sort,
};
use crate::settings::app_data_file;

const FILE: &str = "sorts.txt";
// A drag also has to preserve the position of every currently hidden field.
// Keep the frozen and scrolling keys in the same namespace as sorts.txt.
const DEFAULT_ORDER: &str = "Name Kind Processes Pid User Freed Private Shared Total DeviceMemory Commit RamChange CacheMisses MemoryTraffic \
     Cpu Kernel Threads Handles Switches Faults HardFaults Io CpuTime Started Exited \
     Network Received Sent LoopbackReceived LoopbackSent Average Connections Listening Udp \
     Disk DiskRead DiskWrite FileIo FileRead FileWrite \
     GpuTime Gpu GpuEngine GpuMemory GpuAllocated GpuVramOnly GpuPinned GpuDedicated GpuShared \
     NpuTime Npu NpuMemory Power PowerCpu PowerGpu PowerDisplay PowerDisk PowerNetwork PowerNpu PowerOther Bar";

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

#[derive(Clone, Debug, Default, PartialEq)]
struct Preferences {
    sort: Option<Sort>,
    live: Layout,
    period: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Id {
    Builtin(Page),
    Custom(u32),
}

impl Id {
    fn parse(s: &str) -> Option<Self> {
        if let Some(id) = s.strip_prefix("custom-") {
            return Some(Self::Custom(id.parse().ok()?));
        }
        Page::ALL
            .into_iter()
            .find(|p| p.sort_key() == s)
            .map(Self::Builtin)
    }

    fn key(self) -> String {
        match self {
            Self::Builtin(p) => p.sort_key().into(),
            Self::Custom(i) => format!("custom-{i}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Table {
    pub id: Id,
    pub base: Option<Page>,
    pub name: String,
    pub hidden: bool,
    lists: [Preferences; 2],
    visibility: [Visibility; 2],
}

impl Table {
    fn builtin(page: Page) -> Self {
        Self {
            id: Id::Builtin(page),
            base: Some(page),
            hidden: false,
            name: String::new(),
            lists: Default::default(),
            visibility: Default::default(),
        }
    }

    pub(super) fn visibility(&self, period: bool) -> &Visibility {
        &self.visibility[usize::from(period)]
    }

    pub fn label(&self) -> &str {
        match self.id {
            Id::Builtin(p) => p.label(),
            Id::Custom(_) => &self.name,
        }
    }

    pub fn page(&self) -> Page {
        self.base.unwrap_or(Page::Cpu)
    }

    pub fn available(&self, present: Present) -> bool {
        match self.id {
            Id::Builtin(p) => p.available(present),
            Id::Custom(_) => true,
        }
    }
}

/// The view has read access through Deref. Every mutation goes through
/// update, including edits to a nested layout, before control returns to GPUI.
pub(super) struct SavedTables {
    path: Option<PathBuf>,
    preferences: TablePreferences,
}

impl std::ops::Deref for SavedTables {
    type Target = TablePreferences;

    fn deref(&self) -> &Self::Target {
        &self.preferences
    }
}

impl SavedTables {
    pub fn load() -> Self {
        Self::open(app_data_file(FILE))
    }

    fn open(path: Option<PathBuf>) -> Self {
        let preferences = path
            .as_deref()
            .map(TablePreferences::load)
            .unwrap_or_default();
        Self { path, preferences }
    }

    pub fn update<R>(&mut self, edit: impl FnOnce(&mut TablePreferences) -> R) -> R {
        let result = edit(&mut self.preferences);
        self.save();
        result
    }

    // Only failed writes need a retry on the next edit, close or elevated
    // restart. A clean window must not overwrite a newer window's changes.
    pub fn save(&mut self) {
        if !self.preferences.changed {
            return;
        }
        match self.write() {
            Ok(()) => self.preferences.changed = false,
            Err(error) => tracing::warn!("cannot save application table preferences: {error:#}"),
        }
    }

    fn write(&self) -> anyhow::Result<()> {
        let path = self.path.as_deref().context("APPDATA is not set")?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
        }
        replace_file(path, self.preferences.format().as_bytes())
            .with_context(|| format!("cannot write {}", path.display()))
    }
}

// Write beside the destination so the rename publishes one complete snapshot,
// even if RWPI is terminated in the middle of the write.
fn replace_file(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let pid = std::process::id();
    let mut attempt = 0;
    let (temp, mut file) = loop {
        let temp = path.with_extension(format!("{pid}.{attempt}.tmp"));
        match fs::File::create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => attempt += 1,
            Err(error) => return Err(error),
        }
    };
    let result = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    let result = result.and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(super) struct TablePreferences {
    pub tables: Vec<Table>,
    pub active: Id,
    pub global: Layout,
    pub tree: bool,
    changed: bool,
}

impl Default for TablePreferences {
    fn default() -> Self {
        Self {
            tables: Page::ALL.into_iter().map(Table::builtin).collect(),
            active: Id::Builtin(Page::Summary),
            global: Layout::parse(DEFAULT_ORDER),
            tree: false,
            changed: false,
        }
    }
}

impl TablePreferences {
    pub fn find(&self, id: Id) -> Option<&Table> {
        self.tables.iter().find(|t| t.id == id)
    }
    pub fn current(&self) -> &Table {
        self.find(self.active)
            .expect("the active table belongs to the tab list")
    }
    pub fn visible(&self, present: Present) -> impl Iterator<Item = &Table> {
        self.tables
            .iter()
            .filter(move |t| !t.hidden && t.available(present))
    }
    pub fn resolve(&mut self, present: Present, requested: Page) {
        // Window placement may predate the last table edit after a crash.
        if self.visible(present).any(|t| {
            t.id == self.active && (t.page() == requested || matches!(t.id, Id::Custom(_)))
        }) {
            return;
        }
        let next = self
            .visible(present)
            .find(|t| t.id == Id::Builtin(requested))
            .or_else(|| self.visible(present).next())
            .map(|t| t.id);
        let id = next.unwrap_or(Id::Builtin(Page::Summary));
        self.activate(id);
    }
    pub fn activate(&mut self, id: Id) {
        if let Some(t) = self.tables.iter_mut().find(|t| t.id == id) {
            self.changed |= t.hidden || self.active != id;
            t.hidden = false;
            self.active = id;
        }
    }
    pub fn restore(&mut self) {
        for t in &mut self.tables {
            t.hidden = false
        }
        self.changed = true;
    }
    pub fn remove(&mut self, id: Id, present: Present) {
        let Some(index) = self
            .tables
            .iter()
            .position(|t| t.id == id && !t.hidden && t.available(present))
        else {
            return;
        };
        let Some(next) = self.visible(present).find(|t| t.id != id).map(|t| t.id) else {
            return;
        };
        if self.active == id {
            self.active = next
        }
        match id {
            Id::Builtin(_) => self.tables[index].hidden = true,
            Id::Custom(_) => {
                self.tables.remove(index);
            }
        }
        self.changed = true;
    }
    pub fn move_tab(&mut self, id: Id, to: Id) {
        let index = |id| self.tables.iter().position(|t| t.id == id);
        if let (Some(from), Some(to)) = (index(id), index(to)) {
            let tab = self.tables.remove(from);
            self.tables.insert(to, tab);
            self.changed = true;
        }
    }
    pub fn valid_name(&self, name: &str, rename: Option<Id>) -> bool {
        let name = name.trim();
        !name.is_empty()
            && name.chars().count() <= 64
            && !name.chars().any(char::is_control)
            && !self
                .tables
                .iter()
                .any(|t| Some(t.id) != rename && t.label().to_lowercase() == name.to_lowercase())
    }
    pub fn create(&mut self, name: &str, copy: Option<Id>) -> Id {
        let i = (1..)
            .find(|i| self.find(Id::Custom(*i)).is_none())
            .expect("there are fewer than u32::MAX tabs");
        let id = Id::Custom(i);
        let mut t = copy
            .and_then(|src| self.find(src))
            .cloned()
            .unwrap_or(Table {
                id,
                base: None,
                hidden: false,
                name: String::new(),
                lists: Default::default(),
                visibility: Default::default(),
            });
        t.id = id;
        t.name = name.trim().into();
        self.tables.push(t);
        self.activate(id);
        id
    }
    pub fn rename(&mut self, id: Id, name: &str) {
        if let Some(t) = self
            .tables
            .iter_mut()
            .find(|t| t.id == id && matches!(id, Id::Custom(_)))
        {
            t.name = name.trim().into();
            self.changed = true;
        }
    }
    pub fn reset(&mut self, id: Id) {
        if let Some(t) = self.tables.iter_mut().find(|t| t.id == id) {
            t.lists = Default::default();
            t.visibility = Default::default();
            self.changed = true;
        }
    }
    pub fn move_column(&mut self, cols: &[super::TableCol], from: usize, to: usize) {
        self.global.move_column(cols, from, to);
        self.changed = true;
    }
    fn edit_table(&mut self, id: Id) -> &mut Table {
        self.changed = true;
        self.tables
            .iter_mut()
            .find(|t| t.id == id)
            .expect("only an existing table can be edited")
    }

    pub(super) fn toggle_column(&mut self, id: Id, period: bool, key: &'static str, default: bool) {
        self.edit_table(id).visibility[usize::from(period)].toggle(key, default);
    }

    fn edit(&mut self, processes: bool, id: Id) -> &mut Preferences {
        &mut self.edit_table(id).lists[usize::from(processes)]
    }
    fn get(&self, processes: bool, id: Id) -> &Preferences {
        &self
            .find(id)
            .expect("only an existing table can be displayed")
            .lists[usize::from(processes)]
    }
    pub(super) fn set_tree(&mut self, tree: bool) {
        self.tree = tree;
        self.changed = true;
    }

    pub(super) fn set(&mut self, processes: bool, id: Id, sort: Sort) {
        self.edit(processes, id).sort = Some(sort);
    }

    pub(super) fn layout(&self, processes: bool, id: Id, period: bool) -> &Layout {
        let p = self.get(processes, id);
        if period {
            &p.period
        } else {
            &p.live
        }
    }

    pub(super) fn edit_layout(&mut self, processes: bool, id: Id, period: bool) -> &mut Layout {
        let p = self.edit(processes, id);
        if period {
            &mut p.period
        } else {
            &mut p.live
        }
    }

    pub(super) fn reset_layout(&mut self, processes: bool, id: Id, period: bool) {
        self.edit_layout(processes, id, period).reset_widths();
    }

    pub(super) fn order(&self, processes: bool, id: Id, columns: &[ColumnSpec]) -> Sort {
        let available = |column| columns.iter().any(|spec| spec.column == column);
        // Period, hardware and elevation can all change which metrics are
        // available. Keep the preference for when its column returns.
        if let Some(sort) = self.get(processes, id).sort {
            if matches!(sort.column, Column::Kind | Column::User | Column::Name)
                || available(sort.column)
            {
                return sort;
            }
        }
        let page = self.find(id).and_then(|t| t.base);
        let Some(page) = page else {
            return Sort {
                column: Column::Name,
                descending: false,
            };
        };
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

    fn load(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse(&text),
            Err(e) if e.kind() == ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::warn!("cannot read {}: {e}", path.display());
                Self::default()
            }
        }
    }

    fn parse(text: &str) -> Self {
        let mut saved = Self::default();
        let fields = || {
            text.lines()
                .filter_map(|line| line.split_once('=').map(|(k, v)| (k.trim(), v.trim())))
        };
        let legacy = !fields().any(|(k, _)| k == "tables_version");
        for (key, value) in fields() {
            let Some(id @ Id::Custom(_)) = key.strip_prefix("table.").and_then(Id::parse) else {
                continue;
            };
            let Some((base, name)) = value.split_once(' ') else {
                continue;
            };
            let base = match Id::parse(base) {
                Some(Id::Builtin(p)) => Some(p),
                _ => None,
            };
            if !name.is_empty() && name.chars().count() <= 64 && saved.find(id).is_none() {
                saved.tables.push(Table {
                    id,
                    base,
                    name: name.into(),
                    hidden: false,
                    lists: Default::default(),
                    visibility: Default::default(),
                });
            }
        }
        for (key, value) in fields() {
            match key {
                "process_tree" => {
                    saved.tree = value == "on";
                    continue;
                }
                "column_order" => {
                    saved.global.merge_order(&Layout::parse(value));
                    continue;
                }
                "active" => {
                    if let Some(id) = Id::parse(value).filter(|id| saved.find(*id).is_some()) {
                        saved.active = id
                    }
                    continue;
                }
                "tabs" => {
                    let ids: Vec<_> = value
                        .split_whitespace()
                        .filter_map(|s| Id::parse(s.trim_start_matches('-')))
                        .collect();
                    saved.tables.sort_by_key(|t| {
                        ids.iter().position(|id| *id == t.id).unwrap_or(usize::MAX)
                    });
                    for id in value
                        .split_whitespace()
                        .filter_map(|s| s.strip_prefix('-').and_then(Id::parse))
                    {
                        if let Some(t) = saved
                            .tables
                            .iter_mut()
                            .find(|t| t.id == id && matches!(id, Id::Builtin(_)))
                        {
                            t.hidden = true
                        }
                    }
                    continue;
                }
                _ => {}
            }
            let Some((group, page)) = key.split_once('.') else {
                continue;
            };
            let processes = match group {
                "applications" => false,
                "processes" => true,
                _ => continue,
            };
            let (page, section) = page.split_once('.').unwrap_or((page, ""));
            let Some(id) = Id::parse(page) else { continue };
            let Some(table) = saved.tables.iter_mut().find(|t| t.id == id) else {
                continue;
            };
            let prefs = &mut table.lists[usize::from(processes)];
            let value = if table.base == Some(Page::Npu) && legacy {
                std::borrow::Cow::Owned(value.replace("DeviceMemory", "NpuMemory"))
            } else {
                std::borrow::Cow::Borrowed(value)
            };
            let value = value.as_ref();
            if !section.is_empty() {
                match section {
                    "live" => prefs.live = Layout::parse_for(value, &mut table.visibility[0]),
                    "period" => prefs.period = Layout::parse_for(value, &mut table.visibility[1]),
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

        // Merge legacy page orders, preferring Applications, live readings
        // and earlier tabs when several layouts disagree on a shared key.
        if legacy {
            for table in saved.tables.iter().rev() {
                for list in table.lists.iter().rev() {
                    saved.global.merge_order(&list.period);
                    saved.global.merge_order(&list.live);
                }
            }
        }
        saved
    }
    fn format(&self) -> String {
        let mut text = String::new();
        text.push_str("tables_version = 2\n");
        if self.tree {
            text.push_str("process_tree = on\n");
        }
        if self.tables.len() != Page::ALL.len()
            || self
                .tables
                .iter()
                .zip(Page::ALL)
                .any(|(t, p)| t.hidden || t.id != Id::Builtin(p))
        {
            let tabs = self
                .tables
                .iter()
                .map(|t| format!("{}{}", if t.hidden { "-" } else { "" }, t.id.key()))
                .collect::<Vec<_>>()
                .join(" ");
            text.push_str(&format!("tabs = {tabs}\n"));
        }
        if self.active != Id::Builtin(Page::Summary) {
            text.push_str(&format!("active = {}\n", self.active.key()))
        }
        if let Some(order) = self.global.format().filter(|order| order != DEFAULT_ORDER) {
            text.push_str(&format!("column_order = {order}\n"))
        }
        for table in &self.tables {
            if matches!(table.id, Id::Custom(_)) {
                text.push_str(&format!(
                    "table.{} = {} {}\n",
                    table.id.key(),
                    table.base.map_or("blank", Page::sort_key),
                    table.name
                ));
            }
        }
        for (index, group) in ["applications", "processes"].iter().enumerate() {
            for table in &self.tables {
                let prefs = &table.lists[index];
                if let Some(sort) = prefs.sort {
                    let direction = if sort.descending { "desc" } else { "asc" };
                    text.push_str(&format!(
                        "{group}.{} = {} {direction}\n",
                        table.id.key(),
                        sort.column.key()
                    ));
                }
                for (section, layout, visibility) in [
                    ("live", &prefs.live, table.visibility(false)),
                    ("period", &prefs.period, table.visibility(true)),
                ] {
                    if let Some(value) = layout.format_for(visibility, index == 1) {
                        text.push_str(&format!("{group}.{}.{section} = {value}\n", table.id.key()));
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
    fn edits_reach_disk_before_close_and_clean_windows_do_not_overwrite_them() {
        let path = std::env::temp_dir().join(format!("rwpi-tables-{}.txt", std::process::id()));
        let open = || SavedTables::open(Some(path.clone()));
        let mut first = open();
        let id = first.update(|p| p.create("Build tools", None));
        let mut second = open();
        assert_eq!(second.current().label(), "Build tools");
        second.update(|p| p.resolve(NO_DEVICES, Page::Summary));
        assert_eq!(second.active, id);
        second.update(|p| p.toggle_column(id, false, "Private", false));
        assert!(open()
            .find(id)
            .unwrap()
            .visibility(false)
            .visible("Private", false));
        second.update(|p| p.rename(id, "Compilers"));
        first.save();
        assert_eq!(open().current().label(), "Compilers");
        second.update(|p| p.remove(id, NO_DEVICES));
        assert!(open().find(id).is_none());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_failed_write_stays_pending_for_retry() {
        let dir = std::env::temp_dir().join(format!("rwpi-retry-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join(FILE);
        let mut tables = SavedTables::open(Some(path.clone()));
        // Block replacement even when running with administrator rights.
        fs::create_dir(&path).unwrap();
        tables.update(|p| p.set_tree(true));
        assert!(tables.changed);
        fs::remove_dir(&path).unwrap();
        tables.save();
        assert!(!tables.changed);
        assert!(TablePreferences::load(&path).tree);
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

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
        *saved.edit_layout(false, Id::Builtin(Page::Cpu), false) =
            Layout::parse("Name:220 Cpu Processes Bar");
        *saved.edit_layout(false, Id::Builtin(Page::Cpu), true) =
            Layout::parse("Name CpuTime:90 Cpu");
        *saved.edit_layout(true, Id::Builtin(Page::Cpu), false) = Layout::parse("Name Pid:75 Cpu");
        assert!(saved.changed);
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(restored.tables, saved.tables);
        assert_eq!(
            restored.layout(false, Id::Builtin(Page::Memory), false),
            &Layout::default()
        );
        assert_eq!(
            restored
                .order(false, Id::Builtin(Page::Cpu), &cpu::columns())
                .column,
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
            "tables_version = 2\n{other}applications.summary.live = Kind Name:240 Gpu:120 Cpu\n"
        ));
        saved.reset_layout(false, Id::Builtin(Page::Summary), false);
        assert!(saved.changed);
        assert_eq!(saved.format(), format!("tables_version = 2\n{other}"));
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(
            restored.layout(false, Id::Builtin(Page::Summary), false),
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
                Id::Builtin(page),
                Sort {
                    column: Column::Pid,
                    descending,
                },
            );
            saved.set(
                false,
                Id::Builtin(page),
                Sort {
                    column: Column::Name,
                    descending: !descending,
                },
            );
        }
        let restored = TablePreferences::parse(&saved.format());
        assert_eq!(restored.tables, saved.tables);
        assert!(!restored.changed);
    }

    #[test]
    fn restores_column_identity_and_direction_even_when_columns_change() {
        let sort = Sort::by(Column::Cpu).clicked(Column::Cpu);
        let mut saved = TablePreferences::default();
        saved.set(false, Id::Builtin(Page::Cpu), sort);
        saved.set(true, Id::Builtin(Page::Cpu), Sort::by(Column::User));
        saved.set(
            false,
            Id::Builtin(Page::Network),
            Sort::by(Column::Received),
        );
        let restored = TablePreferences::parse(&saved.format());
        let mut columns = cpu::columns();
        columns.reverse();
        assert_eq!(
            restored.order(false, Id::Builtin(Page::Cpu), &columns),
            sort
        );
        assert_eq!(
            restored.order(true, Id::Builtin(Page::Cpu), &columns),
            Sort::by(Column::User)
        );
        assert_eq!(
            restored.order(false, Id::Builtin(Page::Network), &network::columns(false)),
            Sort::by(Column::Connections)
        );
        assert_eq!(
            restored.order(false, Id::Builtin(Page::Network), &network::columns(true)),
            Sort::by(Column::Received)
        );
    }

    #[test]
    fn missing_invalid_and_out_of_page_choices_leave_usable_defaults() {
        let saved = TablePreferences::parse(
            "applications.cpu = Missing desc\napplications.gpu = User wrong\nprocesses.other = Gpu desc\napplications.disk = Threads asc\nprocesses.memory = Name asc\n"
        );
        assert_eq!(
            saved.order(false, Id::Builtin(Page::Cpu), &cpu::columns()),
            Sort::by(Column::Cpu)
        );
        assert_eq!(
            saved.order(false, Id::Builtin(Page::Gpu), &[]),
            Sort::by(Column::Gpu)
        );
        let file = col(Column::FileIo, "File I/O", 40.);
        assert_eq!(
            saved.order(false, Id::Builtin(Page::Disk), &[file]),
            Sort::by(Column::FileIo)
        );
        assert_eq!(
            saved.order(true, Id::Builtin(Page::Memory), &[]),
            Sort {
                column: Column::Name,
                descending: false
            }
        );
    }

    const NO_DEVICES: Present = Present {
        gpu: false,
        npu: false,
        power: false,
        bluetooth: false,
    };
    #[test]
    fn process_only_selection_is_loaded_for_the_whole_table() {
        let p = TablePreferences::parse(
            "tables_version = 2\n\
             table.custom-1 = blank Mixed\n\
             active = custom-1\n\
             processes.custom-1 = MemoryTraffic desc\n\
             processes.custom-1.live = Name Kind Pid User Freed DeviceMemory MemoryTraffic:69 Cpu Network Disk Gpu GpuMemory +Cpu +Freed +Network +Disk +Gpu +GpuMemory +MemoryTraffic\n",
        );
        let table = p.current();
        let live = table.visibility(false);
        assert_eq!(live.extra().count(), 7);
        for key in [
            "Cpu",
            "Freed",
            "Network",
            "Disk",
            "Gpu",
            "GpuMemory",
            "MemoryTraffic",
        ] {
            assert!(live.visible(key, false));
        }
        assert!(live.uses_cache(false));
        assert!(!live.visible("DeviceMemory", false));
        assert!(!table.visibility(true).visible("Cpu", false));
        assert_eq!(p.layout(false, table.id, false), &Layout::default());
        assert!(p.layout(true, table.id, false).has_widths());
        assert!(p.get(false, table.id).sort.is_none());
        assert_eq!(
            p.get(true, table.id).sort.unwrap().column,
            Column::MemoryTraffic
        );
        assert_eq!(TablePreferences::parse(&p.format()).tables, p.tables);
    }

    #[test]
    fn selections_merge_across_lists_and_keep_identity_columns_independent() {
        let mut p = TablePreferences::parse(
            "tables_version = 2\n\
             applications.cpu.live = Name:240 +Private -Processes -User -Gpu\n\
             processes.cpu.live = Name:150 +Disk +Gpu\n\
             processes.cpu.period = -Pid +Network\n",
        );
        let id = Id::Builtin(Page::Cpu);
        let table = p.find(id).unwrap();
        let live = table.visibility(false);
        assert!(live.visible("Private", false) && live.visible("Disk", false));
        assert!(live.visible("Gpu", false));
        assert!(!live.visible("User", true));
        assert!(live.visible("Pid", true) && !live.visible("Processes", true));
        let period = table.visibility(true);
        assert!(period.visible("Processes", true) && !period.visible("Pid", true));
        assert!(period.visible("Network", false) && !live.visible("Network", false));

        p.toggle_column(id, false, "Disk", false);
        let text = p.format();
        assert!(text.contains("applications.cpu.live = Name:240 +Gpu +Private -Processes -User\n"));
        assert!(text.contains("processes.cpu.live = Name:150 +Gpu +Private -User\n"));
        assert_eq!(TablePreferences::parse(&text).tables, p.tables);
    }

    #[test]
    fn hidden_presets_and_custom_tabs_round_trip_in_order() {
        let mut p = TablePreferences::default();
        let cpu = Id::Builtin(Page::Cpu);
        p.toggle_column(cpu, false, "Private", false);
        p.toggle_column(cpu, true, "Kernel", true);
        p.set(false, cpu, Sort::by(Column::Private));
        let copy = p.create("My CPU", Some(cpu));
        assert!(!p.valid_name(" my cpu ", None));
        assert!(!p.valid_name("  ", None));
        assert!(!p.valid_name("line\nbreak", None));
        assert!(p.valid_name("My CPU", Some(copy)));
        p.rename(copy, "Рад = 1");
        p.move_tab(copy, Id::Builtin(Page::Summary));
        p.remove(cpu, NO_DEVICES);
        assert!(!p.visible(NO_DEVICES).any(|t| t.id == cpu));
        let mut saved = TablePreferences::parse(&p.format());
        assert_eq!(saved.tables, p.tables);
        assert_eq!(saved.active, copy);
        assert_eq!(saved.visible(NO_DEVICES).next().unwrap().id, copy);
        saved.restore();
        assert!(saved.visible(NO_DEVICES).any(|t| t.id == cpu));
        saved.reset(cpu);
        assert!(!saved
            .find(cpu)
            .unwrap()
            .visibility(false)
            .visible("Private", false));
        assert!(saved
            .find(copy)
            .unwrap()
            .visibility(false)
            .visible("Private", false));
        assert!(!saved
            .find(copy)
            .unwrap()
            .visibility(true)
            .visible("Kernel", true));
        saved.remove(copy, NO_DEVICES);
        assert!(saved.find(copy).is_none());
        assert_ne!(saved.active, copy);
    }

    #[test]
    fn last_available_table_cannot_be_removed_even_with_missing_devices() {
        let mut p = TablePreferences::default();
        let last = p.create("Custom", None);
        for page in Page::ALL {
            p.remove(Id::Builtin(page), NO_DEVICES)
        }
        p.remove(last, NO_DEVICES);
        assert_eq!(p.visible(NO_DEVICES).count(), 1);
        assert_eq!(p.active, last);
        p.resolve(NO_DEVICES, Page::Summary);
        assert_eq!(p.active, last);
        let mut invalid =
            TablePreferences::parse("tabs = -summary -cpu -memory -network -disk -power");
        invalid.resolve(NO_DEVICES, Page::Cpu);
        assert_eq!(invalid.visible(NO_DEVICES).count(), 1);
    }

    #[test]
    fn legacy_orders_merge_and_keep_unrelated_columns() {
        let p = TablePreferences::parse("applications.cpu.live = Name Threads:98 Cpu\nprocesses.disk.period = DiskWrite DiskRead\n");
        let restored = TablePreferences::parse(&p.format());
        let mut cols = [
            Column::DiskRead,
            Column::Cpu,
            Column::DiskWrite,
            Column::Threads,
            Column::Network,
        ]
        .map(|c| super::super::TableCol::new(Some(c), "label", 100., None));
        restored.global.order(&mut cols);
        assert_eq!(
            cols.each_ref().map(|c| c.key()),
            ["Threads", "Cpu", "Network", "DiskWrite", "DiskRead"]
        );
    }

    #[test]
    fn hiding_a_column_keeps_its_width_and_shared_position() {
        let mut p = TablePreferences::default();
        let cpu = Id::Builtin(Page::Cpu);
        let mut cols = [Column::Name, Column::Cpu, Column::Threads, Column::Disk]
            .map(|c| super::super::TableCol::new(Some(c), "label", 100., None));
        p.edit_layout(false, cpu, false)
            .set_width(&cols, "Threads", 177.);
        p.toggle_column(cpu, false, "Threads", true);
        p.move_column(&[cols[0].clone(), cols[1].clone(), cols[3].clone()], 2, 1);
        let mut restored = TablePreferences::parse(&p.format());
        assert!(!restored
            .find(cpu)
            .unwrap()
            .visibility(false)
            .visible("Threads", true));
        restored.toggle_column(cpu, false, "Threads", true);
        restored.layout(false, cpu, false).apply(
            &mut cols,
            900.,
            false,
            false,
            restored.find(cpu).unwrap().visibility(false),
        );
        restored.global.order(&mut cols);
        assert_eq!(
            cols.each_ref().map(|c| c.key()),
            ["Name", "Disk", "Cpu", "Threads"]
        );
        assert_eq!(cols[3].width, 177.);
        restored.reset(cpu);
        assert_eq!(restored.global, p.global);
        let memory = Id::Builtin(Page::Memory);
        restored.layout(true, memory, true).apply(
            &mut cols,
            900.,
            true,
            false,
            restored.find(memory).unwrap().visibility(true),
        );
        restored.global.order(&mut cols);
        assert_eq!(cols[1].key(), "Disk");
    }
}
