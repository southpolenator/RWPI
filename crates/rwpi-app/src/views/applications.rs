//! Per-application memory: private memory plus a share of shared pages, broken
//! down by how pages are shared or by what they contain.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::{
    div, prelude::*, px, relative, rgb, rgba, svg, uniform_list, AnyElement, Context, Div,
    ElementId, EventEmitter, FontWeight, HighlightStyle, InteractiveText, SharedString, Stateful,
    StyledText, Task, UnderlineStyle, Window,
};
use rwpi_collectors::elevation;
use rwpi_collectors::power::{self, ClockTime, PowerSource};
use rwpi_collectors::working_set::{ScanDetail, WorkingSetCollector};
use rwpi_core::apps::{service_name, AppKind};
use rwpi_core::attribution::{
    attribute, AppAttribution, Attribution, MemoryUse, Noticeable, PageKind, ProcessAttribution,
    SharedMode,
};
use rwpi_core::memory::format_bytes;
use rwpi_core::roles::MAIN_ROLE;

use crate::{
    assets::{
        CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON, KIND_APP_ICON, KIND_KERNEL_ICON, KIND_SERVICE_ICON,
        KIND_WINDOWS_ICON, REFRESH_ICON,
    },
    components::{
        scrollbar::{scroll_table, scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, segment, segmented, swatch},
    },
    sampler::{self, SamplerControl, Schedule},
    settings::Settings,
    theme,
};

/// How often the power source is checked, to switch to manual refresh on battery.
const POWER_CHECK: Duration = Duration::from_secs(30);
const DETAIL_PROCESSES: usize = 12;
const DETAIL_MODULES: usize = 10;

// Cell widths include the cell padding.
const COL_PROCESSES: f32 = 56.;
const COL_BYTES: f32 = 88.;
const COL_SHARED: f32 = 104.;
const COL_COMMIT: f32 = 116.;
const COL_BAR: f32 = 120.;
/// The name column takes the width the others leave, down to this; a narrower
/// table scrolls horizontally.
const NAME_MIN: f32 = 220.;
/// Narrowest the table gets before it scrolls horizontally.
const TABLE_MIN: f32 =
    NAME_MIN + COL_PROCESSES + 3. * COL_BYTES + COL_SHARED + COL_COMMIT + COL_BAR;
/// Expander in front of an application's name; process rows are indented by it.
const EXPANDER: f32 = 16.;
/// Kind icon tile in front of an application's name.
const KIND_ICON: f32 = 22.;
/// Height of every table row; a `uniform_list` needs rows of one height.
const ROW_HEIGHT: f32 = 32.;

const FREED_TOOLTIP: &str = "Freed if closed: memory released when every process of the \
                             application exits (private pages and pages no other \
                             application uses). * marks values that could be noticeably \
                             off because the sharers of some shared memory are inferred \
                             (thresholds in Settings). For a process: memory released \
                             if only it exits.";

const SHARED_WITH_OTHERS: &str = "Shared with other apps";
const SHARED_WITHIN_APP: &str = "Shared within the app";

/// Explains the "*" mark on uncertain values.
const UNCERTAIN_NOTE: &str = "* Could be noticeably off (thresholds in Settings): it \
                              includes shared memory (sections without a file) whose \
                              sharers Windows does not name; they are inferred by matching \
                              views of the same size (and contents, see Settings) in \
                              other processes.";

/// Text of the link in the access notice that restarts the app elevated.
const RESTART_LINK: &str = "Restart as administrator";

/// Emitted when the user asks to restart elevated; `RootView` owns the restart.
pub struct RestartElevated;

impl EventEmitter<RestartElevated> for ApplicationsView {}

/// What the usage bars show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Breakdown {
    /// Shared with other apps, shared within the app, private.
    Sharing,
    /// Code, DLL/EXE data, mapped files, JIT code, private data.
    Content,
}

/// Sortable columns of the applications table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Column {
    Name,
    Processes,
    Freed,
    Private,
    Shared,
    Total,
    Commit,
}

/// Order of the applications table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sort {
    column: Column,
    descending: bool,
}

impl Sort {
    /// The order after clicking `column`'s header: the sorted column reverses,
    /// another one starts in its natural order (names A–Z, amounts largest first).
    fn clicked(self, column: Column) -> Sort {
        Sort {
            column,
            descending: if column == self.column {
                !self.descending
            } else {
                column != Column::Name
            },
        }
    }
}

/// Sorts `items`, each standing for the application `app(item)`, by `sort`; ties
/// are ordered by name, so rows keep their places across rescans.
fn sort_apps<'a, T>(
    items: &mut [T],
    app: impl Fn(&T) -> &'a AppAttribution,
    sort: Sort,
    mode: SharedMode,
) {
    let name_order = |a: &AppAttribution, b: &AppAttribution| {
        let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
        lower(&a.name)
            .cmp(&lower(&b.name))
            .then_with(|| a.key.cmp(&b.key))
    };
    items.sort_by(|a, b| {
        let (a, b) = (app(a), app(b));
        let order = match sort.column {
            Column::Name => name_order(a, b),
            Column::Processes => a.processes.len().cmp(&b.processes.len()),
            Column::Freed => a.freed_if_closed().cmp(&b.freed_if_closed()),
            Column::Private => a.usage.private_total().cmp(&b.usage.private_total()),
            Column::Shared => a.usage.shared_total(mode).cmp(&b.usage.shared_total(mode)),
            Column::Total => a.total(mode).cmp(&b.total(mode)),
            Column::Commit => a.private_commit.cmp(&b.private_commit),
        };
        let order = if sort.descending {
            order.reverse()
        } else {
            order
        };
        order.then_with(|| name_order(a, b))
    });
}

