//! Disk › File activity. Keep a local period across refreshes, including quiet files.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Context, Div, Entity, EventEmitter, Pixels, Window,
};
use gpui_component::{
    button::Button,
    input::{Input, InputEvent, InputState},
    menu::PopupMenuItem,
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
        disk::{format_rate, DiskBytes, FileIo, FileStats},
        memory::format_bytes,
        process_map::ProcessId,
    },
};

use super::applications::{copy_path_item, file_item, Selection};
use crate::{
    assets,
    components::{
        choice::{self, Period},
        table::{self, ListColumn, ListTable},
        tooltip,
        widgets::Figure,
    },
    i18n as tr,
    provider::{
        apps::{AppPart, FileActivity, FileSample},
        worker::Demand,
        AppsData, DataProvider, Schedule,
    },
    settings::Settings,
    theme,
};

pub struct OpenOwner(pub Selection);
impl EventEmitter<OpenOwner> for FilesView {}

struct Owner {
    id: ProcessId,
    process: String,
    application: String,
    key: String,
}

#[derive(Clone)]
struct Row {
    pid: u32,
    owner: Option<Arc<Owner>>,
    path: Arc<str>,
    stats: FileStats,
    /// None for the accumulated byte counts.
    span: Option<Duration>,
}

impl Row {
    fn file(&self) -> &str {
        self.path
            .rsplit(['\\', '/'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tr::unknown())
    }

    fn process(&self) -> &str {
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
            || self.process().to_lowercase().contains(query)
            || self.application().to_lowercase().contains(query)
    }
}

fn rows(io: &FileIo, span: Duration, cpu: &AppsCpu) -> Vec<Row> {
    let mut owners = HashMap::new();
    for app in &cpu.apps {
        for &index in &app.processes {
            let process = &cpu.processes[index];
            if process.exit.is_none() && process.pid != 0 && io.processes.contains_key(&process.pid)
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
    for (&pid, files) in &io.processes {
        for (path, &stats) in files {
            rows.push(Row {
                pid,
                owner: owners.get(&pid).cloned(),
                path: Arc::from(path.as_str()),
                stats,
                span: Some(span),
            });
        }
    }
    rows
}

#[derive(Default)]
struct FileHistory {
    last: Arc<Vec<Row>>,
    last_truncated: bool,
    accumulated: Arc<Vec<Row>>,
    // Keep different process instances separate when Windows reuses a PID.
    indices: HashMap<(u32, Option<u64>, Arc<str>), usize>,
    truncated: bool,
}

impl FileHistory {
    fn record(&mut self, latest: Vec<Row>, truncated: bool) {
        self.truncated |= truncated;
        self.last_truncated = truncated;
        for row in &latest {
            let key = (
                row.pid,
                row.owner.as_ref().map(|o| o.id.create_time),
                row.path.clone(),
            );
            if let Some(&index) = self.indices.get(&key) {
                Arc::make_mut(&mut self.accumulated)[index]
                    .stats
                    .add(row.stats);
            } else if self.accumulated.len() < FileIo::MAX_ROWS {
                self.indices.insert(key, self.accumulated.len());
                Arc::make_mut(&mut self.accumulated).push(Row {
                    span: None,
                    ..row.clone()
                });
            } else {
                self.truncated = true;
            }
        }
        self.last = Arc::new(latest);
    }

    fn list(&self, period: Period) -> Arc<Vec<Row>> {
        match period {
            Period::LastRefresh => self.last.clone(),
            Period::SinceClear => self.accumulated.clone(),
        }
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
}

fn columns() -> Vec<Col> {
    vec![
        Col::File,
        Col::Process,
        Col::Pid,
        Col::Read,
        Col::Write,
        Col::Total,
        Col::Paging,
        Col::NonCached,
        Col::Ordinary,
        Col::Flushes,
        Col::Tid,
        Col::Offset,
        Col::Path,
        Col::Application,
    ]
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

impl ListColumn for Col {
    type Row = Row;

    fn label(self) -> &'static str {
        match self {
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
            Self::File => 200.,
            Self::Path => 340.,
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
            Self::File | Self::Process | Self::Application | Self::Path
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
            Self::File => row.file().into(),
            Self::Process => row.process().into(),
            Self::Pid => row.pid.to_string(),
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
        .then_with(|| a.pid.cmp(&b.pid))
    }

    fn cell(self, row: &Row, id: usize, _: &Context<TableState<ListTable<Self>>>) -> AnyElement {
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
        table::cell(text, self.right())
            .id(("file-cell", id))
            .tooltip(tooltip::text(tip))
            .into_any_element()
    }
}

fn totals(list: &ListTable<Col>) -> Vec<Figure<Col>> {
    let mut sum = FileStats::default();
    let mut count = 0;
    for row in list.listed() {
        sum.add(row.stats);
        count += 1;
    }
    let span = list.all().first().and_then(|r| r.span);
    vec![
        Figure::new(Col::File, tr::file(), count.to_string())
            .of((count != list.all().len()).then(|| tr::of_all(list.all().len()))),
        Figure::new(Col::Read, tr::read(), amount(sum.bytes.read, span)),
        Figure::new(Col::Write, tr::write(), amount(sum.bytes.written, span)),
        Figure::new(Col::Total, tr::total(), amount(sum.bytes.total(), span)),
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
    ]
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
    history: FileHistory,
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
        list.set_rows(Arc::default(), columns());
        for col in [Col::Ordinary, Col::Tid, Col::Offset, Col::Application] {
            list.show_column(col, false);
        }
        let view = cx.weak_entity();
        let apps = data.clone();
        list.row_menu(move |mut menu, row, cx| {
            if let Some(owner) = row.owner.as_ref().filter(|o| {
                apps.read(cx).cpu().is_some_and(|cpu| {
                    cpu.value.processes.iter().any(|p| {
                        p.pid == o.id.pid && p.create_time == o.id.create_time && p.exit.is_none()
                    })
                })
            }) {
                for (label, target) in [
                    (tr::go_to_application(), Selection::App(owner.key.clone())),
                    (tr::go_to_process(), Selection::Process(owner.id)),
                ] {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |_, cx| cx.emit(OpenOwner(target.clone())));
                    }));
                }
                menu = menu.separator();
            }
            let path = (!row.path.is_empty()).then_some(row.path.as_ref());
            menu.item(copy_path_item(path))
                .item(file_item(FileAction::OpenLocation, path))
                .item(file_item(FileAction::Properties, path))
        });
        let table = table::list(list, window, cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter_processes()));
        cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                let query = input.read(cx).value().trim().to_lowercase();
                this.table.update(cx, |table, cx| {
                    table
                        .delegate_mut()
                        .set_filter(move |row| row.matches(&query));
                    cx.notify();
                });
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
            period: Period::LastRefresh,
            history: FileHistory::default(),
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
                self.history
                    .record(rows(io, *span, &sample.cpu), io.truncated);
                Status::Ready
            }
            FileActivity::NeedsAdmin => {
                self.history = FileHistory::default();
                Status::NeedsAdmin
            }
            FileActivity::Unavailable => Status::Unavailable,
        };
        self.show_rows(cx);
    }

    fn show_rows(&mut self, cx: &mut Context<Self>) {
        let all = self.history.list(self.period);
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(all, columns());
            cx.notify();
        });
        cx.notify();
    }

    fn set_period(&mut self, period: Period, cx: &mut Context<Self>) {
        self.period = period;
        self.show_rows(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.generation = self.data.read(cx).clear_files();
        self.history = FileHistory::default();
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
        let truncated = match self.status {
            Status::Loading => return frame.child(table::empty(tr::updating())),
            Status::NeedsAdmin => {
                return frame.child(table::empty(tr::file_activity_access()).px_4())
            }
            Status::Unavailable => {
                return frame.child(table::empty(tr::update_failed(tr::file_activity())))
            }
            Status::Ready => match self.period {
                Period::LastRefresh => self.history.last_truncated,
                Period::SinceClear => self.history.truncated,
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
            .child(choice::period(
                self.period,
                cx,
                Self::set_period,
                Self::clear,
            ))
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
    fn since_clear_keeps_quiet_paths_and_totals_only_the_filtered_rows() {
        let mut history = FileHistory::default();
        let row = |path: &str, read, written| Row {
            pid: 7,
            owner: None,
            path: path.into(),
            stats: ordinary(read, written),
            span: Some(Duration::from_secs(2)),
        };
        let mut table = ListTable::<Col>::new((Col::Total, true), None, tr::no_matching_files);
        history.record(vec![row("one", 200, 0), row("two", 0, 30)], true);
        table.set_rows(history.list(Period::LastRefresh), columns());
        assert_eq!(totals(&table)[3].value, format_rate(115.));
        table.set_filter(|r| r.matches("two"));
        history.record(vec![row("one", 300, 70)], false);
        assert!(!history.last_truncated);
        assert!(history.truncated);
        table.set_rows(history.list(Period::SinceClear), columns());
        assert_eq!(totals(&table)[3].value, format_bytes(30));
        table.set_filter(|_| true);
        assert_eq!(totals(&table)[3].value, format_bytes(600));
        let first = table.listed().next().unwrap();
        assert_eq!(Col::Read.text(first), format_bytes(500));
        assert_eq!(Col::Write.text(first), format_bytes(70));
        history.record(Vec::new(), false);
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
        history.record(vec![row(4, paging), row(7, ordinary(512, 0))], false);
        let latest = history.list(Period::LastRefresh);
        assert_eq!(Col::Paging.text(&latest[0]), format_rate(256.));
        assert_eq!(Col::Offset.text(&latest[0]), "8192 B");
        assert!(latest[0].matches("tid:5678"));
        assert!(!latest[0].matches("tid:567"));
        assert!(!latest[1].matches("tid:"));
        assert!(latest[0].matches("pid:4"));
        assert!(!row(44, paging).matches("pid:4"));
        assert!(Col::NonCached.compare(&latest[0], &latest[1]).is_gt());
        history.record(vec![row(4, flush)], false);
        assert_eq!(Col::Paging.text(&history.last[0]), format_rate(0.));
        let mut table = ListTable::<Col>::new((Col::Flushes, true), None, tr::no_matching_files);
        table.set_rows(history.list(Period::SinceClear), columns());
        table.set_filter(|r| r.matches("tid:1234"));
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
            history.record(vec![row], false);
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
        table.set_rows(Arc::new(rows(&io, Duration::from_secs(2), &cpu)), columns());
        let sorted: Vec<_> = table.listed().collect();
        assert_eq!(sorted.len(), 3);
        assert_eq!(sorted[0].file(), "Report.txt");
        assert_eq!(sorted[0].owner.as_ref().unwrap().id.create_time, 3);
        assert!(sorted[0].matches("edit") && sorted[0].matches("writer"));
        assert_eq!(Col::Read.text(sorted[0]), format_rate(90.));
        assert!(sorted[1].owner.is_none());
        assert_eq!(sorted[2].file(), tr::unknown());
        assert_eq!(totals(&table)[3].value, format_rate(153.));
        table.set_filter(|row| row.matches(r"\work"));
        assert_eq!(table.listed().count(), 2);
        assert_eq!(totals(&table)[3].value, format_rate(145.));
        table.set_filter(|row| row.matches("17"));
        assert_eq!(table.listed().count(), 1);
        assert_eq!(totals(&table)[2].value, format_rate(45.));
    }
}
