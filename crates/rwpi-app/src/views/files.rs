//! Disk › File activity. Keep a local period across refreshes, including quiet files.

mod export;
mod group;
mod recent;

use group::{Branch, PathKey};

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, App, Context, Div, Entity, EventEmitter, Pixels, WeakEntity, Window,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    input::{Input, InputEvent, InputState},
    menu::{PopupMenu, PopupMenuItem},
    table::TableState,
    Icon, Sizable as _,
};
use rwpi_data::{
    collectors::{
        power::{self, ClockTime},
        process_control::FileAction,
    },
    model::{
        app_cpu::AppsCpu,
        disk::{format_rate, format_response, DiskBytes, FileIo, FileStats},
        memory::format_bytes,
        process_map::ProcessId,
    },
};

use super::applications::{copy_path_item, file_item, Selection};
use crate::{
    assets,
    components::{
        choice, icons,
        table::{self, ListColumn, ListTable},
        widgets::Figure,
    },
    i18n as tr,
    provider::{
        apps::{AppPart, FileActivity, FileSample},
        worker::Demand,
        AppsData, DataProvider, Schedule,
    },
    settings::{Choice, FilePeriod as Period, Settings, Switch},
    theme,
};

pub struct OpenOwner(pub Selection);
impl EventEmitter<OpenOwner> for FilesView {}

pub(super) fn owner_menu<V: EventEmitter<OpenOwner> + 'static>(
    mut menu: PopupMenu,
    view: &WeakEntity<V>,
    key: &str,
    id: ProcessId,
) -> PopupMenu {
    // Capture the instance at menu open, even if a refresh replaces the row.
    for (label, target) in [
        (tr::go_to_application(), Selection::App(key.to_owned())),
        (tr::go_to_process(), Selection::Process(id)),
    ] {
        let view = view.clone();
        menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
            let _ = view.update(cx, |_, cx| cx.emit(OpenOwner(target.clone())));
        }));
    }
    menu.separator()
}

#[derive(Clone, Hash, Eq, PartialEq)]
enum RowKey {
    Process(u32, Option<u64>, PathKey),
    Path(PathKey),
}

struct Owner {
    id: ProcessId,
    process: String,
    application: String,
    key: String,
}

#[derive(Clone)]
struct Row {
    branch: Branch,
    pid: u32,
    owner: Option<Arc<Owner>>,
    path: Arc<str>,
    original: Option<Arc<str>>,
    stats: FileStats,
    pending: Option<u64>,
    /// None for the accumulated byte counts.
    span: Option<Duration>,
}

impl Row {
    fn identity(&self) -> RowKey {
        if self.summary().is_some() {
            return RowKey::Path(self.path_key());
        }
        RowKey::Process(
            self.pid,
            self.owner.as_ref().map(|o| o.id.create_time),
            self.path_key(),
        )
    }

    fn resolve(&mut self, io: &FileIo) {
        if let Some(path) = self.pending.and_then(|id| io.resolved.get(&id)) {
            self.original = io.originals.get(path).map(|s| Arc::from(s.as_str()));
            self.path = path.as_str().into();
            self.pending = None;
        }
    }

    fn file(&self) -> &str {
        self.path
            .rsplit(['\\', '/'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tr::unknown())
    }

    fn process(&self) -> &str {
        if let Some(summary) = self.summary() {
            return &summary.names;
        }
        self.owner.as_ref().map_or("–", |o| &o.process)
    }

    fn application(&self) -> &str {
        self.owner.as_ref().map_or("–", |o| &o.application)
    }

    fn tid(&self) -> Option<u32> {
        self.stats.last.and_then(|request| request.tid)
    }

    fn offset(&self) -> Option<u64> {
        self.stats.last.and_then(|request| request.offset)
    }

    fn matches(&self, query: &str) -> bool {
        if let Some(pid) = query.strip_prefix("pid:") {
            return pid.trim().parse().ok() == Some(self.pid);
        }
        if let Some(tid) = query.strip_prefix("tid:") {
            return tid
                .trim()
                .parse()
                .is_ok_and(|id: u32| self.tid() == Some(id));
        }
        query.is_empty()
            || self.pid.to_string().contains(query)
            || self.path.to_lowercase().contains(query)
            || self
                .original
                .as_ref()
                .is_some_and(|s| s.to_lowercase().contains(query))
            || self.process().to_lowercase().contains(query)
            || self.application().to_lowercase().contains(query)
    }
}

fn rows(io: &FileIo, span: Duration, cpu: &AppsCpu) -> Vec<Row> {
    let pending_pids: HashSet<_> = io
        .pending
        .keys()
        .map(|&(pid, _, _)| pid)
        .chain(io.physical.keys().map(|&(pid, _)| pid))
        .collect();
    let mut owners = HashMap::new();
    for app in &cpu.apps {
        for &index in &app.processes {
            let process = &cpu.processes[index];
            if process.exit.is_none()
                && process.pid != 0
                && (io.processes.contains_key(&process.pid) || pending_pids.contains(&process.pid))
            {
                owners.insert(
                    process.pid,
                    Arc::new(Owner {
                        id: ProcessId {
                            pid: process.pid,
                            create_time: process.create_time,
                        },
                        process: process.name.clone(),
                        application: app.name.clone(),
                        key: app.key.clone(),
                    }),
                );
            }
        }
    }
    let mut rows = Vec::new();
    for (pid, path, stats) in io.named() {
        rows.push(Row {
            branch: Branch::Single,
            pid,
            pending: None,
            owner: owners.get(&pid).cloned(),
            path: Arc::from(path.as_str()),
            original: io.originals.get(path).map(|s| Arc::from(s.as_str())),
            stats,
            span: Some(span),
        });
    }
    for (&(pid, id, _), &stats) in &io.pending {
        rows.push(Row {
            branch: Branch::Single,
            pid,
            pending: Some(id),
            owner: owners.get(&pid).cloned(),
            path: "".into(),
            original: None,
            stats,
            span: Some(span),
        });
    }
    rows
}

#[derive(Default)]
struct FileHistory {
    pending: Vec<(Instant, Row)>,
    last: Arc<Vec<Row>>,
    last_truncated: bool,
    accumulated: Arc<Vec<Row>>,
    // Keep different process instances separate when Windows reuses a PID.
    indices: HashMap<RowKey, usize>,
    recent: recent::Recent,
    incomplete: bool,
    last_incomplete: bool,
    truncated: bool,
}

impl FileHistory {
    #[cfg(test)]
    fn record(&mut self, latest: Vec<Row>, truncated: bool, answers: &HashMap<u64, String>) {
        let mut io = FileIo::default();
        io.truncated = truncated;
        io.resolved = answers.clone();
        self.sample(latest, &io, Duration::from_secs(1));
    }