/// Sorts the processes of an expanded application by `sort`, like the
/// applications; the name column sorts by role, then by name. The process count
/// says nothing about one process, so that column sorts by total. Ties are
/// ordered by PID. Each item stands for the process `process(item)`.
fn sort_processes<'a, T>(
    items: &mut [T],
    process: impl Fn(&T) -> &'a ProcessAttribution,
    sort: Sort,
    mode: SharedMode,
) {
    let name_order = |a: &ProcessAttribution, b: &ProcessAttribution| {
        // The main process first, processes without a role last.
        let role_rank = |p: &ProcessAttribution| match p.role.as_deref() {
            Some(MAIN_ROLE) => 0,
            Some(_) => 1,
            None => 2,
        };
        role_rank(a)
            .cmp(&role_rank(b))
            .then_with(|| a.role.cmp(&b.role))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    };
    items.sort_by(|a, b| {
        let (a, b) = (process(a), process(b));
        let order = match sort.column {
            Column::Name => name_order(a, b),
            Column::Freed => a.freed_if_ended().cmp(&b.freed_if_ended()),
            Column::Private => a.usage.private_total().cmp(&b.usage.private_total()),
            Column::Shared => a.usage.shared_total(mode).cmp(&b.usage.shared_total(mode)),
            Column::Processes | Column::Total => a.usage.total(mode).cmp(&b.usage.total(mode)),
            Column::Commit => a.private_commit.cmp(&b.private_commit),
        };
        let order = if sort.descending {
            order.reverse()
        } else {
            order
        };
        order.then_with(|| a.pid.cmp(&b.pid))
    });
}

/// What the scanner thread takes from the settings before each scan.
#[derive(Debug, Clone, Copy)]
struct ScannerSettings {
    recheck: Option<Duration>,
    detail: ScanDetail,
}

impl ScannerSettings {
    fn of(settings: &Settings) -> Self {
        Self {
            recheck: settings.recheck.every(),
            detail: settings.scan_detail(),
        }
    }
}

/// One row of the applications table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TableRow {
    /// Index into [`Attribution::apps`].
    App(usize),
    /// A process of an expanded application: indices into [`Attribution::apps`]
    /// and [`Attribution::processes`].
    Process { app: usize, process: usize },
}

/// The table in display order: the applications of kind `filter` (all when
/// `None`) sorted by `sort`, each followed by its processes when its key is in
/// `expanded` and it has more than one.
fn table_rows(
    a: &Attribution,
    filter: Option<AppKind>,
    sort: Sort,
    mode: SharedMode,
    expanded: &HashSet<String>,
) -> Vec<TableRow> {
    let mut apps: Vec<usize> = (0..a.apps.len())
        .filter(|&i| filter.is_none_or(|kind| a.apps[i].kind == kind))
        .collect();
    sort_apps(&mut apps, |&i| &a.apps[i], sort, mode);
    let mut rows = Vec::with_capacity(apps.len());
    for i in apps {
        let app = &a.apps[i];
        rows.push(TableRow::App(i));
        if app.processes.len() > 1 && expanded.contains(&app.key) {
            let mut processes = app.processes.clone();
            sort_processes(&mut processes, |&p| &a.processes[p], sort, mode);
            rows.extend(
                processes
                    .into_iter()
                    .map(|process| TableRow::Process { app: i, process }),
            );
        }
    }
    rows
}

pub struct ApplicationsView {
    latest: Option<Attribution>,
    /// Selected application, by key, so the selection survives rescans.
    selected: Option<String>,
    /// Applications whose processes are listed under them, by key.
    expanded: HashSet<String>,
    /// Only applications of this kind are listed; `None` lists all.
    filter: Option<AppKind>,
    mode: SharedMode,
    breakdown: Breakdown,
    sort: Sort,
    /// Scans run only while the view is shown, on the schedule from the settings.
    control: SamplerControl,
    /// Read by the scanner before each scan.
    scanner_settings: Arc<Mutex<ScannerSettings>>,
    power: PowerSource,
    /// A refresh was asked for and its result has not arrived yet.
    refreshing: bool,
    /// Wall-clock time the shown data arrived.
    updated_at: Option<ClockTime>,
    table_scroll: ScrollState,
    /// Horizontal scroll of the table, when the window is too narrow for it.
    table_scroll_x: ScrollState,
    detail_scroll: ScrollState,
    /// Running as administrator; changes what the "could not be read" notice says.
    elevated: bool,
    _poll: Task<()>,
    _power_watch: Task<()>,
}

