//! Disk › Open files. Only an explicit refresh replaces a completed snapshot.
mod index;

use index::{Index, Row, Totals};
use std::{cmp::Ordering, sync::Arc, time::Duration};

use gpui::{
    div, prelude::*, px, rgb, App, Context, Div, Entity, PathPromptOptions, Pixels, Task, Window,
};
use gpui_component::{
    button::Button,
    input::{Input, InputEvent, InputState},
    spinner::Spinner,
    table::TableState,
    Icon, Sizable as _,
};
use rwpi_data::{
    collectors::{
        power::{self, ClockTime},
        process_control::FileAction,
    },
    model::{app_cpu::AppsCpu, cpu::format_count, open_files::Snapshot, process_map::ProcessId},
    provider::open_files::Scanner,
};

use super::{
    applications::{copy_path_item, file_item},
    files::{owner_menu, OpenOwner},
};
use crate::{
    assets,
    components::{
        icons,
        table::{self, ListColumn, ListTable},
        widgets::Figure,
    },
    i18n as tr,
    provider::{apps::AppPart, DataProvider},
    theme,
};

impl gpui::EventEmitter<OpenOwner> for OpenFilesView {}

fn application_key(cpu: &AppsCpu, owner: ProcessId) -> Option<&str> {
    let index = cpu.processes.iter().position(|p| {
        p.pid == owner.pid && p.create_time == owner.create_time && p.exit.is_none()
    })?;
    cpu.apps
        .iter()
        .find(|app| app.processes.contains(&index))
        .map(|app| app.key.as_str())
}

