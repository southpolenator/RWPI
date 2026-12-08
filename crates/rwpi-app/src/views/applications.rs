//! Per-application memory: private memory plus a share of shared pages, broken
//! down by how pages are shared or by what they contain.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, relative, rgb, rgba, svg, Context, Div, ElementId, FontWeight,
    SharedString, Stateful, Task, Window,
};
use rwpi_collectors::elevation;
use rwpi_collectors::working_set::WorkingSetCollector;
use rwpi_core::apps::{service_name, AppKind};
use rwpi_core::attribution::{
    attribute, AppAttribution, Attribution, MemoryUse, PageKind, SharedMode,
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
    theme,
};

/// A full scan takes one to two seconds of CPU time, so it runs less often than the
/// system counters and only while the view is shown.
const SCAN_INTERVAL: Duration = Duration::from_secs(5);
const DETAIL_PROCESSES: usize = 12;
const DETAIL_MODULES: usize = 10;

const COL_PROCESSES: f32 = 40.;
const COL_BYTES: f32 = 72.;
const COL_COMMIT: f32 = 92.;

/// What the usage bars show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Breakdown {
    /// Shared with other apps, shared within the app, private.
    Sharing,
    /// Code, DLL/EXE data, mapped files, JIT code, private data.
    Content,
}

pub struct ApplicationsView {
    latest: Option<Attribution>,
    /// Selected application, by key, so the selection survives rescans.
    selected: Option<String>,
    /// Only applications of this kind are listed; `None` lists all.
    filter: Option<AppKind>,
    mode: SharedMode,
    breakdown: Breakdown,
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
        let poll = sampler::forward_latest(cx, rx, |view: &mut Self, attribution| {
            view.latest = Some(attribution);
        });
        Self {
            latest: None,
            selected: None,
            filter: None,
            mode: SharedMode::Fair,
            breakdown: Breakdown::Sharing,
            control,
            table_scroll: ScrollState::default(),
            detail_scroll: ScrollState::default(),
            elevated: elevation::is_elevated(),
            _poll: poll,
        }
    }

    /// Explains unreadable processes and what would make them readable.
    fn access_notice(&self, a: &Attribution) -> Div {
        let unreadable = format!(
            "{} of {} processes could not be read",
            a.inaccessible_processes,
            a.processes.len()
        );
        let effect = "only their private memory is known, so shared and total figures \
                      marked \"≥\" are lower bounds (\"–\": unknown).";
        notice(if self.elevated {
            format!("{unreadable} (protected processes); {effect}")
        } else {
            format!(
                "{unreadable} (other users' processes, services, protected processes); \
                 {effect} \"Restart as administrator\" in the toolbar reads most of them."
            )
        })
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
        let mut apps: Vec<&AppAttribution> = self.visible_apps(a).collect();
        apps.sort_by_key(|app| std::cmp::Reverse(app.total(mode)));
        let max_total = apps.first().map_or(1, |app| app.total(mode).max(1));

        let rows = apps.into_iter().enumerate().map(|(i, app)| {
            let unknown_shared = app.inaccessible_processes == app.processes.len();
            let limited = app.inaccessible_processes > 0;
            let key = app.key.clone();
            let is_selected = app.key == selected;
            div()
                .id(("app-row", i))
                .flex()
                .items_center()
                .px_2()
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
                .child(kind_icon(("app-kind", i), app.kind).mr_2())
                // The usage bar sits under the name so the name gets the width the
                // numeric columns leave over.
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().min_w(px(0.)).truncate().child(app.name.clone()))
                        .child(stacked_bar(
                            &segments(&app.usage, mode, self.breakdown),
                            max_total,
                            px(5.),
                        )),
                )
                .child(cell(COL_PROCESSES, app.processes.len().to_string()))
                .child(bytes_cell(app.usage.private_total()))
                .child(cell(
                    COL_BYTES,
                    if unknown_shared {
                        "–".to_string()
                    } else {
                        at_least(app.usage.shared_total(mode), limited)
                    },
                ))
                .child(
                    cell(COL_BYTES, at_least(app.total(mode), limited))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .child(cell(COL_COMMIT, format_bytes(app.private_commit)))
        });

        let header = div()
            .flex()
            .px_2()
            .py_1()
            .text_xs()
            .text_color(rgb(theme::TEXT_MUTED))
            .border_b_1()
            .border_color(rgb(theme::BORDER))
            .child(div().flex_1().child("Name"))
            .child(cell(COL_PROCESSES, "Proc."))
            .child(cell(COL_BYTES, "Private"))
            .child(cell(
                COL_BYTES,
                match mode {
                    SharedMode::Fair => "Shared (fair)",
                    SharedMode::Full => "Shared (full)",
                },
            ))
            .child(cell(COL_BYTES, "Total"))
            .child(cell(COL_COMMIT, "Private commit"));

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
                d.child(self.access_notice(a))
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
                        selected.map(|app| detail_panel(a, app, self.mode, &self.detail_scroll)),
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
                label: "Shared with other apps",
                color: s[2],
                bytes: usage.shared_with_other_apps.get(mode),
            },
            Segment {
                label: "Shared, sharers unknown",
                color: theme::TRACK,
                bytes: usage.shared_unknown.get(mode),
            },
            Segment {
                label: "Shared within the app",
                color: s[1],
                bytes: usage.shared_within_app.get(mode),
            },
            Segment {
                label: "Private",
                color: s[0],
                bytes: usage.private_total(),
            },
        ],
        Breakdown::Content => {
            let kind = |kind: PageKind, label: &'static str, color: u32| Segment {
                label,
                color,
                bytes: usage.kind(kind, mode),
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
                },
            ]
        }
    }
}

fn detail_panel(
    a: &Attribution,
    app: &AppAttribution,
    mode: SharedMode,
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
                    .child(big_number("Freed if closed", app.freed_if_closed()))
                    .child(big_number(
                        match mode {
                            SharedMode::Fair => "Total (fair)",
                            SharedMode::Full => "Total (full)",
                        },
                        total,
                    )),
            )
            .child(heading("By sharing"))
            .child(breakdown_detail(
                &segments(&app.usage, mode, Breakdown::Sharing),
                total,
            ))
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
                    },
                    Segment {
                        label: "Not in working set",
                        color: theme::TRACK,
                        bytes: app.commit_not_resident(),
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
                .child(format_bytes(part.bytes))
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

fn big_number(label: &'static str, bytes: u64) -> Div {
    div().child(muted(label)).child(
        div()
            .text_2xl()
            .font_weight(FontWeight::SEMIBOLD)
            .child(format_bytes(bytes)),
    )
}

fn notice(text: String) -> Div {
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

fn cell(width: f32, text: impl Into<SharedString>) -> Div {
    // Fixed width, so the name column absorbs a narrow window and headers stay
    // aligned with values.
    div()
        .w(px(width))
        .flex_none()
        .flex()
        .justify_end()
        .child(text.into())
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