impl ApplicationsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<Settings>();
        let power = power::power_source();
        let scanner_settings = Arc::new(Mutex::new(ScannerSettings::of(settings)));
        let shared_settings = scanner_settings.clone();
        let (rx, control) = sampler::spawn(
            "working-set-scanner",
            settings.applications_schedule(power),
            false,
            WorkingSetCollector::new,
            move |collector| {
                let s = *shared_settings
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                collector.set_recheck_interval(s.recheck);
                collector.set_detail(s.detail);
                collector.scan().map(|scan| attribute(&scan))
            },
        );
        // Refresh settings change the schedule; the "*" thresholds the rendering.
        cx.observe_global::<Settings>(|view, cx| {
            view.apply_settings(cx);
            cx.notify();
        })
        .detach();
        let poll = sampler::forward_latest(cx, rx, |view: &mut Self, attribution| {
            view.latest = Some(attribution);
            view.refreshing = false;
            view.updated_at = Some(power::local_time());
        });
        // Cheap (one system call); a change of power source can change the schedule.
        let power_watch = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POWER_CHECK).await;
            let power = power::power_source();
            let updated = this.update(cx, |view, cx| {
                if view.power != power {
                    view.power = power;
                    view.apply_settings(cx);
                    cx.notify();
                }
            });
            if updated.is_err() {
                return;
            }
        });
        Self {
            latest: None,
            selected: None,
            expanded: HashSet::new(),
            filter: None,
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
            // What closing an application would give back is what the user acts on.
            sort: Sort {
                column: Column::Freed,
                descending: true,
            },
            control,
            scanner_settings,
            power,
            refreshing: false,
            updated_at: None,
            table_scroll: ScrollState::default(),
            table_scroll_x: ScrollState::default(),
            detail_scroll: ScrollState::default(),
            elevated: elevation::is_elevated(),
            _poll: poll,
            _power_watch: power_watch,
        }
    }

    /// Applies the refresh settings for the current power source.
    fn apply_settings(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>();
        self.control
            .set_schedule(settings.applications_schedule(self.power));
        *self
            .scanner_settings
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = ScannerSettings::of(settings);
    }

    /// Scans now, whatever the schedule.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refreshing = true;
        self.control.refresh();
        cx.notify();
    }

    /// Explains unreadable processes and what would make them readable; when not
    /// elevated, offers the elevated restart as a link.
    fn access_notice(&self, a: &Attribution, cx: &mut Context<Self>) -> Div {
        let unreadable = format!(
            "{} of {} processes could not be read",
            a.inaccessible_processes,
            a.processes.len()
        );
        let effect = "only their private memory is known, so shared and total figures \
                      marked \"≥\" are lower bounds (\"–\": unknown).";
        if self.elevated {
            return notice(format!("{unreadable} (protected processes); {effect}"));
        }
        let text = format!(
            "{unreadable} (other users' processes, services, protected processes); \
             {effect} Windows also hides from non-administrators how many processes \
             share memory without a file, so those sharers and fair shares are \
             estimated (*). "
        );
        let link_start = text.len();
        let text =
            format!("{text}{RESTART_LINK} to read most processes and get exact share counts.");
        let link = link_start..link_start + RESTART_LINK.len();
        let accent = rgb(theme::ACCENT).into();
        let styled = StyledText::new(text).with_highlights([(
            link.clone(),
            HighlightStyle {
                color: Some(accent),
                underline: Some(UnderlineStyle {
                    thickness: px(1.),
                    color: Some(accent),
                    wavy: false,
                }),
                ..Default::default()
            },
        )]);
        let view = cx.entity().downgrade();
        notice(InteractiveText::new("restart-elevated", styled).on_click(
            vec![link],
            move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(RestartElevated));
            },
        ))
    }

    /// A refresh button, when the shown data is from and when the next refresh is.
    fn refresh_row(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>();
        let schedule = match settings.applications_schedule(self.power) {
            Schedule::Every(interval) if interval.as_secs() >= 60 => {
                format!("refreshes every {} min", interval.as_secs() / 60)
            }
            Schedule::Every(interval) => format!("refreshes every {} s", interval.as_secs()),
            Schedule::Manual if self.power == PowerSource::Battery => {
                "on battery: refreshes only when asked (Settings)".into()
            }
            Schedule::Manual => "refreshes only when asked (Settings)".into(),
        };
        let updated = self
            .updated_at
            .map_or_else(String::new, |t| format!("Updated {t} · "));
        let tooltip = if self.refreshing {
            "Refreshing…"
        } else {
            "Refresh now"
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                div()
                    .id("refresh")
                    .flex_none()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_md()
                    .tooltip(tooltip::text(tooltip))
                    .map(|d| {
                        if self.refreshing {
                            d.opacity(0.5)
                        } else {
                            d.cursor_pointer()
                                .hover(|s| s.bg(rgb(theme::CHROME)))
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                        }
                    })
                    .child(
                        svg()
                            .path(REFRESH_ICON)
                            .size(px(16.))
                            .text_color(rgb(theme::TEXT)),
                    ),
            )
            .child(muted(format!("{updated}{schedule}")))
    }

    /// Starts or pauses scanning; scanning only runs while the view is visible.
    pub fn set_active(&self, active: bool) {
        self.control.set_active(active);
    }

    fn controls(&self, cx: &mut Context<Self>) -> Div {
        let mode = |mode: SharedMode, label: &'static str| {
            segment(("mode", mode as usize), label, self.mode == mode).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.mode = mode;
                    cx.notify();
                },
            ))
        };
        let breakdown = |breakdown: Breakdown, label: &'static str| {
            segment(
                ("breakdown", breakdown as usize),
                label,
                self.breakdown == breakdown,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.breakdown = breakdown;
                cx.notify();
            }))
        };
        let filter = |kind: Option<AppKind>, label: &'static str| {
            segment(
                ("filter", kind.map_or(0, |k| k as usize + 1)),
                label,
                self.filter == kind,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.filter = kind;
                cx.notify();
            }))
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x_6()
            .gap_y_2()
            .child(labeled_toggle(
                "Show",
                [
                    filter(None, "All"),
                    filter(Some(AppKind::Application), "Apps"),
                    filter(Some(AppKind::Service), "Services"),
                    filter(Some(AppKind::Windows), "Windows"),
                    filter(Some(AppKind::Kernel), "Kernel"),
                ],
            ))
            .child(labeled_toggle(
                "Shared pages",
                [
                    mode(SharedMode::Fair, "Split fairly"),
                    mode(SharedMode::Full, "Charge fully"),
                ],
            ))
            .child(labeled_toggle(
                "Bars",
                [
                    breakdown(Breakdown::Sharing, "By sharing"),
                    breakdown(Breakdown::Content, "By content"),
                ],
            ))
    }

    /// Applications passing the kind filter, in `a.apps` order.
    fn visible_apps<'a>(&self, a: &'a Attribution) -> impl Iterator<Item = &'a AppAttribution> {
        let filter = self.filter;
        a.apps
            .iter()
            .filter(move |app| filter.is_none_or(|kind| app.kind == kind))
    }

    /// One application row; `row` is its index in the table.
    fn app_row(
        &self,
        row: usize,
        app: &AppAttribution,
        selected: &str,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let mode = self.mode;
        let marks = cx.global::<Settings>().uncertainty_marks;
        let unknown_shared = app.inaccessible_processes == app.processes.len();
        let limited = app.inaccessible_processes > 0;
        let key = app.key.clone();
        let is_selected = app.key == selected;
        // A single process is already the whole row; the detail panel names it.
        let expandable = app.processes.len() > 1;
        let expanded = expandable && self.expanded.contains(&app.key);
        let expander = div()
            .id(("expand", row))
            .flex_none()
            .size(px(EXPANDER))
            .flex()
            .items_center()
            .justify_center()
            .when(expandable, |d| {
                let key = app.key.clone();
                d.rounded_sm()
                    .hover(|s| s.bg(rgb(theme::BORDER)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.expanded.remove(&key) {
                            this.expanded.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(if expanded {
                                CHEVRON_DOWN_ICON
                            } else {
                                CHEVRON_RIGHT_ICON
                            })
                            .size(px(12.))
                            .text_color(rgb(theme::TEXT_MUTED)),
                    )
            });
        table_row(row)
            .cursor_pointer()
            .map(|d| {
                if is_selected {
                    d.bg(rgb(theme::SELECTED))
                } else {
                    d.hover(|s| s.bg(rgb(theme::CHROME)))
                }
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                this.selected = Some(key.clone());
                cx.notify();
            }))
            .child(
                name_cell()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(expander)
                    .child(kind_icon(("app-kind", row), app.kind))
                    .child(div().min_w(px(0.)).truncate().child(app.name.clone())),
            )
            .child(cell(COL_PROCESSES, app.processes.len().to_string()))
            .child(
                cell(
                    COL_BYTES,
                    uncertain(
                        at_least(app.freed_if_closed(), limited),
                        freed_uncertain(marks, app),
                    ),
                )
                .font_weight(FontWeight::SEMIBOLD),
            )
            .child(bytes_cell(app.usage.private_total()))
            .child(cell(
                COL_SHARED,
                if unknown_shared {
                    "–".to_string()
                } else {
                    uncertain(
                        at_least(app.usage.shared_total(mode), limited),
                        fair_uncertain(marks, &app.usage, mode, app.usage.shared_total(mode)),
                    )
                },
            ))
            .child(cell(
                COL_BYTES,
                uncertain(
                    at_least(app.total(mode), limited),
                    fair_uncertain(marks, &app.usage, mode, app.total(mode)),
                ),
            ))
            .child(cell(COL_COMMIT, format_bytes(app.private_commit)))
            .child(
                div()
                    .w(px(COL_BAR))
                    .flex_none()
                    .px_2()
                    .child(composition_bar(
                        &segments(&app.usage, mode, self.breakdown),
                        px(8.),
                    )),
            )
    }

    fn app_table(&self, a: &Attribution, selected: &str, cx: &mut Context<Self>) -> Div {
        let mode = self.mode;
        let rows = table_rows(a, self.filter, self.sort, mode, &self.expanded);
        let selected = selected.to_string();
        // Only the rows in view are built and laid out; the table is redrawn on
        // every hover change, so building all of them costs CPU time.
        let list = uniform_list(
            "app-table",
            rows.len(),
            cx.processor(move |this, range: Range<usize>, _window, cx| {
                let Some(a) = this.latest.as_ref() else {
                    return Vec::new();
                };
                range
                    .filter_map(|i| {
                        Some(match *rows.get(i)? {
                            TableRow::App(app) => this
                                .app_row(i, a.apps.get(app)?, &selected, cx)
                                .into_any_element(),
                            TableRow::Process { app, process } => process_row(
                                i,
                                a.processes.get(process)?,
                                &a.apps.get(app)?.image,
                                mode,
                                this.breakdown,
                            )
                            .into_any_element(),
                        })
                    })
                    .collect::<Vec<AnyElement>>()
            }),
        );

        let header_cell = |column: Column, label: &'static str| {
            let sorted = (self.sort.column == column).then_some(self.sort.descending);
            let arrow = match sorted {
                Some(true) => " ▾",
                Some(false) => " ▴",
                None => "",
            };
            let base = match column {
                Column::Name => name_cell(),
                Column::Processes => numeric_cell(COL_PROCESSES),
                Column::Shared => numeric_cell(COL_SHARED),
                Column::Commit => numeric_cell(COL_COMMIT),
                Column::Freed | Column::Private | Column::Total => numeric_cell(COL_BYTES),
            };
            base.id(("sort", column as usize))
                .py_1()
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(theme::TEXT)))
                .when(sorted.is_some(), |d| d.text_color(rgb(theme::TEXT)))
                .when(column == Column::Freed, |d| {
                    d.tooltip(tooltip::text(FREED_TOOLTIP))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.sort = this.sort.clicked(column);
                    cx.notify();
                }))
                .child(format!("{label}{arrow}"))
        };
        let header = div()
            .flex()
            .text_xs()
            .text_color(rgb(theme::TEXT_MUTED))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(header_cell(Column::Name, "Name"))
            .child(header_cell(Column::Processes, "Proc."))
            .child(header_cell(Column::Freed, "Freed"))
            .child(header_cell(Column::Private, "Private"))
            .child(header_cell(
                Column::Shared,
                match mode {
                    SharedMode::Fair => "Shared (fair)",
                    SharedMode::Full => "Shared (full)",
                },
            ))
            .child(header_cell(Column::Total, "Total"))
            .child(header_cell(Column::Commit, "Private commit"))
            .child(div().w(px(COL_BAR)).flex_none());

        panel()
            .flex_1()
            .min_w(px(0.))
            .min_h(px(0.))
            .gap_0()
            .p_2()
            .child(
                scroll_table(
                    "app-table-x",
                    &self.table_scroll_x,
                    &self.table_scroll,
                    header,
                    list,
                    px(TABLE_MIN),
                )
                .flex_1(),
            )
    }
}