fn basename(path: &str) -> &str {
    path.rsplit('\\')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

#[derive(Clone, Default, PartialEq, Eq)]
struct Filter {
    query: String,
    exact: bool,
}

impl Filter {
    fn new(text: &str) -> Self {
        let text = text.trim();
        let quoted = text.strip_prefix('"').and_then(|s| s.strip_suffix('"'));
        let path = quoted.unwrap_or(text).replace('/', r"\").to_lowercase();
        let query = if let Some(unc) = path.strip_prefix(r"\\?\unc\") {
            format!(r"\\{unc}")
        } else if let Some(dos) = path.strip_prefix(r"\\?\") {
            dos.to_owned()
        } else {
            path
        };
        Self {
            query,
            exact: quoted.is_some(),
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Col {
    File,
    Process,
    Pid,
    Handles,
    Mappings,
    Path,
}

const COLUMNS: [Col; 6] = [
    Col::File,
    Col::Process,
    Col::Pid,
    Col::Handles,
    Col::Mappings,
    Col::Path,
];

impl ListColumn for Col {
    type Row = Row;
    type Filter = Filter;

    fn matches(row: &Row, filter: &Filter) -> bool {
        let query = filter.query.as_str();
        if filter.exact {
            return row.path.folded == query;
        }
        if let Some(pid) = query.strip_prefix("pid:") {
            return row.owner.pid == pid.trim();
        }
        query.is_empty()
            || row.path.folded.contains(query)
            || row.owner.folded.contains(query)
            || row.owner.pid.contains(query)
    }

    fn label(self) -> &'static str {
        match self {
            Self::File => tr::file(),
            Self::Process => tr::process(),
            Self::Pid => "PID",
            Self::Handles => tr::handles(),
            Self::Mappings => tr::mappings(),
            Self::Path => tr::path(),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Self::File | Self::Path => assets::FOLDER_ICON,
            Self::Process => assets::PROCESSES_ICON,
            Self::Pid => assets::PID_ICON,
            Self::Handles => assets::HANDLES_ICON,
            Self::Mappings => assets::MEMORY_ICON,
        }
    }

    fn width(self) -> f32 {
        match self {
            Self::File => 225. + icons::FILE_LEADING_WIDTH,
            Self::Process => 155.,
            Self::Pid => 72.,
            Self::Handles => 92.,
            Self::Mappings => 108.,
            Self::Path => 320.,
        }
    }

    fn leading_width(self) -> f32 {
        if self == Self::File {
            icons::FILE_LEADING_WIDTH
        } else {
            0.
        }
    }

    fn right(self) -> bool {
        matches!(self, Self::Pid | Self::Handles | Self::Mappings)
    }

    fn text(self, row: &Row) -> String {
        let count = |n: usize| if n == 0 { "–".into() } else { n.to_string() };
        match self {
            Self::File => basename(&row.path.display).to_owned(),
            Self::Process => row.owner.display.to_string(),
            Self::Pid => row.owner.pid.clone(),
            Self::Path => row.path.display.to_string(),
            Self::Handles => count(row.uses.handles),
            Self::Mappings => count(row.uses.mappings),
        }
    }

    fn compare(self, a: &Row, b: &Row) -> Ordering {
        match self {
            Self::File => a.path.name().cmp(b.path.name()),
            Self::Process => a.owner.folded.cmp(&b.owner.folded),
            Self::Pid => a.owner.id.pid.cmp(&b.owner.id.pid),
            Self::Handles => a.uses.handles.cmp(&b.uses.handles),
            Self::Mappings => a.uses.mappings.cmp(&b.uses.mappings),
            Self::Path => Ordering::Equal,
        }
        .then_with(|| a.path.folded.cmp(&b.path.folded))
        .then_with(|| a.owner.id.cmp(&b.owner.id))
        .then_with(|| a.path.display.cmp(&b.path.display))
    }

    fn cell(self, row: &Row, filter: &Filter) -> (Div, Option<String>) {
        let text = self.text(row);
        let tip = if self == Self::File {
            row.path.display.to_string()
        } else {
            text.clone()
        };
        let query = match self {
            Self::Handles | Self::Mappings => "",
            Self::Pid => filter.query.trim_start_matches("pid:").trim(),
            _ => &filter.query,
        };
        let label = table::highlight::text(text, query);
        let cell = if self == Self::File {
            icons::file_cell(&row.path.display, label)
        } else {
            table::cell_content(label, self.right())
        };
        (cell, Some(tip))
    }
}

fn totals(list: &mut ListTable<Col>, sums: Totals) {
    let count = list.listed().len();
    let all = list.all().len();
    list.set_totals(vec![
        Figure::new(Col::File, tr::total(), format_count(count as u64))
            .of((count != all).then(|| tr::of_all(format_count(all as u64)))),
        Figure::new(
            Col::Handles,
            tr::handles(),
            format_count(sums.handles as u64),
        ),
        Figure::new(
            Col::Mappings,
            tr::mappings(),
            format_count(sums.mappings as u64),
        ),
    ]);
}

#[derive(Clone, Copy)]
enum Notice {
    Cancelled,
    Failed,
}

impl Notice {
    fn message(self) -> String {
        match self {
            Self::Cancelled => tr::cancelled().into(),
            Self::Failed => tr::update_failed(tr::open_files()),
        }
    }
}

pub struct OpenFilesView {
    scanner: Scanner,
    loading: Option<Task<()>>,
    current: Option<Arc<Index>>,
    pending: Option<Arc<Index>>,
    selecting: Option<Task<()>>,
    filter: Filter,
    sums: Totals,
    notice: Option<Notice>,
    updated: Option<ClockTime>,
    input: Entity<InputState>,
    table: Entity<TableState<ListTable<Col>>>,
    picker: table::Picker<Self>,
    width: Pixels,
}

impl OpenFilesView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut list = ListTable::<Col>::new(
            (Col::File, false),
            Some((Col::Path, 200.)),
            tr::no_matching_open_files,
        );
        list.set_rows(Arc::default(), COLUMNS.to_vec());
        let view = cx.weak_entity();
        list.on_sort_request(move |cx| {
            let view = view.clone();
            cx.defer(move |cx| {
                let _ = view.update(cx, |this, cx| this.select(false, cx));
            });
        });
        let view = cx.weak_entity();
        list.row_menu(move |mut menu, row, cx| {
            let owner = row.owner.id;
            let apps = DataProvider::global(cx).apps.read(cx);
            if let Some(key) = apps
                .cpu()
                .and_then(|cpu| application_key(&cpu.value, owner))
            {
                menu = owner_menu(menu, &view, key, owner);
            }
            let path = Some(row.path.display.as_ref());
            menu.item(copy_path_item(path))
                .item(file_item(FileAction::OpenLocation, path))
        });
        let table = table::list(list, window, cx);
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter_processes()));
        cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                this.filter(&input.read(cx).value(), cx);
            }
        })
        .detach();
        Self {
            scanner: Scanner::default(),
            loading: None,
            current: None,
            pending: None,
            selecting: None,
            filter: Filter::default(),
            sums: Totals::default(),
            notice: None,
            updated: None,
            input,
            table,
            picker: table::Picker::new(window, cx, |view| &mut view.picker),
            width: px(0.),
        }
    }

    pub fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(tr::filter_processes(), window, cx)
        });
        self.picker.language_changed(window, cx);
        self.table.update(cx, |table, cx| {
            totals(table.delegate_mut(), self.sums);
            table.refresh(cx);
        });
        cx.notify();
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if !active {
            self.cancel_refresh(cx);
            self.notice = None;
        } else if self.current.is_none() && !self.refreshing() && self.notice.is_none() {
            self.refresh(cx);
        }
    }

    fn refreshing(&self) -> bool {
        self.loading.is_some() || self.pending.is_some()
    }

    fn cancel_refresh(&mut self, cx: &mut Context<Self>) {
        self.loading = None;
        if let Some(pending) = self.pending.take() {
            self.selecting = None;
            cx.background_spawn(async move { drop(pending) }).detach();
            self.select(false, cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        // Include apps launched since the last visit without a periodic demand.
        DataProvider::global(cx).apps.read(cx).request(AppPart::Cpu);
        let request = self.scanner.request();
        self.loading = Some(cx.spawn(async move |this, cx| {
            let result = match request.await {
                Ok(snapshot) => {
                    let alive = Arc::new(());
                    let task = Arc::downgrade(&alive);
                    let prepared = cx
                        .background_spawn(async move {
                            Index::prepare(snapshot, || task.strong_count() == 0)
                        })
                        .await;
                    drop(alive);
                    let Some(index) = prepared else { return };
                    Ok(index)
                }
                Err(error) => Err(error),
            };
            let _ = this.update(cx, |view, cx| {
                view.loading = None;
                match result {
                    Ok(index) => {
                        view.pending = Some(Arc::new(index));
                        view.select(false, cx);
                    }
                    Err(error) => {
                        tracing::warn!("open files: {error:#}");
                        view.notice = Some(Notice::Failed);
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn refresh_button(&self, cx: &mut Context<Self>) -> Div {
        let busy = self.refreshing();
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(theme::text_muted()))
            .child(
                div()
                    .px_2()
                    .py_0p5()
                    .rounded_md()
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .child(tr::manual_only()),
            )
            .when_some(
                self.updated.filter(|_| !busy || self.width >= px(780.)),
                |d, time| {
                    d.child(if self.width < px(720.) {
                        time.to_string()
                    } else {
                        tr::updated_at(time)
                    })
                },
            )
            .when(busy && self.updated.is_some(), |d| {
                d.child(Spinner::new().small())
                    .when(self.width >= px(680.), |d| d.child(tr::refreshing()))
            })
            .child(if busy {
                Button::new("open-files-cancel")
                    .small()
                    .outline()
                    .label(tr::cancel())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.cancel_refresh(cx);
                        view.notice = Some(Notice::Cancelled);
                        cx.notify();
                    }))
            } else {
                Button::new("open-files-refresh")
                    .small()
                    .outline()
                    .icon(Icon::empty().path(assets::REFRESH_ICON))
                    .tooltip(tr::refresh_now())
                    .on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
            })
    }

    fn filter(&mut self, text: &str, cx: &mut Context<Self>) {
        let filter = Filter::new(text);
        if filter != self.filter {
            let debounce = !filter.exact && !filter.query.is_empty();
            self.filter = filter;
            self.select(debounce, cx);
        }
    }

    fn select(&mut self, debounce: bool, cx: &mut Context<Self>) {
        let Some(index) = self.pending.as_ref().or(self.current.as_ref()).cloned() else {
            return;
        };
        let sort = self.table.read(cx).delegate().sort();
        let filter = self.filter.clone();
        // Replacing the foreground task cancels the timer and drops its
        // token. A late result can never replace a newer selection.
        self.selecting = Some(cx.spawn(async move |this, cx| {
            if debounce {
                cx.background_executor()
                    .timer(Duration::from_millis(150))
                    .await;
            }
            let alive = Arc::new(());
            let task = Arc::downgrade(&alive);
            let selection = cx
                .background_spawn(async move {
                    index.select(sort, &filter, || task.strong_count() == 0)
                })
                .await;
            drop(alive);
            let Some(selection) = selection else { return };
            let _ = this.update(cx, |view, cx| {
                view.selecting = None;
                let mut previous = None;
                if let Some(index) = view.pending.take() {
                    previous = view.current.replace(index);
                    view.updated = Some(power::local_time());
                }
                let Some(current) = &view.current else { return };
                view.sums = selection.totals;
                view.table.update(cx, |table, cx| {
                    let list = table.delegate_mut();
                    list.set_prepared(current.rows.clone(), selection.indices, view.filter.clone());
                    totals(list, view.sums);
                    table.refresh(cx);
                    table.scroll_to_row(0, cx);
                });
                // Dropping the final reference can free millions of strings.
                if let Some(old) = previous {
                    cx.background_spawn(async move { drop(old) }).detach();
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn choose_file(&self, window: &mut Window, cx: &mut Context<Self>) {
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        });
        cx.spawn_in(window, async move |this, cx| {
            let path = match choice.await {
                Ok(Ok(Some(mut paths))) => paths.pop(),
                Ok(Err(error)) => {
                    tracing::warn!("choosing file: {error:#}");
                    None
                }
                _ => None,
            };
            if let Some(path) = path {
                let _ = cx.update(|window, cx| {
                    let _ = this.update(cx, |view, cx| {
                        let text = format!("\"{}\"", path.display());
                        view.filter(&text, cx);
                        view.input
                            .update(cx, |input, cx| input.set_value(text, window, cx));
                    });
                });
            }
        })
        .detach();
    }

    fn show_column(&mut self, col: Col, visible: bool, cx: &mut Context<Self>) {
        let changed_sort = self.table.update(cx, |table, cx| {
            let before = table.delegate().sort();
            if table.delegate_mut().show_column(col, visible) {
                table.refresh(cx);
            }
            before != table.delegate().sort()
        });
        if changed_sort {
            self.select(false, cx);
        }
        cx.notify();
    }
}

impl super::MinSize for OpenFilesView {
    fn min_size(&self, _: &App) -> gpui::Size<Pixels> {
        gpui::size(px(560.), px(320.))
    }
}

impl Render for OpenFilesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let controls = div()
            .flex_none()
            .px_4()
            .py_3()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .child(
                div().flex_1().min_w(px(144.)).max_w(px(460.)).child(
                    Input::new(&self.input).small().cleanable(true).prefix(
                        Icon::empty()
                            .path(assets::SEARCH_ICON)
                            .text_color(rgb(theme::text_muted())),
                    ),
                ),
            )
            .child(
                Button::new("choose-open-file")
                    .small()
                    .outline()
                    .icon(Icon::empty().path(assets::FOLDER_ICON))
                    .label(tr::choose_file())
                    .on_click(cx.listener(|view, _, window, cx| view.choose_file(window, cx))),
            )
            .when(self.selecting.is_some() && !self.refreshing(), |d| {
                d.child(Spinner::new().small())
            })
            .child(div().flex_1())
            .child(self.picker.button(self.width < px(720.), cx));
        let mut body = div()
            .flex_1()
            .min_h(px(0.))
            .min_w(px(0.))
            .relative()
            .child(table::measure(cx.weak_entity(), |view: &mut Self| {
                &mut view.width
            }));
        if self.updated.is_some() {
            self.table.update(cx, |table, cx| {
                if table.delegate_mut().set_width(self.width) {
                    table.refresh(cx);
                }
            });
            body = body.child(table::table(&self.table).header_row_height(table::TOTALS_HEIGHT));
        } else if let Some(notice) = self.notice {
            body = body.child(table::empty(notice.message()));
        } else {
            body = body.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_sm()
                    .text_color(rgb(theme::text_muted()))
                    .child(Spinner::new())
                    .child(tr::refreshing()),
            );
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(controls)
            .child(table::body(
                body,
                self.picker.panel(&self.table, None, Self::show_column, cx),
            ))
            .when_some(self.current.as_ref(), |d, current| {
                d.child(
                    div()
                        .flex_none()
                        .px_4()
                        .py_2()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .text_xs()
                        .border_t_1()
                        .border_color(rgb(theme::border()))
                        .text_color(rgb(theme::text_muted()))
                        .when_some(self.notice, |d, notice| d.child(notice.message()))
                        .when(current.unreadable > 0, |d| {
                            d.child(
                                div()
                                    .text_color(rgb(theme::warning()))
                                    .child(tr::open_files_partial(current.unreadable)),
                            )
                        })
                        .when(current.truncated, |d| {
                            d.child(
                                div()
                                    .text_color(rgb(theme::warning()))
                                    .child(tr::file_activity_truncated()),
                            )
                        })
                        .child(tr::open_files_note()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::{
        app_cpu::{AppCpu, ExitInfo, ProcessCpu},
        open_files::{OpenFile, Uses},
    };

    #[test]
    fn navigation_requires_the_live_owner_even_when_a_pid_is_reused() {
        let owner = ProcessId {
            pid: 42,
            create_time: 11,
        };
        let mut cpu = AppsCpu {
            processes: vec![
                ProcessCpu {
                    pid: 42,
                    create_time: 10,
                    exit: Some(ExitInfo::default()),
                    ..Default::default()
                },
                ProcessCpu {
                    pid: 42,
                    create_time: 11,
                    ..Default::default()
                },
            ],
            apps: vec![
                AppCpu {
                    key: "previous".into(),
                    processes: vec![0],
                    ..Default::default()
                },
                AppCpu {
                    key: "current".into(),
                    processes: vec![1],
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        assert_eq!(application_key(&cpu, owner), Some("current"));
        assert_eq!(
            application_key(
                &cpu,
                ProcessId {
                    create_time: 10,
                    ..owner
                }
            ),
            None
        );
        cpu.processes[1].create_time += 1;
        assert_eq!(application_key(&cpu, owner), None);
    }

    fn file(path: &str, pid: u32) -> OpenFile {
        OpenFile {
            owner: ProcessId {
                pid,
                create_time: 1,
            },
            process: "Editor.exe".into(),
            path: path.into(),
            uses: Uses {
                handles: 1,
                mappings: 2,
            },
        }
    }

    fn index(rows: Vec<OpenFile>) -> Index {
        Index::prepare(
            Snapshot {
                rows,
                ..Snapshot::default()
            },
            || false,
        )
        .unwrap()
    }

    #[test]
    fn picked_paths_are_exact_and_typed_queries_filter_the_snapshot() {
        let index = index(vec![file(r"C:\Test\Résumé.txt", 142)]);
        let row = &index.rows[0];
        for query in [
            "résumé",
            "Editor",
            "142",
            "pid: 142",
            r#""c:/test/RÉSUMÉ.txt""#,
            r#""\\?\C:\Test\Résumé.txt""#,
        ] {
            assert!(Col::matches(row, &Filter::new(query)), "{query}");
        }
        for query in ["pid:14", r#""Résumé.txt""#, r#""c:\test\résumé""#] {
            assert!(!Col::matches(row, &Filter::new(query)), "{query}");
        }
    }

    #[test]
    fn shares_paths_and_owners_without_combining_different_instances() {
        let mut restarted = file("other.txt", 7);
        restarted.owner.create_time += 1;
        let data = index(vec![
            file("a.txt", 7),
            file("b.txt", 7),
            file("a.txt", 8),
            restarted,
        ]);
        assert!(Arc::ptr_eq(&data.rows[0].owner, &data.rows[1].owner));
        assert!(Arc::ptr_eq(&data.rows[0].path, &data.rows[2].path));
        assert!(!Arc::ptr_eq(&data.rows[0].owner, &data.rows[3].owner));
    }

    #[test]
    fn filtering_preserves_each_column_order_and_skips_cancelled_work() {
        let mut files = vec![
            file(r"D:\b\a.txt", 7),
            file(r"C:\a\x.log", 8),
            file(r"C:\b\Z.txt", 3),
        ];
        files[1].uses.handles = 9;
        files[2].uses.mappings = 5;
        let data = index(files);
        for col in COLUMNS {
            let select = |desc, text| {
                data.select((col, desc), &Filter::new(text), || false)
                    .unwrap()
            };
            let all = select(false, "");
            assert_eq!(
                all.totals,
                Totals {
                    handles: 11,
                    mappings: 9
                }
            );
            let filtered = select(true, ".txt");
            let expected: Vec<_> = all
                .indices
                .iter()
                .rev()
                .copied()
                .filter(|&i| i != 1)
                .collect();
            assert_eq!(filtered.indices, expected);
            assert_eq!(
                filtered.totals,
                Totals {
                    handles: 2,
                    mappings: 7
                }
            );
            assert_eq!(select(false, "").indices, all.indices);
        }
        assert!(data
            .select((Col::File, false), &Filter::new("a"), || true)
            .is_none());
        let snapshot = Snapshot {
            rows: vec![file("x", 1)],
            ..Snapshot::default()
        };
        assert!(Index::prepare(snapshot, || true).is_none());
    }

    #[test]
    #[ignore = "stress test with one million in-memory open files"]
    fn million_open_files() {
        use std::time::Instant;
        let mut random = 0x134803925432145u64;
        let files = (0..1_000_000)
            .map(|i| {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let pid = 1000 + i / 1000;
                let path = if i % 4 == 0 {
                    format!(r"C:\Users\Example\AppData\Local\Program-{pid}\Cache\item-{i:08}.dat")
                } else {
                    format!(
                        r"C:\Windows\System32\library-{:05}.dll",
                        (random >> 32) % 30000
                    )
                };
                file(&path, pid)
            })
            .collect();
        let started = Instant::now();
        let data = index(files);
        eprintln!("Prepare {:?}", started.elapsed());
        for (query, expected) in [
            ("", 1_000_000),
            ("dll", 750_000),
            ("item-000002", 25),
            ("pid:1005", 1_000),
            ("", 1_000_000),
        ] {
            let started = Instant::now();
            let result = data
                .select((Col::File, false), &Filter::new(query), || false)
                .unwrap();
            eprintln!("{query:?} {:?}", started.elapsed());
            assert_eq!(result.indices.len(), expected);
            assert_eq!(result.totals.mappings, 2 * expected);
        }
    }

    #[test]
    fn replacing_rows_preserves_filter_and_sort() {
        let mut list = ListTable::<Col>::new((Col::Pid, false), None, tr::no_matching_open_files);
        list.set_rows(Arc::default(), COLUMNS.to_vec());
        list.on_sort_request(|_| {});
        for pid in [42, 24] {
            let index = index(vec![file("abc", pid), file("xyz", 4), file("abc", 8)]);
            let filter = Filter::new("abc");
            let selected = index.select(list.sort(), &filter, || false).unwrap();
            assert_eq!(
                selected.totals,
                Totals {
                    handles: 2,
                    mappings: 4
                }
            );
            list.set_prepared(index.rows, selected.indices, filter);
            assert_eq!(
                list.listed().map(|r| r.owner.id.pid).collect::<Vec<_>>(),
                [8, pid]
            );
        }
    }
}
