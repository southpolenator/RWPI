//! Per-application memory: private memory plus a share of shared pages, broken
//! down by how pages are shared or by what they contain.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, relative, rgb, rgba, svg, Context, Div, ElementId, EventEmitter,
    FontWeight, HighlightStyle, InteractiveText, SharedString, Stateful, StyledText, Task,
    UnderlineStyle, Window,
};
use rwpi_collectors::elevation;
use rwpi_collectors::working_set::WorkingSetCollector;
use rwpi_core::apps::{service_name, AppKind};
use rwpi_core::attribution::{
    attribute, AppAttribution, Attribution, MemoryUse, Noticeable, PageKind, SharedMode,
};
use rwpi_core::memory::format_bytes;

use crate::{
    assets::{KIND_APP_ICON, KIND_KERNEL_ICON, KIND_SERVICE_ICON, KIND_WINDOWS_ICON},
    components::{
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, segment, segmented, swatch},
    },
    sampler::{self, SamplerControl},
    settings::Settings,
    theme,
};

/// A full scan takes one to two seconds of CPU time, so it runs less often than the
/// system counters and only while the view is shown.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const DETAIL_PROCESSES: usize = 12;
const DETAIL_MODULES: usize = 10;

// Cell widths include the cell padding.
const COL_PROCESSES: f32 = 56.;
const COL_BYTES: f32 = 88.;
const COL_SHARED: f32 = 104.;
const COL_COMMIT: f32 = 116.;
const COL_BAR: f32 = 120.;

const FREED_TOOLTIP: &str = "Freed if closed: memory released when every process of the \
                             application exits (private pages and pages no other \
                             application uses). * marks values that could be noticeably \
                             off because the sharers of some shared memory are inferred \
                             (thresholds in Settings).";

const SHARED_WITH_OTHERS: &str = "Shared with other apps";
const SHARED_WITHIN_APP: &str = "Shared within the app";

/// Explains the "*" mark on uncertain values.
const UNCERTAIN_NOTE: &str = "* Could be noticeably off (thresholds in Settings): it \
                              includes shared memory (sections without a file) whose \
                              sharers Windows does not name; they are inferred by matching \
                              views of the same size and contents in other processes.";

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

/// Sorts `apps` by `sort`; ties are ordered by name, so rows keep their places
/// across rescans.
fn sort_apps(apps: &mut [&AppAttribution], sort: Sort, mode: SharedMode) {
    let name_order = |a: &AppAttribution, b: &AppAttribution| {
        let lower = |s: &str| s.chars().flat_map(char::to_lowercase).collect::<Vec<_>>();
        lower(&a.name)
            .cmp(&lower(&b.name))
            .then_with(|| a.key.cmp(&b.key))
    };
    apps.sort_by(|a, b| {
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

pub struct ApplicationsView {
    latest: Option<Attribution>,
    /// Selected application, by key, so the selection survives rescans.
    selected: Option<String>,
    /// Only applications of this kind are listed; `None` lists all.
    filter: Option<AppKind>,
    mode: SharedMode,
    breakdown: Breakdown,
    sort: Sort,
    control: SamplerControl,
    table_scroll: ScrollState,
    detail_scroll: ScrollState,
    /// Running as administrator; changes what the "could not be read" notice says.
    elevated: bool,
    _poll: Task<()>,
}

impl ApplicationsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let (rx, control) = sampler::spawn(
            "working-set-scanner",
            SCAN_INTERVAL,
            false,
            WorkingSetCollector::new,
            |collector| collector.scan().map(|scan| attribute(&scan)),
        );
        // The "*" thresholds are settings; re-render when they change.
        cx.observe_global::<Settings>(|_, cx| cx.notify()).detach();
        let poll = sampler::forward_latest(cx, rx, |view: &mut Self, attribution| {
            view.latest = Some(attribution);
        });
        Self {
            latest: None,
            selected: None,
            filter: None,
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
            // What closing an application would give back is what the user acts on.
            sort: Sort {
                column: Column::Freed,
                descending: true,
            },
            control,
            table_scroll: ScrollState::default(),
            detail_scroll: ScrollState::default(),
            elevated: elevation::is_elevated(),
            _poll: poll,
        }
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

    fn app_table(&self, a: &Attribution, selected: &str, cx: &mut Context<Self>) -> Div {
        let mode = self.mode;
        let marks = cx.global::<Settings>().uncertainty_marks;
        let mut apps: Vec<&AppAttribution> = self.visible_apps(a).collect();
        sort_apps(&mut apps, self.sort, mode);
        let max_total = apps
            .iter()
            .map(|app| app.total(mode))
            .max()
            .unwrap_or(1)
            .max(1);

        let rows = apps.into_iter().enumerate().map(|(i, app)| {
            let unknown_shared = app.inaccessible_processes == app.processes.len();
            let limited = app.inaccessible_processes > 0;
            let key = app.key.clone();
            let is_selected = app.key == selected;
            div()
                .id(("app-row", i))
                .flex()
                .items_center()
                .py_1()
                .text_sm()
                .border_b_1()
                .border_color(rgb(theme::BORDER))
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
                        .child(kind_icon(("app-kind", i), app.kind))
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
                .child(div().w(px(COL_BAR)).flex_none().px_2().child(stacked_bar(
                    &segments(&app.usage, mode, self.breakdown),
                    max_total,
                    px(8.),
                )))
        });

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
            .child(header)
            .child(scroll_y("app-table", &self.table_scroll, div().children(rows)).flex_1())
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
             scanned in {} ms · refreshed every {} s",
            count(AppKind::Application),
            count(AppKind::Service),
            count(AppKind::Windows),
            count(AppKind::Kernel),
            a.processes.len(),
            a.modules.len(),
            a.scan_duration.as_millis(),
            SCAN_INTERVAL.as_secs(),
        ));

        root.child(summary)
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
                    label: "Not readable (private)",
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
            format!("{} · {}", p.name, p.pid),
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
        .size(px(22.))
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

/// The name column: takes the width the numeric columns leave over.
fn name_cell() -> Div {
    div().flex_1().min_w(px(0.)).px_2()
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
        sort_apps(&mut refs, sort, SharedMode::Fair);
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