impl Render for ApplicationsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.controls(cx);
        let root = div()
            .size_full()
            .p_5()
            .flex()
            .flex_col()
            .gap_3()
            .child(header);

        let Some(a) = &self.latest else {
            return root.child(muted("Scanning the working sets of all processes…"));
        };
        let selected = self
            .selected
            .as_ref()
            .and_then(|key| self.visible_apps(a).find(|app| &app.key == key))
            .or_else(|| self.visible_apps(a).next());
        let selected_key = selected.map(|app| app.key.clone()).unwrap_or_default();
        let marks = cx.global::<Settings>().uncertainty_marks;

        let count = |kind: AppKind| a.apps.iter().filter(|app| app.kind == kind).count();
        let summary = muted(format!(
            "{} apps · {} services · {} Windows · {} kernel · {} processes · {} mapped files · \
             scanned in {} ms ({} unchanged processes reused)",
            count(AppKind::Application),
            count(AppKind::Service),
            count(AppKind::Windows),
            count(AppKind::Kernel),
            a.processes.len(),
            // The collector keeps paths across scans; count those mapped now.
            a.modules.iter().filter(|m| m.processes > 0).count(),
            a.scan_duration.as_millis(),
            a.reused_processes,
        ));

        root.child(self.refresh_row(cx))
            .child(summary)
            .when(a.inaccessible_processes > 0, |d| {
                d.child(self.access_notice(a, cx))
            })
            .child(legend(&segment_styles(self.breakdown)))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .gap_4()
                    .child(self.app_table(a, &selected_key, cx))
                    .children(
                        selected
                            .map(|app| detail_panel(a, app, self.mode, marks, &self.detail_scroll)),
                    ),
            )
    }
}