    fn sample(&mut self, mut latest: Vec<Row>, io: &FileIo, span: Duration) {
        let truncated = io.truncated;
        self.last_incomplete = io.incomplete();
        self.incomplete |= self.last_incomplete;
        self.recent.push(Instant::now(), span, &latest, io);
        self.truncated |= truncated;
        self.last_truncated = truncated;
        let now = Instant::now();
        // Reclassify only the original rows, keeping their process instance
        // and request timestamp. They never enter a later interval's rates.
        for (when, mut row) in std::mem::take(&mut self.pending) {
            row.resolve(io);
            if row.pending.is_some() && now.duration_since(when) < Duration::from_secs(10) {
                self.pending.push((when, row));
                continue;
            }
            self.accumulate(&row);
        }

        let mut unknown = HashMap::new();
        for row in &latest {
            if row.pending.is_some() && self.pending.len() < FileIo::MAX_ROWS {
                self.pending.push((now, row.clone()));
            } else {
                self.accumulate(row);
            }
            if row.path.is_empty() {
                unknown
                    .entry((row.pid, row.stats.disk))
                    .and_modify(|total: &mut Row| total.stats.add(row.stats))
                    .or_insert_with(|| row.clone());
            }
        }
        latest.retain(|row| !row.path.is_empty());
        latest.extend(unknown.into_values());
        self.last_truncated |= latest.len() > FileIo::MAX_ROWS;
        latest.truncate(FileIo::MAX_ROWS);
        self.last = Arc::new(latest);
    }

    fn accumulate(&mut self, row: &Row) {
        let key = row.identity();
        if let Some(&index) = self.indices.get(&key) {
            Arc::make_mut(&mut self.accumulated)[index]
                .stats
                .add(row.stats);
        } else if self.accumulated.len() < FileIo::MAX_ROWS {
            self.indices.insert(key, self.accumulated.len());
            Arc::make_mut(&mut self.accumulated).push(Row {
                span: None,
                pending: None,
                ..row.clone()
            });
        } else {
            self.truncated = true;
        }
    }