/// One coloured part of a usage bar.
#[derive(Clone, Copy)]
struct Segment {
    label: &'static str,
    color: u32,
    bytes: u64,
    /// Labelled with "*": the amount depends on inferred sharers.
    marked: bool,
}

/// A row of the applications table, `row` its index; all rows have one height.
fn table_row(row: usize) -> Stateful<Div> {
    div()
        .id(("row", row))
        .w_full()
        .h(px(ROW_HEIGHT))
        .flex()
        .items_center()
        .text_sm()
        .border_b_1()
        .border_color(rgb(theme::BORDER))
}

/// A process of an expanded application, indented under the application's name;
/// `row` is its index in the table.
fn process_row(
    row: usize,
    p: &ProcessAttribution,
    app_image: &str,
    mode: SharedMode,
    breakdown: Breakdown,
) -> Stateful<Div> {
    let limited = !p.accessible;
    // A window title says the most; the image name only when it is not the
    // application's own or there is no role to tell the processes apart.
    let label = p.window_titles.first().cloned().or_else(|| {
        (p.role.is_none() || !p.name.eq_ignore_ascii_case(app_image)).then(|| p.name.clone())
    });
    let suffix = more_windows(p);
    table_row(row)
        .hover(|s| s.bg(rgb(theme::CHROME)))
        .child(
            name_cell()
                .id(("process-name", row))
                .flex()
                .items_center()
                .gap_2()
                .tooltip(tooltip::text(process_tooltip(p)))
                // Under the application's kind icon.
                .child(div().flex_none().w(px(EXPANDER)))
                .children(p.role.as_deref().map(role_badge))
                // Before the label, which takes what is left and truncates.
                .child(
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(p.pid.to_string()),
                )
                .children(label.map(|label| div().flex_1().min_w(px(0.)).truncate().child(label)))
                // The other windows are listed in the tooltip.
                .children(suffix.map(|suffix| {
                    div()
                        .flex_none()
                        .text_xs()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(suffix)
                })),
        )
        // No process count: the name takes that column too (the cells after it
        // have fixed widths, so they stay aligned with the header).
        .child(cell(COL_BYTES, at_least(p.freed_if_ended(), limited)))
        .child(bytes_cell(p.usage.private_total()))
        .child(cell(
            COL_SHARED,
            if limited {
                "–".to_string()
            } else {
                format_bytes(p.usage.shared_total(mode))
            },
        ))
        .child(cell(COL_BYTES, at_least(p.usage.total(mode), limited)))
        .child(cell(COL_COMMIT, format_bytes(p.private_commit)))
        .child(
            div()
                .w(px(COL_BAR))
                .flex_none()
                .px_2()
                .child(composition_bar(
                    &segments(&p.usage, mode, breakdown),
                    px(6.),
                )),
        )
}

/// Most characters of a command line shown in a tooltip.
const COMMAND_LINE_CHARS: usize = 600;
/// Most window titles listed in a tooltip.
const TOOLTIP_WINDOWS: usize = 20;

/// The windows after the first, which the label shows: "+2 windows".
fn more_windows(p: &ProcessAttribution) -> Option<String> {
    match p.window_titles.len() {
        0 | 1 => None,
        2 => Some("+1 window".into()),
        n => Some(format!("+{} windows", n - 1)),
    }
}

/// Image, PID, role, window titles and command line of a process.
fn process_tooltip(p: &ProcessAttribution) -> String {
    let mut text = format!("{} · PID {}", p.name, p.pid);
    if let Some(role) = &p.role {
        text.push_str(&format!(" · {role}"));
    }
    match p.window_titles.as_slice() {
        [] => {}
        [title] => text.push_str(&format!("\nWindow: {title}")),
        titles => {
            text.push_str("\nWindows:");
            for title in titles.iter().take(TOOLTIP_WINDOWS) {
                text.push_str(&format!("\n  {title}"));
            }
            if titles.len() > TOOLTIP_WINDOWS {
                text.push_str(&format!("\n  … {} more", titles.len() - TOOLTIP_WINDOWS));
            }
        }
    }
    match &p.command_line {
        Some(command_line) => {
            let mut chars = command_line.chars();
            let shown: String = chars.by_ref().take(COMMAND_LINE_CHARS).collect();
            let more = if chars.next().is_some() { "…" } else { "" };
            text.push_str(&format!("\n{shown}{more}"));
        }
        None => {
            text.push_str("\nCommand line not readable (another user's or a protected process).")
        }
    }
    text
}

/// What a process does in its application, e.g. "Renderer".
fn role_badge(role: &str) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded_sm()
        .bg(rgb(theme::BORDER))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(role.to_string())
}

/// Labels and colours of the segments for `breakdown`, in bar order.
fn segment_styles(breakdown: Breakdown) -> Vec<(&'static str, u32)> {
    segments(&MemoryUse::default(), SharedMode::Fair, breakdown)
        .into_iter()
        .map(|s| (s.label, s.color))
        .collect()
}

/// Bar segments for `usage`, starting with the most widely shared memory.
fn segments(usage: &MemoryUse, mode: SharedMode, breakdown: Breakdown) -> Vec<Segment> {
    let s = theme::SERIES;
    match breakdown {
        Breakdown::Sharing => vec![
            Segment {
                label: SHARED_WITH_OTHERS,
                color: s[2],
                bytes: usage.shared_with_other_apps.get(mode),
                marked: false,
            },
            Segment {
                label: "Shared, sharers unknown",
                color: theme::TRACK,
                bytes: usage.shared_unknown.get(mode),
                marked: false,
            },
            Segment {
                label: SHARED_WITHIN_APP,
                color: s[1],
                bytes: usage.shared_within_app.get(mode),
                marked: false,
            },
            Segment {
                label: "Private",
                color: s[0],
                bytes: usage.private_total(),
                marked: false,
            },
        ],
        Breakdown::Content => {
            let kind = |kind: PageKind, label: &'static str, color: u32| Segment {
                label,
                color,
                bytes: usage.kind(kind, mode),
                marked: false,
            };
            // Private data keeps the "Private" colour of the sharing breakdown; the
            // other colours differ from it. Order validated for colour-blind
            // separation of neighbouring segments.
            vec![
                kind(PageKind::Code, "Code (EXE/DLL)", s[5]),
                kind(PageKind::ImageData, "EXE/DLL data", s[6]),
                kind(PageKind::Mapped, "Mapped files & shared memory", s[3]),
                kind(PageKind::Jit, "JIT code", s[4]),
                kind(PageKind::PrivateData, "Private data (heap, stacks)", s[0]),
                Segment {
                    // Unreadable processes, or classification off in Settings.
                    label: "Private, not classified",
                    color: theme::TRACK,
                    bytes: usage.private_unclassified,
                    marked: false,
                },
            ]
        }
    }
}

fn detail_panel(
    a: &Attribution,
    app: &AppAttribution,
    mode: SharedMode,
    marks: Option<Noticeable>,
    scroll: &ScrollState,
) -> impl IntoElement {
    let mut processes: Vec<_> = app.processes.iter().map(|&i| &a.processes[i]).collect();
    processes.sort_by_key(|p| std::cmp::Reverse(p.usage.total(mode)));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);

    let process_rows = processes.iter().take(DETAIL_PROCESSES).map(|p| {
        small_row(
            format!("{} · {}", p.role.as_deref().unwrap_or(&p.name), p.pid),
            [
                format_bytes(p.usage.private_total()),
                if p.accessible {
                    format_bytes(p.usage.shared_total(mode))
                } else {
                    "–".into()
                },
                format_bytes(p.usage.total(mode)),
            ],
        )
    });

    let module_rows = app.modules.iter().take(DETAIL_MODULES).map(|m| {
        let module = &a.modules[m.module];
        small_row(
            module.file_name().to_string(),
            [
                format_bytes(module.resident),
                module.processes.to_string(),
                format_bytes(m.fair),
            ],
        )
    });

    let total = app.total(mode);
    let limited = app.inaccessible_processes > 0;
    let mut sharing_segments = segments(&app.usage, mode, Breakdown::Sharing);
    // Inferred sharers end up in one of these two; the usage does not say which.
    let inferred = app.usage.sharers_inferred.get(mode);
    for s in &mut sharing_segments {
        if [SHARED_WITH_OTHERS, SHARED_WITHIN_APP].contains(&s.label) {
            s.marked = marks.is_some_and(|m| m.uncertain(inferred.min(s.bytes), s.bytes));
        }
    }
    let uncertain_values = freed_uncertain(marks, app)
        || fair_uncertain(marks, &app.usage, mode, total)
        || sharing_segments.iter().any(|s| s.marked);
    scroll_y(
        "app-detail",
        scroll,
        panel()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(app.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(kind_icon("detail-kind", app.kind))
                            .child(muted(format!(
                                "{} · {}",
                                app.kind.label(),
                                match app.processes.len() {
                                    1 => "1 process".to_string(),
                                    n => format!("{n} processes"),
                                }
                            ))),
                    ),
            )
            .child(muted(app.path.as_deref().map_or_else(
                || kind_description(app.kind).to_string(),
                wrappable_path,
            )))
            .when(!app.services.is_empty(), |d| {
                d.child(heading("Services"))
                    .children(app.services.iter().map(|s| {
                        div()
                            .text_xs()
                            .child(service_name(s).to_string())
                            .child(muted(s.name.clone()))
                    }))
            })
            .when(app.inaccessible_processes > 0, |d| {
                d.child(muted(format!(
                    "{} of its processes could not be read; their shared pages are \
                         not included.",
                    app.inaccessible_processes
                )))
            })
            .child(
                div()
                    .flex()
                    .gap_8()
                    .child(big_number(
                        "Freed if closed",
                        uncertain(
                            at_least(app.freed_if_closed(), limited),
                            freed_uncertain(marks, app),
                        ),
                    ))
                    .child(big_number(
                        match mode {
                            SharedMode::Fair => "Total (fair)",
                            SharedMode::Full => "Total (full)",
                        },
                        uncertain(
                            at_least(total, limited),
                            fair_uncertain(marks, &app.usage, mode, total),
                        ),
                    )),
            )
            .child(heading("By sharing"))
            .child(breakdown_detail(&sharing_segments, total))
            .when(uncertain_values, |d| d.child(muted(UNCERTAIN_NOTE)))
            .child(heading("By content"))
            .child(breakdown_detail(
                &segments(&app.usage, mode, Breakdown::Content),
                total,
            ))
            .child(heading("Private commit"))
            .child(breakdown_detail(
                &[
                    Segment {
                        label: "In RAM (private working set)",
                        color: theme::SERIES[0],
                        bytes: app.usage.private_total(),
                        marked: false,
                    },
                    Segment {
                        label: "Not in working set",
                        color: theme::TRACK,
                        bytes: app.commit_not_resident(),
                        marked: false,
                    },
                ],
                // Not `private_commit`: the working set can briefly exceed it.
                app.usage.private_total() + app.commit_not_resident(),
            ))
            .child(muted(
                "Memory promised to the app. The part not in its working set was never \
                 touched, was trimmed to standby, compressed, or written to the page file; \
                 Windows does not report the split. See Memory › System for page file use.",
            ))
            .child(heading("Processes"))
            .child(small_header("Process", ["Private", "Shared", "Total"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .child(heading("Biggest mapped files"))
            .child(small_header("File", ["Resident", "Procs", "App share"]))
            .children(module_rows)
            .child(muted(
                "Resident: pages of the file in RAM (counted once). Procs: processes \
                     using it. App share: this app's fair share of those pages.",
            )),
    )
    .w(px(360.))
    .flex_none()
    .h_full()
}

/// A full-width bar with a legend row per segment.
fn breakdown_detail(parts: &[Segment], total: u64) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(stacked_bar(parts, total, px(18.)))
        .children(parts.iter().map(|part| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .child(swatch(part.color))
                .child(
                    div()
                        .flex_1()
                        .text_color(rgb(theme::TEXT_MUTED))
                        .child(part.label),
                )
                .child(uncertain(format_bytes(part.bytes), part.marked))
        }))
}