    fn list(&mut self, period: Period) -> Arc<Vec<Row>> {
        if period == Period::Minute {
            return self.recent.list();
        }
        if period == Period::LastRefresh {
            return self.last.clone();
        }
        if self.pending.is_empty() {
            return self.accumulated.clone();
        }
        let mut result = self.accumulated.as_ref().clone();
        let mut unknown = HashMap::new();
        for (_, row) in &self.pending {
            let key = row.identity();
            if let Some(&index) = self.indices.get(&key).or_else(|| unknown.get(&key)) {
                result[index].stats.add(row.stats);
            } else if result.len() < FileIo::MAX_ROWS {
                unknown.insert(key, result.len());
                result.push(Row {
                    span: None,
                    ..row.clone()
                });
            } else {
                self.truncated = true;
            }
        }
        Arc::new(result)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Col {
    File,
    Process,
    Pid,
    Read,
    Write,
    Total,
    Paging,
    NonCached,
    Ordinary,
    Flushes,
    Tid,
    Offset,
    Path,
    Application,
    Disk,
    Priority,
    Response,
    Reads,
    Writes,
    Size,
    Original,
}

fn columns(physical: bool) -> Vec<Col> {
    let mut cols = vec![
        Col::File,
        Col::Process,
        Col::Pid,
        Col::Read,
        Col::Write,
        Col::Total,
    ];
    if physical {
        cols.extend([Col::Response, Col::Priority, Col::Disk]);
    } else {
        cols.extend([
            Col::Paging,
            Col::NonCached,
            Col::Ordinary,
            Col::Flushes,
            Col::Tid,
        ]);
    }
    cols.extend([
        Col::Reads,
        Col::Writes,
        Col::Size,
        Col::Offset,
        Col::Path,
        Col::Original,
        Col::Application,
    ]);
    cols
}

fn amount(bytes: u64, span: Option<Duration>) -> String {
    let Some(span) = span else {
        return format_bytes(bytes);
    };
    if span.is_zero() {
        return "–".into();
    }
    format_rate(bytes as f64 / span.as_secs_f64())
}

impl Col {
    fn highlight_query<'a>(self, query: &'a str, text: &'a str) -> &'a str {
        // The row filter already verified the exact ID, including leading zeros.
        if query.starts_with("pid:") {
            return if self == Self::Pid { text } else { "" };
        }
        if query.starts_with("tid:") {
            return if self == Self::Tid { text } else { "" };
        }
        match self {
            Self::File
            | Self::Path
            | Self::Original
            | Self::Process
            | Self::Application
            | Self::Pid => query,
            _ => "",
        }
    }
}

impl ListColumn for Col {
    type Row = Row;
    type Filter = String;

    fn matches(row: &Row, query: &Self::Filter) -> bool {
        // Group summaries already contain only the members matching this query.
        row.summary().is_some() || row.matches(query)
    }

    fn arrange_rows(all: &[Row], sorted: &mut Vec<usize>) {
        group::arrange(all, sorted);
    }

    fn leading_width(self) -> f32 {
        if self == Self::File {
            32. + icons::FILE_LEADING_WIDTH
        } else {
            0.
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Disk => tr::disk(),
            Self::Priority => tr::io_priority(),
            Self::Response => tr::average_response_time(),
            Self::Original => tr::nt_path(),
            Self::Reads => tr::read_operations(),
            Self::Writes => tr::write_operations(),
            Self::Size => tr::mean_request(),
            Self::File => tr::file(),
            Self::Process => tr::process(),
            Self::Pid => "PID",
            Self::Read => tr::read(),
            Self::Write => tr::write(),
            Self::Total => tr::total(),
            Self::Paging => tr::file_paging(),
            Self::NonCached => tr::file_non_cached(),
            Self::Ordinary => tr::file_ordinary(),
            Self::Flushes => tr::file_flushes(),
            Self::Tid => tr::file_last_tid(),
            Self::Offset => tr::file_last_offset(),
            Self::Path => tr::path(),
            Self::Application => tr::app_kind(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::File | Self::Path => assets::FOLDER_ICON,
            Self::Process => assets::PROCESSES_ICON,
            Self::Pid => assets::PID_ICON,
            Self::Application => assets::APPLICATIONS_ICON,
            _ => assets::IO_ICON,
        }
    }

    fn width(self) -> f32 {
        match self {
            Self::File => 200. + icons::FILE_LEADING_WIDTH,
            Self::Path | Self::Original => 340.,
            Self::Disk => 72.,
            Self::Size | Self::Response | Self::Priority => 148.,
            Self::Process | Self::Application => 150.,
            Self::Pid => 72.,
            Self::Tid => 90.,
            Self::Offset => 148.,
            Self::Flushes => 88.,
            _ => 108.,
        }
    }

    fn right(self) -> bool {
        !matches!(
            self,
            Self::File
                | Self::Process
                | Self::Application
                | Self::Path
                | Self::Original
                | Self::Priority
        )
    }

    fn tooltip(self) -> Option<&'static str> {
        match self {
            Self::Pid => Some(tr::pid_tip()),
            Self::Paging | Self::NonCached | Self::Ordinary => Some(tr::file_flags_tip()),
            _ => None,
        }
    }

    fn text(self, row: &Row) -> String {
        match self {
            Self::Disk => row.stats.disk.map_or_else(|| "–".into(), |n| n.to_string()),
            Self::Original => row.original.as_deref().unwrap_or(&row.path).into(),
            Self::Reads => row.stats.reads.to_string(),
            Self::Writes => row.stats.writes.to_string(),
            Self::Size => row
                .stats
                .average_size()
                .map_or_else(|| "–".into(), format_bytes),
            Self::Response => row
                .stats
                .response_seconds()
                .map_or_else(|| "–".into(), format_response),
            Self::Priority => match row.stats.priority {
                Some(0) => tr::io_very_low(),
                Some(1) => tr::io_low(),
                Some(2) => tr::io_normal(),
                Some(3) => tr::io_high(),
                Some(4) => tr::io_critical(),
                _ => "–",
            }
            .into(),
            Self::File => row.file().into(),
            Self::Process => row.process().into(),
            Self::Pid => row
                .summary()
                .map_or_else(|| row.pid.to_string(), |s| s.pids.clone()),
            Self::Application => row.application().into(),
            Self::Path => row.path.to_string(),
            Self::Read => amount(row.stats.bytes.read, row.span),
            Self::Write => amount(row.stats.bytes.written, row.span),
            Self::Total => amount(row.stats.bytes.total(), row.span),
            Self::Paging => amount(row.stats.paging.total(), row.span),
            Self::NonCached => amount(row.stats.non_cached.total(), row.span),
            Self::Ordinary => amount(row.stats.ordinary.total(), row.span),
            Self::Flushes => row.stats.flushes.to_string(),
            Self::Tid => row.tid().map_or_else(|| "–".into(), |tid| tid.to_string()),
            Self::Offset => row
                .offset()
                .map_or_else(|| "–".into(), |offset| format!("{offset} B")),
        }
    }

    fn compare(self, a: &Row, b: &Row) -> Ordering {
        let text = |a: &str, b: &str| a.to_lowercase().cmp(&b.to_lowercase());
        match self {
            Self::Disk => a.stats.disk.cmp(&b.stats.disk),
            Self::Original => text(&self.text(a), &self.text(b)),
            Self::Priority => a.stats.priority.cmp(&b.stats.priority),
            Self::Reads => a.stats.reads.cmp(&b.stats.reads),
            Self::Writes => a.stats.writes.cmp(&b.stats.writes),
            Self::Response => a
                .stats
                .response_seconds()
                .partial_cmp(&b.stats.response_seconds())
                .unwrap_or(Ordering::Equal),
            Self::Size => a.stats.average_size().cmp(&b.stats.average_size()),
            Self::File => text(a.file(), b.file()),
            Self::Process => text(a.process(), b.process()),
            Self::Pid => a.pid.cmp(&b.pid),
            Self::Application => text(a.application(), b.application()),
            Self::Path => text(&a.path, &b.path),
            Self::Read => a.stats.bytes.read.cmp(&b.stats.bytes.read),
            Self::Write => a.stats.bytes.written.cmp(&b.stats.bytes.written),
            Self::Total => a.stats.bytes.total().cmp(&b.stats.bytes.total()),
            Self::Paging => a.stats.paging.total().cmp(&b.stats.paging.total()),
            Self::NonCached => a.stats.non_cached.total().cmp(&b.stats.non_cached.total()),
            Self::Ordinary => a.stats.ordinary.total().cmp(&b.stats.ordinary.total()),
            Self::Flushes => a.stats.flushes.cmp(&b.stats.flushes),
            Self::Tid => a.tid().cmp(&b.tid()),
            Self::Offset => a.offset().cmp(&b.offset()),
        }
        .then_with(|| a.path.cmp(&b.path))
        .then_with(|| a.stats.disk.cmp(&b.stats.disk))
        .then_with(|| a.pid.cmp(&b.pid))
    }

    fn cell(self, row: &Row, query: &Self::Filter) -> (Div, Option<String>) {
        let text = self.text(row);
        let breakdown = |bytes: DiskBytes| {
            format!(
                "{} · {}\n{} · {}",
                tr::read(),
                amount(bytes.read, row.span),
                tr::write(),
                amount(bytes.written, row.span)
            )
        };
        let tip = match self {
            Self::File if row.stats.disk.is_some() => format!(
                "{}\n{} · {}\n{} · {}",
                if row.path.is_empty() {
                    tr::unknown()
                } else {
                    &row.path
                },
                tr::disk(),
                Self::Disk.text(row),
                tr::file_last_offset(),
                Self::Offset.text(row)
            ),
            Self::File => format!(
                "{}\n{} · {}\n{} · {}",
                if row.path.is_empty() {
                    tr::unknown()
                } else {
                    &row.path
                },
                tr::file_last_tid(),
                Self::Tid.text(row),
                tr::file_last_offset(),
                Self::Offset.text(row)
            ),
            Self::Paging => breakdown(row.stats.paging),
            Self::NonCached => breakdown(row.stats.non_cached),
            Self::Ordinary => breakdown(row.stats.ordinary),
            _ => text.clone(),
        };
        let hits = table::highlight::ranges(&text, self.highlight_query(query, &text));
        let label = table::highlight::marked(text, hits);
        if self != Self::File {
            return (table::cell_content(label, self.right()), Some(tip));
        }
        let cell = icons::file_cell(&row.path, label);
        let cell = if row.is_child() || row.summary().is_some() {
            div()
                .size_full()
                .flex()
                .items_center()
                .when_some(row.summary(), |d, summary| {
                    let icon = if summary.expanded {
                        assets::CHEVRON_DOWN_ICON
                    } else {
                        assets::CHEVRON_RIGHT_ICON
                    };
                    d.pl_2().child(Icon::empty().path(icon).small())
                })
                .when(row.is_child(), |d| {
                    d.pl(px(32.)).text_color(rgb(theme::text_muted()))
                })
                .child(cell)
        } else {
            cell
        };
        (cell, Some(tip))
    }
}

fn totals(list: &ListTable<Col>) -> Vec<Figure<Col>> {
    let mut sum = FileStats::default();
    let mut count = 0;
    for row in list.listed().filter(|row| !row.is_child()) {
        sum.add(row.stats);
        count += 1;
    }
    let span = list.all().first().and_then(|r| r.span);
    let paths = list.all().iter().filter(|r| !r.is_child()).count();
    let mut figures = vec![
        Figure::new(Col::File, tr::file(), count.to_string())
            .of((count != paths).then(|| tr::of_all(paths))),
        Figure::new(Col::Read, tr::read(), amount(sum.bytes.read, span)),
        Figure::new(Col::Write, tr::write(), amount(sum.bytes.written, span)),
        Figure::new(Col::Total, tr::total(), amount(sum.bytes.total(), span)),
    ];
    if list
        .columns()
        .iter()
        .any(|c| matches!(c, Col::Response | Col::Priority | Col::Disk))
        || sum.disk.is_some()
    {
        figures.push(Figure::new(
            Col::Response,
            tr::average_response_time(),
            sum.response_seconds()
                .map_or_else(|| "–".into(), format_response),
        ));
    } else {
        figures.extend([
            Figure::new(
                Col::Paging,
                tr::file_paging(),
                amount(sum.paging.total(), span),
            ),
            Figure::new(
                Col::NonCached,
                tr::file_non_cached(),
                amount(sum.non_cached.total(), span),
            ),
            Figure::new(
                Col::Ordinary,
                tr::file_ordinary(),
                amount(sum.ordinary.total(), span),
            ),
            Figure::new(Col::Flushes, tr::file_flushes(), sum.flushes.to_string()),
        ]);
    }
    figures.extend([
        Figure::new(Col::Reads, tr::read_operations(), sum.reads.to_string()),
        Figure::new(Col::Writes, tr::write_operations(), sum.writes.to_string()),
        Figure::new(
            Col::Size,
            tr::mean_request(),
            sum.average_size().map_or_else(|| "–".into(), format_bytes),
        ),
    ]);
    figures
}

enum Status {
    Loading,
    Ready,
    NeedsAdmin,
    Unavailable,
}

pub struct FilesView {
    data: Entity<AppsData>,
    demand: Option<Demand>,
    generation: u64,
    period: Period,
    grouped: bool,
    expanded: HashSet<PathKey>,
    history: FileHistory,
    physical_history: FileHistory,
    physical: bool,
    disk_unavailable: bool,
    selected: HashSet<RowKey>,
    export_error: Option<String>,
    status: Status,
    updated_at: Option<ClockTime>,
    picker: table::Picker<Self>,
    input: Entity<InputState>,
    table: Entity<TableState<ListTable<Col>>>,
    width: Pixels,
}

impl FilesView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).apps.clone();
        let mut list = ListTable::<Col>::new(
            (Col::Total, true),
            Some((Col::Path, 240.)),
            tr::no_matching_files,
        );
        list.set_rows(Arc::default(), columns(false));
        for col in [
            Col::Ordinary,
            Col::Tid,
            Col::Offset,
            Col::Application,
            Col::Original,
            Col::Reads,
            Col::Writes,
            Col::Size,
        ] {
            list.show_column(col, false);
        }
        let view = cx.weak_entity();
        let selection = view.clone();
        list.decorate_rows(move |element, row, cx| {
            let key = row.identity();
            let selected = selection
                .upgrade()
                .is_some_and(|v| v.read(cx).selected.contains(&key));
            let view = selection.clone();
            element
                .cursor_pointer()
                .when(selected, |d| d.bg(rgb(theme::selected())))
                .on_click(move |event, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let toggle = event.modifiers().control;
                        if let RowKey::Path(path) = &key {
                            if !toggle {
                                if !this.expanded.remove(path) {
                                    this.expanded.insert(path.clone());
                                }
                                this.show_rows(cx);
                                return;
                            }
                        }
                        let was_selected = this.selected.contains(&key);
                        if !toggle {
                            this.selected.clear();
                        }
                        if was_selected {
                            this.selected.remove(&key);
                        } else {
                            this.selected.insert(key.clone());
                        }
                        this.table.update(cx, |_, cx| cx.notify());
                        cx.notify();
                    });
                })
        });
        let apps = data.clone();
        list.row_menu(move |mut menu, row, cx| {
            if let Some(owner) = row.owner.as_ref().filter(|o| {
                apps.read(cx).cpu().is_some_and(|cpu| {
                    cpu.value.processes.iter().any(|p| {
                        p.pid == o.id.pid && p.create_time == o.id.create_time && p.exit.is_none()
                    })
                })
            }) {
                menu = owner_menu(menu, &view, &owner.key, owner.id);
            }
            let path = (!row.path.is_empty()).then_some(row.path.as_ref());
            for (label, csv) in [(tr::copy(), false), (tr::export_rows(), true)] {
                let view = view.clone();
                let clicked = row.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.output(Some(&clicked), csv, cx));
                }));
            }
            menu.separator()
                .item(copy_path_item(path))
                .item(file_item(FileAction::OpenLocation, path))
                .item(file_item(FileAction::Properties, path))
        });
        let table = table::list(list, window, cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter_processes()));
        cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let query = input.read(cx).value().trim().to_lowercase();
                this.selected.clear();
                this.table.update(cx, |table, cx| {
                    table.delegate_mut().set_filter(query);
                    cx.notify();
                });
                if this.grouped {
                    this.show_rows(cx);
                }
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(&data, |this, _, sample: &FileSample, cx| {
            this.receive(sample, cx)
        })
        .detach();
        cx.observe_global::<Settings>(|this, cx| {
            if let Some(demand) = &this.demand {
                demand.set_schedule(Self::schedule(cx));
            }
        })
        .detach();
        Self {
            data,
            demand: None,
            generation: 0,
            period: cx.global::<Settings>().file_period,
            grouped: cx.global::<Settings>().file_group_by_path.is_on(),
            expanded: HashSet::new(),
            history: FileHistory::default(),
            physical_history: FileHistory::default(),
            physical: false,
            disk_unavailable: false,
            selected: HashSet::new(),
            export_error: None,
            status: Status::Loading,
            updated_at: None,
            picker: table::Picker::new(window, cx, |view| &mut view.picker),
            input,
            table,
            width: px(0.),
        }
    }

    fn schedule(cx: &App) -> Schedule {
        Schedule::Every(cx.global::<Settings>().disk_update.interval())
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.demand.is_some() {
            return;
        }
        self.updated_at = None;
        self.status = Status::Loading;
        self.demand = active.then(|| {
            let demand = self
                .data
                .read(cx)
                .demand(AppPart::Files, Self::schedule(cx));
            demand.refresh();
            demand
        });
        cx.notify();
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.language_changed(window, cx);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(tr::filter_processes(), window, cx)
        });
        self.table.update(cx, |table, cx| table.refresh(cx));
        cx.notify();
    }

    fn receive(&mut self, sample: &FileSample, cx: &mut Context<Self>) {
        if self.demand.is_none() || sample.generation != self.generation {
            return;
        }
        self.updated_at = Some(power::local_time());
        self.status = match &sample.activity {
            FileActivity::Sample(io, span) => {
                self.disk_unavailable = io.disk_unavailable;
                let (physical, logical) = rows(io, *span, &sample.cpu)
                    .into_iter()
                    .partition(|r| r.stats.disk.is_some());
                self.history.sample(logical, io, *span);
                self.physical_history.sample(physical, io, *span);
                Status::Ready
            }
            FileActivity::NeedsAdmin => {
                self.history = FileHistory::default();
                self.physical_history = FileHistory::default();
                self.selected.clear();
                Status::NeedsAdmin
            }
            FileActivity::Unavailable => Status::Unavailable,
        };
        self.show_rows(cx);
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        let history = if self.physical {
            &mut self.physical_history
        } else {
            &mut self.history
        };
        let mut all = history.list(self.period);
        if self.grouped {
            let query = self.input.read(cx).value().trim().to_lowercase();
            all = group::rows(&all, &query, &self.expanded);
        }
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().set_rows(all, columns(self.physical)) {
                table.refresh(cx);
            }
            if !self.selected.is_empty() {
                let visible: HashSet<_> = table.delegate().listed().map(Row::identity).collect();
                self.selected.retain(|id| visible.contains(id));
            }
            cx.notify();
        });
        cx.notify();
    }

    fn set_physical(&mut self, value: bool, cx: &mut Context<Self>) {
        self.physical = value;
        self.selected.clear();
        self.show_rows(cx);
    }

    fn save_option(cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        cx.update_global::<Settings, _>(|settings, _| {
            change(settings);
            if let Err(e) = settings.save() {
                tracing::warn!("cannot save settings: {e:#}");
            }
        });
    }

    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        if cx.global::<Settings>().file_period != period {
            Self::save_option(cx, |s| s.file_period = period);
        }
        self.period = period;
        self.show_rows(cx);
    }

    fn set_grouped(&mut self, grouped: bool, cx: &mut Context<Self>) {
        self.grouped = grouped;
        self.selected.clear();
        Self::save_option(cx, |s| {
            s.file_group_by_path = if grouped { Switch::On } else { Switch::Off };
        });
        self.show_rows(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.generation = self.data.read(cx).clear_files();
        self.expanded.clear();
        self.history = FileHistory::default();
        self.physical_history = FileHistory::default();
        self.selected.clear();
        self.updated_at = None;
        self.show_rows(cx);
        if let Some(demand) = &self.demand {
            demand.refresh();
        }
    }

    pub fn refresh_button(&self, cx: &mut Context<Self>) -> Div {
        table::refresh_stamp(
            Self::schedule(cx),
            false,
            self.width < px(648.),
            self.updated_at,
        )
        .child(
            Button::new("files-refresh")
                .outline()
                .small()
                .icon(Icon::empty().path(assets::REFRESH_ICON))
                .tooltip(tr::refresh_now())
                .on_click(cx.listener(|view, _, _, _| {
                    if let Some(demand) = &view.demand {
                        demand.refresh();
                    }
                })),
        )
    }

    fn show_column(&mut self, col: Col, visible: bool, cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            if table.delegate_mut().show_column(col, visible) {
                table.refresh(cx);
            }
        });
        cx.notify();
    }
}