fn legend(items: &[(&'static str, u32)]) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x_5()
        .gap_y_1()
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .children(items.iter().map(|&(label, color)| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(swatch(color))
                .child(label)
        }))
}

/// Formats `bytes`, marked as a lower bound when some processes could not be read
/// and their shared pages are missing.
fn at_least(bytes: u64, incomplete: bool) -> String {
    if incomplete {
        format!("≥ {}", format_bytes(bytes))
    } else {
        format_bytes(bytes)
    }
}

/// Marks `text` with "*" when it depends on inferred sharers or estimated shares.
fn uncertain(text: String, uncertain: bool) -> String {
    if uncertain {
        format!("{text} *")
    } else {
        text
    }
}

/// "Freed if closed" is marked when the memory with inferred or unknown sharers is
/// large enough to change it noticeably.
fn freed_uncertain(marks: Option<Noticeable>, app: &AppAttribution) -> bool {
    marks.is_some_and(|m| m.uncertain(app.usage.sharing_uncertainty(), app.freed_if_closed()))
}

/// Fair shared and total figures (`value`) are marked when the pages whose number
/// of sharers is estimated could change them noticeably; full figures do not
/// depend on it.
fn fair_uncertain(
    marks: Option<Noticeable>,
    usage: &MemoryUse,
    mode: SharedMode,
    value: u64,
) -> bool {
    mode == SharedMode::Fair
        && marks.is_some_and(|m| m.uncertain(usage.fair_share_uncertainty(), value))
}

/// Icon of an application kind, naming the kind in a tooltip.
fn kind_icon(id: impl Into<ElementId>, kind: AppKind) -> Stateful<Div> {
    let (icon, color) = match kind {
        AppKind::Application => (KIND_APP_ICON, theme::KIND_APP),
        AppKind::Service => (KIND_SERVICE_ICON, theme::KIND_SERVICE),
        AppKind::Windows => (KIND_WINDOWS_ICON, theme::KIND_WINDOWS),
        AppKind::Kernel => (KIND_KERNEL_ICON, theme::KIND_KERNEL),
    };
    // A tinted tile behind the glyph: colour tells kinds apart at a glance, the
    // shape still does without colour vision.
    div()
        .id(id)
        .flex_none()
        .size(px(KIND_ICON))
        .rounded_md()
        .bg(rgba(color << 8 | theme::KIND_TILE_ALPHA))
        .flex()
        .items_center()
        .justify_center()
        .tooltip(tooltip::text(kind.label()))
        .child(svg().path(icon).size(px(14.)).text_color(rgb(color)))
}

/// Lets a path wrap after each directory separator instead of only where the
/// line breaker finds a word boundary (after the drive's colon).
fn wrappable_path(path: &str) -> String {
    path.replace('\\', "\\\u{200B}")
}

/// Shown in place of the image path for groups without one.
fn kind_description(kind: AppKind) -> &'static str {
    match kind {
        AppKind::Kernel => "Part of the Windows kernel; has no program file.",
        AppKind::Application | AppKind::Service | AppKind::Windows => "Program file unknown.",
    }
}

fn labeled_toggle(label: &'static str, options: impl IntoIterator<Item = Stateful<Div>>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(muted(label))
        .child(segmented(options))
}

fn big_number(label: &'static str, value: String) -> Div {
    div().child(muted(label)).child(
        div()
            .text_2xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(value),
    )
}

fn notice(text: impl IntoElement) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .bg(rgb(theme::CHROME))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text)
}

/// The name column: takes the width the numeric columns leave over, at least
/// `NAME_MIN` (the table then scrolls horizontally).
fn name_cell() -> Div {
    div().flex_1().min_w(px(NAME_MIN)).px_2()
}

/// An empty right-aligned numeric column.
fn numeric_cell(width: f32) -> Div {
    // Fixed width, so the name column absorbs a narrow window and headers stay
    // aligned with values.
    div().w(px(width)).flex_none().px_2().flex().justify_end()
}

fn cell(width: f32, text: impl Into<SharedString>) -> Div {
    numeric_cell(width).child(text.into())
}

fn bytes_cell(bytes: u64) -> Div {
    cell(COL_BYTES, format_bytes(bytes))
}

/// A full-width bar of what `parts` are made of, whatever their total, so rows
/// compare by structure rather than size (the columns give the sizes).
fn composition_bar(parts: &[Segment], height: gpui::Pixels) -> Div {
    stacked_bar(parts, parts.iter().map(|part| part.bytes).sum(), height)
}

/// One continuous horizontal bar, segment lengths relative to `max`; only the
/// bar's outer ends are rounded so the segments read as parts of a single bar.
fn stacked_bar(parts: &[Segment], max: u64, height: gpui::Pixels) -> Div {
    let visible: Vec<_> = parts.iter().filter(|part| part.bytes > 0).collect();
    let last = visible.len().saturating_sub(1);
    let radius = px(3.);
    div()
        .w_full()
        .h(height)
        .flex()
        .children(visible.into_iter().enumerate().map(|(i, part)| {
            div()
                .h_full()
                .w(relative(part.bytes as f32 / max.max(1) as f32))
                .bg(rgb(part.color))
                .when(i == 0, |d| d.rounded_l(radius))
                .when(i == last, |d| d.rounded_r(radius))
        }))
}

fn small_header(first: &'static str, rest: [&'static str; 3]) -> Div {
    div()
        .flex()
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .border_b_1()
        .border_color(rgb(theme::BORDER))
        .pb_1()
        .child(div().flex_1().child(first))
        .children(rest.map(|h| div().w(px(72.)).flex().justify_end().child(h)))
}

fn small_row(first: String, rest: [String; 3]) -> Div {
    div()
        .flex()
        .text_xs()
        .child(div().flex_1().min_w(px(0.)).truncate().child(first))
        .children(rest.map(|v| div().w(px(72.)).flex().justify_end().child(v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, processes: usize, commit: u64) -> AppAttribution {
        AppAttribution {
            key: name.to_string(),
            name: name.to_string(),
            processes: (0..processes).collect(),
            private_commit: commit,
            ..Default::default()
        }
    }

    fn sorted(apps: &[AppAttribution], sort: Sort) -> Vec<&str> {
        let mut refs: Vec<&AppAttribution> = apps.iter().collect();
        sort_apps(&mut refs, |a| *a, sort, SharedMode::Fair);
        refs.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn clicking_a_column_sorts_names_ascending_and_amounts_descending() {
        let start = Sort {
            column: Column::Freed,
            descending: true,
        };
        assert_eq!(
            start.clicked(Column::Name),
            Sort {
                column: Column::Name,
                descending: false
            }
        );
        assert_eq!(
            start.clicked(Column::Commit),
            Sort {
                column: Column::Commit,
                descending: true
            }
        );
    }

    #[test]
    fn clicking_the_sorted_column_reverses_it() {
        let sort = Sort {
            column: Column::Total,
            descending: true,
        };
        assert!(!sort.clicked(Column::Total).descending);
        assert!(
            sort.clicked(Column::Total)
                .clicked(Column::Total)
                .descending
        );
    }

    #[test]
    fn more_windows_counts_those_after_the_first() {
        let with = |n: usize| ProcessAttribution {
            window_titles: (0..n).map(|i| format!("w{i}")).collect(),
            ..Default::default()
        };
        assert_eq!(more_windows(&with(0)), None);
        assert_eq!(more_windows(&with(1)), None);
        assert_eq!(more_windows(&with(2)).as_deref(), Some("+1 window"));
        assert_eq!(more_windows(&with(4)).as_deref(), Some("+3 windows"));
    }

    /// Two applications, `b` with processes 0 (commit 5) and 1 (commit 9), `a`
    /// a service with process 2.
    fn attribution() -> Attribution {
        let process = |pid: u32, commit: u64| ProcessAttribution {
            pid,
            name: "x.exe".into(),
            private_commit: commit,
            ..Default::default()
        };
        let mut a = app("a", 1, 50);
        a.kind = AppKind::Service;
        a.processes = vec![2];
        let mut b = app("b", 2, 14);
        b.processes = vec![0, 1];
        Attribution {
            processes: vec![process(10, 5), process(11, 9), process(12, 50)],
            apps: vec![b, a],
            ..Default::default()
        }
    }

    #[test]
    fn table_rows_list_sorted_apps_with_expanded_processes() {
        let a = attribution();
        let sort = Sort {
            column: Column::Commit,
            descending: true,
        };
        let none = HashSet::new();
        assert_eq!(
            table_rows(&a, None, sort, SharedMode::Fair, &none),
            [TableRow::App(1), TableRow::App(0)]
        );
        // Processes follow their application, sorted by the same column.
        let expanded: HashSet<String> = ["b".to_string()].into();
        assert_eq!(
            table_rows(&a, None, sort, SharedMode::Fair, &expanded),
            [
                TableRow::App(1),
                TableRow::App(0),
                TableRow::Process { app: 0, process: 1 },
                TableRow::Process { app: 0, process: 0 },
            ]
        );
        // The filter applies to applications; a single process is not expanded.
        let all: HashSet<String> = ["a".to_string(), "b".to_string()].into();
        assert_eq!(
            table_rows(&a, Some(AppKind::Service), sort, SharedMode::Fair, &all),
            [TableRow::App(1)]
        );
    }

    #[test]
    fn processes_sort_by_role_with_main_first() {
        let process = |pid: u32, role: Option<&str>, commit: u64| ProcessAttribution {
            pid,
            name: "a.exe".into(),
            role: role.map(Into::into),
            private_commit: commit,
            ..Default::default()
        };
        let procs = [
            process(5, None, 10),
            process(4, Some("Renderer"), 30),
            process(3, Some(MAIN_ROLE), 20),
            process(2, Some("GPU"), 30),
        ];
        let by = |column, descending| {
            let mut refs: Vec<&ProcessAttribution> = procs.iter().collect();
            sort_processes(
                &mut refs,
                |p| *p,
                Sort { column, descending },
                SharedMode::Fair,
            );
            refs.iter().map(|p| p.pid).collect::<Vec<_>>()
        };
        assert_eq!(by(Column::Name, false), [3, 2, 4, 5]);
        // Equal amounts keep PID order either way.
        assert_eq!(by(Column::Commit, true), [2, 4, 3, 5]);
        assert_eq!(by(Column::Commit, false), [5, 3, 2, 4]);
    }

    #[test]
    fn sorts_by_column_with_ties_by_name() {
        let apps = [app("b", 1, 30), app("C", 2, 10), app("a", 2, 20)];
        let by = |column, descending| sorted(&apps, Sort { column, descending });
        assert_eq!(by(Column::Name, false), ["a", "b", "C"]);
        assert_eq!(by(Column::Name, true), ["C", "b", "a"]);
        assert_eq!(by(Column::Commit, true), ["b", "a", "C"]);
        assert_eq!(by(Column::Commit, false), ["C", "a", "b"]);
        // Equal process counts stay in name order either way.
        assert_eq!(by(Column::Processes, true), ["a", "C", "b"]);
        assert_eq!(by(Column::Processes, false), ["b", "a", "C"]);
    }
}