impl crate::views::MinSize for FilesView {
    fn min_size(&self, _: &App) -> gpui::Size<Pixels> {
        gpui::size(px(520.), px(320.))
    }
}

impl Render for FilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let frame = div().size_full().flex().flex_col();
        let history = if self.physical {
            &self.physical_history
        } else {
            &self.history
        };
        let (truncated, incomplete) = match self.status {
            Status::Loading => return frame.child(table::empty(tr::updating())),
            Status::NeedsAdmin => {
                return frame.child(table::empty(tr::file_activity_access()).px_4())
            }
            Status::Unavailable => {
                return frame.child(table::empty(tr::update_failed(tr::file_activity())))
            }
            Status::Ready => match self.period {
                Period::LastRefresh => (history.last_truncated, history.last_incomplete),
                Period::Minute => (history.recent.truncated, history.recent.incomplete),
                Period::SinceClear => (history.truncated, history.incomplete),
            },
        };
        self.table.update(cx, |table, cx| {
            let figures = totals(table.delegate());
            table.delegate_mut().set_totals(figures);
            if table.delegate_mut().set_width(self.width) {
                table.refresh(cx);
            }
        });
        let controls = div()
            .flex_none()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .items_center()
            .gap_3()
            .child(
                div().flex_1().min_w(px(120.)).max_w(px(300.)).child(
                    Input::new(&self.input).small().cleanable(true).prefix(
                        Icon::empty()
                            .path(assets::SEARCH_ICON)
                            .text_color(rgb(theme::text_muted())),
                    ),
                ),
            )
            .child(choice::menu(
                "file-mode",
                tr::file_activity(),
                true,
                [(false, tr::file_i_o()), (true, tr::physical_io())],
                self.physical,
                cx,
                Self::set_physical,
            ))
            .child(choice::menu(
                "file-period",
                tr::period(),
                self.width < px(950.),
                Period::ALL.iter().map(|&value| (value, value.label())),
                self.period,
                cx,
                Self::set_period,
            ))
            .child(choice::labeled_switch(
                "file-group-by-path",
                tr::group_by_path(),
                self.grouped,
                cx,
                Self::set_grouped,
            ))
            .child(
                Button::new("clear-files")
                    .small()
                    .ghost()
                    .label(tr::clear())
                    .tooltip(tr::clear_tip())
                    .on_click(cx.listener(|view, _, _, cx| view.clear(cx))),
            )
            .when(!self.selected.is_empty(), |d| {
                d.child(
                    Button::new("copy-files")
                        .small()
                        .outline()
                        .label(format!("{} ({})", tr::copy(), self.selected.len()))
                        .on_click(cx.listener(|view, _, _, cx| view.output(None, false, cx))),
                )
            })
            .child(
                Button::new("export-files")
                    .small()
                    .outline()
                    .label(tr::export_rows())
                    .on_click(cx.listener(|view, _, _, cx| view.output(None, true, cx))),
            )
            .child(div().flex_1())
            .child(self.picker.button(self.width < px(700.), cx));
        let body = div()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .relative()
            .child(table::measure(cx.weak_entity(), |view: &mut Self| {
                &mut view.width
            }))
            .child(table::table(&self.table).header_row_height(table::TOTALS_HEIGHT));
        frame
            .child(controls)
            .children(
                [
                    incomplete.then(tr::incomplete_trace),
                    (self.physical && self.disk_unavailable).then(tr::disk_unavailable),
                    self.export_error.as_deref(),
                ]
                .into_iter()
                .flatten()
                .map(|msg| {
                    div()
                        .px_4()
                        .text_sm()
                        .text_color(rgb(theme::warning()))
                        .child(msg.to_owned())
                }),
            )
            .when(truncated, |d| {
                d.child(
                    div()
                        .px_4()
                        .text_sm()
                        .text_color(rgb(theme::warning()))
                        .child(tr::file_activity_truncated()),
                )
            })
            .child(table::body(
                body,
                self.picker.panel(&self.table, None, Self::show_column, cx),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::app_cpu::{AppCpu, ExitInfo, ProcessCpu};

    fn ordinary(read: u64, written: u64) -> FileStats {
        let bytes = DiskBytes { read, written };
        FileStats {
            bytes,
            ordinary: bytes,
            ..Default::default()
        }
    }

    #[test]
    fn rolling_rates_include_quiet_time_expire_and_resolve_nt_paths() {
        let mut recent = recent::Recent::default();
        let mut io = FileIo::default();
        io.pending.insert((42, 7, None), ordinary(600, 0));
        io.lost_events = 3;
        let start = Instant::now();
        let first = rows(&io, Duration::from_secs(1), &AppsCpu::default());
        recent.push(start, Duration::from_secs(1), &first, &io);
        let mut names = FileIo::default();
        names.resolved.insert(7, r"C:\file".into());
        names
            .originals
            .insert(r"C:\file".into(), r"\Device\HarddiskVolume1\file".into());
        recent.push(
            start + Duration::from_secs(4),
            Duration::from_secs(4),
            &[],
            &names,
        );
        let snapshot = recent.list();
        assert_eq!(snapshot.len(), 1);
        assert_eq!(Col::Read.text(&snapshot[0]), format_rate(120.));
        assert_eq!(
            Col::Original.text(&snapshot[0]),
            r"\Device\HarddiskVolume1\file"
        );
        assert!(recent.incomplete);
        recent.push(
            start + Duration::from_secs(60),
            Duration::from_secs(1),
            &[],
            &names,
        );
        assert!(recent.list().is_empty());
        assert!(!recent.incomplete);
    }

    #[test]
    fn rolling_rates_use_whole_samples_at_the_window_edge() {
        let mut recent = recent::Recent::default();
        let mut io = FileIo::default();
        let start = Instant::now();
        for (end, seconds) in [(0, 4), (59, 59)] {
            let span = Duration::from_secs(seconds);
            io.processes.insert(
                42,
                HashMap::from([("file".into(), ordinary(100 * seconds, 0))]),
            );
            let sample = rows(&io, span, &AppsCpu::default());
            recent.push(start + Duration::from_secs(end), span, &sample, &io);
        }
        assert_eq!(Col::Read.text(&recent.list()[0]), format_rate(100.));
    }

    #[test]
    fn physical_rows_and_unknowns_are_grouped_per_device() {
        let mut io = FileIo::default();
        let mut history = FileHistory::default();
        for disk in 0..2 {
            let stats = FileStats {
                disk: Some(disk),
                bytes: DiskBytes {
                    read: 1024,
                    written: 0,
                },
                reads: 2,
                timed: 2,
                response_ns: 4_000_000,
                priority: Some(2),
                ..Default::default()
            };
            io.physical
                .insert((7, disk), HashMap::from([("same.bin".into(), stats)]));
            io.pending.insert((7, 9, Some(disk)), stats);
        }
        let span = Duration::from_secs(1);
        history.sample(rows(&io, span, &AppsCpu::default()), &io, span);
        for period in [Period::LastRefresh, Period::Minute, Period::SinceClear] {
            let all = history.list(period);
            assert_eq!(all.len(), 4);
            assert_eq!(Col::Size.text(&all[0]), format_bytes(512));
            assert_eq!(Col::Response.text(&all[0]), format_response(0.002));
            assert_eq!(Col::Priority.text(&all[0]), tr::io_normal());
        }
        assert!(columns(true).contains(&Col::Response));
        assert!(!columns(false).contains(&Col::Response));
    }

    #[test]
    fn late_names_move_only_the_matching_bytes_and_never_replay_rates() {
        let mut history = FileHistory::default();
        let mut io = FileIo::default();
        io.pending.insert((42, 100, None), ordinary(10, 0));
        io.pending.insert((42, 101, None), ordinary(0, 35));
        let cpu = AppsCpu::default();
        let first = || rows(&io, Duration::from_secs(1), &cpu);
        history.record(first(), false, &HashMap::new());
        assert_eq!(history.last.len(), 1);
        assert_eq!(history.last[0].stats.bytes.total(), 45);
        assert_eq!(history.list(Period::SinceClear)[0].stats.bytes.total(), 45);
        let answers = HashMap::from([(100, "source.mp4".to_owned())]);
        history.record(Vec::new(), false, &answers);
        assert!(history.last.is_empty());
        let period = history.list(Period::SinceClear);
        assert_eq!(period.len(), 2);
        assert_eq!(
            period.iter().find(|r| r.path.is_empty()).unwrap().stats,
            ordinary(0, 35)
        );
        assert_eq!(
            period
                .iter()
                .find(|r| r.file() == "source.mp4")
                .unwrap()
                .stats,
            ordinary(10, 0)
        );
        history.pending[0].0 -= Duration::from_secs(11);
        history.record(Vec::new(), false, &HashMap::new());
        assert!(history.pending.is_empty());
        assert_eq!(
            history
                .list(Period::SinceClear)
                .iter()
                .map(|r| r.stats.bytes.total())
                .sum::<u64>(),
            45
        );
        history = FileHistory::default();
        history.record(Vec::new(), false, &answers);
        assert!(history.list(Period::SinceClear).is_empty());
    }

    #[test]
    fn file_search_highlights_only_fields_used_by_the_filter() {
        assert_eq!(Col::Pid.highlight_query("pid:004", "4"), "4");
        assert_eq!(Col::Tid.highlight_query("tid: 42", "42"), "42");
        assert_eq!(Col::Pid.highlight_query("tid:42", "42"), "");
        assert_eq!(Col::Tid.highlight_query("42", "42"), "");
        assert_eq!(Col::Read.highlight_query("42", "42 KB"), "");
        assert_eq!(Col::File.highlight_query("read", "ReadMe.txt"), "read");
        assert_eq!(
            Col::Original.highlight_query("device", r"\Device\Disk"),
            "device"
        );
    }

    #[test]
    fn since_clear_keeps_quiet_paths_and_totals_only_the_filtered_rows() {
        let mut history = FileHistory::default();
        let row = |path: &str, read, written| Row {
            branch: Branch::Single,
            pending: None,
            original: None,
            pid: 7,
            owner: None,
            path: path.into(),
            stats: ordinary(read, written),
            span: Some(Duration::from_secs(2)),
        };
        let mut table = ListTable::<Col>::new((Col::Total, true), None, tr::no_matching_files);
        history.record(
            vec![row("one", 200, 0), row("two", 0, 30)],
            true,
            &HashMap::new(),
        );
        table.set_rows(history.list(Period::LastRefresh), columns(false));
        assert_eq!(totals(&table)[3].value, format_rate(115.));
        table.set_filter("two".into());
        history.record(vec![row("one", 300, 70)], false, &HashMap::new());
        assert!(!history.last_truncated);
        assert!(history.truncated);
        table.set_rows(history.list(Period::SinceClear), columns(false));
        assert_eq!(totals(&table)[3].value, format_bytes(30));
        table.set_filter(String::new());
        assert_eq!(totals(&table)[3].value, format_bytes(600));
        let first = table.listed().next().unwrap();
        assert_eq!(Col::Read.text(first), format_bytes(500));
        assert_eq!(Col::Write.text(first), format_bytes(70));
        history.record(Vec::new(), false, &HashMap::new());
        assert!(history.list(Period::LastRefresh).is_empty());
        assert_eq!(history.list(Period::SinceClear).len(), 2);
        history = FileHistory::default();
        assert!(history.list(Period::SinceClear).is_empty());
        assert!(!history.truncated);
    }

    #[test]
    fn file_details_follow_periods_filters_and_request_time() {
        use rwpi_data::model::disk::FileRequest;
        let row = |pid, stats| Row {
            branch: Branch::Single,
            pending: None,
            original: None,
            pid,
            owner: None,
            path: "mapped.bin".into(),
            stats,
            span: Some(Duration::from_secs(2)),
        };
        let bytes = DiskBytes {
            read: 0,
            written: 512,
        };
        let paging = FileStats {
            bytes,
            paging: bytes,
            non_cached: bytes,
            last: Some(FileRequest {
                stamp: 9,
                tid: Some(5678),
                offset: Some(8192),
            }),
            ..Default::default()
        };
        let flush = FileStats {
            flushes: 2,
            last: Some(FileRequest {
                stamp: 10,
                tid: Some(1234),
                offset: None,
            }),
            ..Default::default()
        };
        let mut history = FileHistory::default();
        history.record(
            vec![row(4, paging), row(7, ordinary(512, 0))],
            false,
            &HashMap::new(),
        );
        let latest = history.list(Period::LastRefresh);
        assert_eq!(Col::Paging.text(&latest[0]), format_rate(256.));
        assert_eq!(Col::Offset.text(&latest[0]), "8192 B");
        assert!(latest[0].matches("tid:5678"));
        assert!(!latest[0].matches("tid:567"));
        assert!(!latest[1].matches("tid:"));
        assert!(latest[0].matches("pid:4"));
        assert!(!row(44, paging).matches("pid:4"));
        assert!(Col::NonCached.compare(&latest[0], &latest[1]).is_gt());
        history.record(vec![row(4, flush)], false, &HashMap::new());
        assert_eq!(Col::Paging.text(&history.last[0]), format_rate(0.));
        let mut table = ListTable::<Col>::new((Col::Flushes, true), None, tr::no_matching_files);
        table.set_rows(history.list(Period::SinceClear), columns(false));
        table.set_filter("tid:1234".into());
        let first = table.listed().next().unwrap();
        assert_eq!(Col::Tid.text(first), "1234");
        assert_eq!(Col::Offset.text(first), "–");
        assert_eq!(Col::Flushes.text(first), "2");
        let figures = totals(&table);
        let value = |col| {
            figures
                .iter()
                .find(|f| f.column == col)
                .unwrap()
                .value
                .as_str()
        };
        for col in [Col::Total, Col::Paging, Col::NonCached] {
            assert_eq!(value(col), format_bytes(512));
        }
        assert_eq!(value(Col::Ordinary), format_bytes(0));
        assert_eq!(value(Col::Flushes), "2");
    }

    #[test]
    fn since_clear_separates_process_instances_and_unresolved_pids() {
        let mut history = FileHistory::default();
        for created in [Some(1), Some(1), None, Some(2)] {
            let row = Row {
                branch: Branch::Single,
                pending: None,
                original: None,
                pid: 42,
                owner: created.map(|create_time| {
                    Arc::new(Owner {
                        id: ProcessId {
                            pid: 42,
                            create_time,
                        },
                        process: "editor.exe".into(),
                        application: "Editor".into(),
                        key: "editor".into(),
                    })
                }),
                path: "same.txt".into(),
                stats: ordinary(1, 0),
                span: Some(Duration::from_secs(1)),
            };
            history.record(vec![row], false, &HashMap::new());
        }
        let totals = history.list(Period::SinceClear);
        assert_eq!(totals.len(), 3);
        assert_eq!(totals[0].stats.bytes.read, 2);
        assert!(totals[1].owner.is_none());
        assert!(Col::Total.compare(&totals[0], &totals[2]).is_gt());
    }

    #[test]
    fn activity_sorts_by_bytes_and_filters_paths_and_live_owners() {
        let mut io = FileIo::default();
        let path = r"C:\Work\Report.txt";
        io.processes.insert(
            42,
            HashMap::from([
                (path.into(), ordinary(180, 20)),
                (String::new(), ordinary(16, 0)),
            ]),
        );
        io.processes
            .insert(17, HashMap::from([(path.into(), ordinary(0, 90))]));
        let cpu = AppsCpu {
            processes: vec![
                ProcessCpu {
                    pid: 42,
                    create_time: 3,
                    name: "edit.exe".into(),
                    ..Default::default()
                },
                ProcessCpu {
                    pid: 42,
                    create_time: 1,
                    exit: Some(ExitInfo::default()),
                    ..Default::default()
                },
            ],
            apps: vec![AppCpu {
                name: "Writer".into(),
                processes: vec![0, 1],
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut table = ListTable::<Col>::new((Col::Total, true), None, tr::no_matching_files);
        table.set_rows(
            Arc::new(rows(&io, Duration::from_secs(2), &cpu)),
            columns(false),
        );
        let sorted: Vec<_> = table.listed().collect();
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].file(), "Report.txt");
        assert_eq!(sorted[0].owner.as_ref().unwrap().id.create_time, 3);
        assert!(sorted[0].matches("edit") && sorted[0].matches("writer"));
        assert_eq!(Col::Read.text(sorted[0]), format_rate(90.));
        assert!(sorted[1].owner.is_none());
        assert_eq!(sorted[2].file(), tr::unknown());
        assert_eq!(totals(&table)[3].value, format_rate(153.));
        table.set_filter(r"\work".into());
        assert_eq!(table.listed().count(), 2);
        assert_eq!(totals(&table)[3].value, format_rate(145.));
        table.set_filter("17".into());
        assert_eq!(table.listed().count(), 1);
        assert_eq!(totals(&table)[2].value, format_rate(45.));
    }
}
