//! Memory page: private memory plus a share of shared pages, broken down by how
//! pages are shared or by what they contain.

pub(super) mod period;

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{div, prelude::*, px, rgb, Context, Div, FontWeight};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::attribution::{
    AppAttribution, Attribution, CacheIssue, CounterSession, MemoryUse, Noticeable, PageKind,
    ProcessAttribution, SharedMode,
};
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::memory::format_bytes;

use super::{
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, process_label,
    small_header, small_row, AppIdentity, ApplicationsView, Column, ColumnSpec, Part,
    ProcessIdentity, RowCells, Rows, TableRow, TableSource, DETAIL_PROCESSES,
};
use super::{MemoryData, Note, Selection};
use crate::{
    components::widgets::{heading, kv, muted},
    settings::Settings,
    theme,
};

const DETAIL_MODULES: usize = 10;

const COL_BYTES: f32 = 88.;
const COL_SHARED: f32 = 104.;
const COL_COMMIT: f32 = 116.;

/// What the usage bars show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Breakdown {
    /// Shared with other apps, shared within the app, private.
    Sharing,
    /// Code, DLL/EXE data, mapped files, JIT code, private data.
    Content,
}

/// The memory scan as a table.
pub(super) struct Source<'a> {
    pub(super) a: &'a Attribution,
    pub(super) mode: SharedMode,
}

/// Only include observed slices. A group with no observations has no rate.
fn misses(a: &Attribution, app: &AppAttribution) -> Option<u64> {
    app.processes
        .iter()
        .filter_map(|&i| a.processes[i].cache_misses_per_sec)
        .reduce(u64::saturating_add)
}

fn traffic_label(period: bool) -> &'static str {
    if period {
        tr::memory_traffic_total()
    } else {
        tr::memory_traffic()
    }
}

// Use the same conversion for a live rate and for accumulated misses.
// Convert before multiplying so even a long-running total cannot overflow.
fn traffic(misses: Option<u64>, line_size: Option<u16>) -> String {
    let Some((misses, bytes)) = misses.zip(line_size) else {
        return "–".into();
    };
    format!("{:.2}", misses as f64 * f64::from(bytes) / 1_000_000.)
}

fn cache_cells(row: RowCells, misses: Option<u64>, line_size: Option<u16>) -> RowCells {
    row.child(cell(misses.map(format_count).unwrap_or_else(|| "–".into())))
        .child(cell(traffic(misses, line_size)))
}

fn cache_details(panel: Div, view: &ApplicationsView, misses: Option<u64>) -> Div {
    let visibility = view.visibility();
    let period = view.since_clear();
    panel
        .when(visibility.visible("CacheMisses", true), |d| {
            d.child(kv(
                if period {
                    tr::cache_total()
                } else {
                    tr::cache_misses()
                },
                misses.map(format_count).unwrap_or_else(|| "–".into()),
            ))
        })
        .when(visibility.visible("MemoryTraffic", false), |d| {
            d.child(kv(
                traffic_label(period),
                traffic(misses, view.cache_line_size),
            ))
        })
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.a.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.a.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.a.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (a, b) = (&self.a.apps[a], &self.a.apps[b]);
        let mode = self.mode;
        match column {
            Column::Processes => a.processes.len().cmp(&b.processes.len()),
            Column::CacheMisses | Column::MemoryTraffic => {
                misses(self.a, a).cmp(&misses(self.a, b))
            }
            Column::Freed => a.freed_if_closed().cmp(&b.freed_if_closed()),
            Column::Private => a.usage.private_total().cmp(&b.usage.private_total()),
            Column::Shared => a.usage.shared_total(mode).cmp(&b.usage.shared_total(mode)),
            Column::Commit => a.private_commit.cmp(&b.private_commit),
            Column::DeviceMemory => a.usage.device.cmp(&b.usage.device),
            _ => a.total(mode).cmp(&b.total(mode)),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (a, b) = (&self.a.processes[a], &self.a.processes[b]);
        let mode = self.mode;
        match column {
            Column::Freed => a.freed_if_ended().cmp(&b.freed_if_ended()),
            Column::CacheMisses | Column::MemoryTraffic => {
                a.cache_misses_per_sec.cmp(&b.cache_misses_per_sec)
            }
            Column::Private => a.usage.private_total().cmp(&b.usage.private_total()),
            Column::Shared => a.usage.shared_total(mode).cmp(&b.usage.shared_total(mode)),
            Column::Commit => a.private_commit.cmp(&b.private_commit),
            Column::DeviceMemory => a.usage.device.cmp(&b.usage.device),
            _ => a.usage.total(mode).cmp(&b.usage.total(mode)),
        }
    }
}

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let memory = view.memory.as_ref()?;
    let source = Source {
        a: &memory.attribution,
        mode: view.mode,
    };
    Some(view.table_rows(&source))
}

/// The columns; GPU and NPU memory only where it is counted, labelled `device`
/// ("GPU & NPU", "NPU").
pub(super) fn columns(
    mode: SharedMode,
    device: Option<&'static str>,
    cache: bool,
    since_clear: bool,
) -> Vec<ColumnSpec> {
    let mut columns = vec![
        super::col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        super::col(Column::Freed, tr::freed(), COL_BYTES).tip(tr::freed_tip()),
        super::col(Column::Private, tr::private(), COL_BYTES),
        super::col(
            Column::Shared,
            match mode {
                SharedMode::Fair => tr::shared_fair(),
                SharedMode::Full => tr::shared_full(),
            },
            COL_SHARED,
        ),
        super::col(Column::Total, tr::total(), COL_BYTES),
    ];
    if let Some(label) = device {
        columns
            .push(super::col(Column::DeviceMemory, label, COL_BYTES).tip(tr::device_memory_tip()));
    }
    columns.push(super::col(Column::Commit, tr::private_commit(), COL_COMMIT));
    if since_clear {
        for spec in &mut columns[1..] {
            spec.tooltip = Some(tr::memory_peaks());
        }
    }
    if cache && since_clear {
        columns.push(
            super::col(Column::CacheMisses, tr::cache_total(), 164.).tip(tr::cache_total_tip()),
        );
    } else if cache {
        columns.push(
            super::col(Column::CacheMisses, tr::cache_misses(), 144.).tip(tr::cache_misses_tip()),
        );
    }
    if cache {
        columns.push(
            super::col(Column::MemoryTraffic, traffic_label(since_clear), 208.)
                .tip(tr::memory_traffic_tip()),
        );
    }
    columns
}

/// "Shared pages" and "Bars" toggles.
pub(super) fn controls(
    mode: SharedMode,
    breakdown: Breakdown,
    fit: super::Fit,
    cx: &mut Context<ApplicationsView>,
) -> [Div; 2] {
    [
        super::choice(
            "mode",
            tr::shared_pages(),
            &[
                (SharedMode::Fair, tr::split_fairly()),
                (SharedMode::Full, tr::charge_fully()),
            ],
            mode,
            fit,
            cx,
            |this, mode, cx| {
                this.mode = mode;
                cx.notify();
            },
        ),
        super::choice(
            "breakdown",
            tr::bars(),
            &[
                (Breakdown::Sharing, tr::by_sharing()),
                (Breakdown::Content, tr::by_content()),
            ],
            breakdown,
            fit,
            cx,
            |this, breakdown, cx| {
                this.breakdown = breakdown;
                cx.notify();
            },
        ),
    ]
}

fn controller<'a>(
    memory: &'a MemoryData,
    session: &CounterSession,
) -> Option<&'a ProcessAttribution> {
    // A session name is supplied by its creator. Only recognize RWPI's
    // own controllers, and match both PID and creation time in the live scan.
    let p = memory.process(session.controller?)?;
    ["rwpi.exe", "rwpi-service.exe", "pmc_cache_misses.exe"]
        .iter()
        .any(|image| p.name.eq_ignore_ascii_case(image))
        .then_some(p)
}

fn cache_warning(
    memory: &MemoryData,
    issue: &CacheIssue,
    label: &'static str,
    cx: &mut Context<ApplicationsView>,
) -> Note {
    let mut text = match issue {
        CacheIssue::Busy(_) => tr::cache_busy().to_string(),
        CacheIssue::Unsupported => tr::cache_unsupported().to_string(),
        CacheIssue::Failed(Some(code)) => format!("{} (0x{code:08X})", tr::cache_failed()),
        CacheIssue::Failed(None) => tr::cache_failed().to_string(),
    };
    let mut full = div().flex().flex_col().gap_1().child(text.clone());
    if let CacheIssue::Busy(sessions) = issue {
        for session in sessions {
            let mut label = format!("ETW #{}", session.id);
            if let Some(name) = &session.name {
                label.push_str(&format!(" · {name}"));
            }
            text.push_str(&format!("\n{label}"));
            let mut row = div()
                .flex()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(div().min_w(px(0.)).truncate().child(label));
            if let Some(p) = controller(memory, session) {
                let id = super::ProcessIdentity::from(p).id();
                let link = format!("{} (PID {})", p.name, p.pid);
                text.push_str(&format!(" · {link}"));
                row = row.child(
                    div()
                        .id(("cache-controller", usize::from(session.id)))
                        .flex_none()
                        .cursor_pointer()
                        .text_color(rgb(theme::accent()))
                        .underline()
                        .child(link)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this
                                .memory
                                .as_ref()
                                .is_some_and(|m| m.process(id).is_some())
                            {
                                this.go_to(Selection::Process(id), cx);
                            }
                        })),
                );
            }
            full = full.child(row);
        }
    }
    Note::warning(super::notice(full), text, label)
}

/// Refresh row, scan summary, access notice and bar legend.
pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let Some(memory) = &view.memory else {
        return Vec::new();
    };
    let a = &memory.attribution;
    let count = |kind: AppKind| a.apps.iter().filter(|app| app.kind == kind).count();
    let summary = Note::info(
        tr::memory_counts((
            count(AppKind::Application),
            count(AppKind::Service),
            count(AppKind::Windows),
            count(AppKind::Kernel),
            a.processes.len(),
            // The collector keeps paths across scans; count those mapped now.
            a.modules.iter().filter(|m| m.processes > 0).count(),
            a.scan_duration.as_millis(),
            a.reused_processes,
        )),
        tr::processes_scanned_in_ms(a.processes.len(), a.scan_duration.as_millis()),
    );
    let mut lines = Vec::new();
    if view.since_clear() {
        if let Some(period) = &view.memory_period {
            lines.push(period::status(period, view.cache_column_visible()));
        }
    }
    lines.push(summary);
    cache_status(view, &mut lines, cx);
    if a.inaccessible_processes > 0 {
        lines.push(view.access_notice(a, cx));
    }
    lines.push(Note::legend(&segment_styles(
        view.breakdown,
        view.device_memory.is_some(),
    )));
    lines
}

pub(super) fn cache_status(
    view: &ApplicationsView,
    lines: &mut Vec<Note>,
    cx: &mut Context<ApplicationsView>,
) {
    let Some(memory) = &view.memory else {
        return;
    };
    let a = &memory.attribution;
    if view.cache_column_visible() {
        let label = if !view.visibility().visible(
            "CacheMisses",
            view.preferences.current().base == Some(super::Page::Memory),
        ) {
            traffic_label(view.since_clear())
        } else if view.since_clear() {
            tr::cache_total()
        } else {
            tr::cache_misses()
        };
        if !view.elevated {
            let tip = tr::cache_misses_tip();
            lines.push(Note::warning(super::notice(tip), tip, label));
        } else if let Some(issue) = &a.cache_issue {
            lines.push(cache_warning(memory, issue, label, cx));
        } else if !view.since_clear()
            && a.processes.iter().all(|p| p.cache_misses_per_sec.is_none())
        {
            lines.push(Note::info(tr::cache_misses_tip(), format!("{label}  –")));
        }
    }
}

/// Keep each application's own full shares in grouped mode. Summing its
/// processes instead would count pages shared within it multiple times.
fn totals(a: &Attribution, rows: &[TableRow], flat: bool) -> (usize, AppAttribution) {
    let mut applications = 0;
    let mut total = AppAttribution::default();
    for (app, ids) in super::contributors(&a.apps, rows, flat) {
        total.processes.extend_from_slice(ids);
        if let Some(app) = app {
            applications += 1;
            total.usage.add(&app.usage);
            total.private_commit += app.private_commit;
            total.inaccessible_processes += app.inaccessible_processes;
        } else {
            let p = &a.processes[ids[0]];
            total.usage.add(&p.usage);
            total.private_commit += p.private_commit;
            total.inaccessible_processes += usize::from(!p.accessible);
        }
    }
    (applications, total)
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let a = &view.memory.as_ref()?.attribution;
    let marks = cx.global::<Settings>().uncertainty_marks;
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (applications, total) =
                totals(a, view.filtered_for(super::Page::Memory), view.processes);
            let row = view.totals_header(applications, total.processes.len());
            // The scan cannot tell what would be freed by closing several
            // independent entries together.
            let released = match total.processes.as_slice() {
                [i] if view.processes => process_freed_as(&a.processes[*i], format_bytes),
                _ if applications == 1 => freed(&total, marks),
                _ => "–".to_string(),
            };
            app_cells(
                row,
                &total,
                released,
                view.mode,
                marks,
                view.device_memory.is_some(),
            )
            .when(view.show_cache_misses, |row| {
                cache_cells(row, misses(a, &total), view.cache_line_size)
            })
            .child(bar_cell(
                parts(&total.usage, view.mode, view.breakdown),
                px(8.),
            ))
        }
        TableRow::App(app) => {
            let app = a.apps.get(app)?;
            app_cells(
                view.app_row(i, app.into(), cx),
                app,
                freed(app, marks),
                view.mode,
                marks,
                view.device_memory.is_some(),
            )
            .when(view.show_cache_misses, |row| {
                cache_cells(row, misses(a, app), view.cache_line_size)
            })
            .child(bar_cell(
                parts(&app.usage, view.mode, view.breakdown),
                px(8.),
            ))
        }
        TableRow::Process { app, process } => {
            let p = a.processes.get(process)?;
            process_cells(
                view.process_row(i, p.into(), a.apps.get(app)?.into()),
                p,
                view.mode,
                view.device_memory.is_some(),
            )
            .when(view.show_cache_misses, |row| {
                cache_cells(row, p.cache_misses_per_sec, view.cache_line_size)
            })
            .child(bar_cell(parts(&p.usage, view.mode, view.breakdown), px(6.)))
        }
        // A memory scan lists only running processes.
        TableRow::Exited { .. } => return None,
    })
}

fn app_cells(
    row: RowCells,
    app: &AppAttribution,
    released: String,
    mode: SharedMode,
    marks: Option<Noticeable>,
    npu: bool,
) -> RowCells {
    let unknown_shared = app.inaccessible_processes == app.processes.len();
    let limited = app.inaccessible_processes > 0;
    row.child(cell(released).font_weight(FontWeight::SEMIBOLD))
        .child(cell(format_bytes(app.usage.private_total())))
        .child(cell(if unknown_shared {
            "–".to_string()
        } else {
            uncertain(
                at_least(app.usage.shared_total(mode), limited),
                fair_uncertain(marks, &app.usage, mode, app.usage.shared_total(mode)),
            )
        }))
        .child(cell(uncertain(
            at_least(app.total(mode), limited),
            fair_uncertain(marks, &app.usage, mode, app.total(mode)),
        )))
        .when(npu, |row| row.child(cell(format_bytes(app.usage.device))))
        .child(cell(format_bytes(app.private_commit)))
}

fn process_cells(row: RowCells, p: &ProcessAttribution, mode: SharedMode, npu: bool) -> RowCells {
    let limited = !p.accessible;
    row.child(cell(process_freed_as(p, format_bytes)))
        .child(cell(format_bytes(p.usage.private_total())))
        .child(cell(if limited {
            "–".to_string()
        } else {
            format_bytes(p.usage.shared_total(mode))
        }))
        .child(cell(at_least(p.usage.total(mode), limited)))
        .when(npu, |row| row.child(cell(format_bytes(p.usage.device))))
        .child(cell(format_bytes(p.private_commit)))
}

/// "Freed if closed" of an application, marked as a lower bound or uncertain.
pub(super) fn freed(app: &AppAttribution, marks: Option<Noticeable>) -> String {
    freed_as(app, marks, format_bytes)
}

/// [`freed`], the amount formatted by `format` (bytes, or a share of RAM).
pub(super) fn freed_as(
    app: &AppAttribution,
    marks: Option<Noticeable>,
    format: impl Fn(u64) -> String,
) -> String {
    uncertain(
        at_least_as(
            format(app.freed_if_closed()),
            app.inaccessible_processes > 0,
        ),
        freed_uncertain(marks, app),
    )
}

/// What ending only process `p` frees, formatted by `format`.
pub(super) fn process_freed_as(p: &ProcessAttribution, format: impl Fn(u64) -> String) -> String {
    at_least_as(format(p.freed_if_ended()), !p.accessible)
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
fn segment_styles(breakdown: Breakdown, npu: bool) -> Vec<(&'static str, u32)> {
    segments(&MemoryUse::default(), SharedMode::Fair, breakdown)
        .into_iter()
        .filter(|s| npu || s.label != tr::device_unmapped())
        .map(|s| (s.label, s.color))
        .collect()
}

fn parts(usage: &MemoryUse, mode: SharedMode, breakdown: Breakdown) -> Vec<Part> {
    segments(usage, mode, breakdown)
        .into_iter()
        .map(|s| Part {
            color: s.color,
            amount: s.bytes as f64,
        })
        .collect()
}

/// Bar segments for `usage`, starting with the most widely shared memory.
fn segments(usage: &MemoryUse, mode: SharedMode, breakdown: Breakdown) -> Vec<Segment> {
    let s = theme::SERIES;
    match breakdown {
        Breakdown::Sharing => vec![
            Segment {
                label: tr::shared_with_other_apps(),
                color: s[2],
                bytes: usage.shared_with_other_apps.get(mode),
                marked: false,
            },
            Segment {
                label: tr::shared_sharers_unknown(),
                color: theme::track(),
                bytes: usage.shared_unknown.get(mode),
                marked: false,
            },
            Segment {
                label: tr::shared_within_the_app(),
                color: s[1],
                bytes: usage.shared_within_app.get(mode),
                marked: false,
            },
            device_segment(usage),
            Segment {
                label: tr::private(),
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
                kind(PageKind::Code, tr::code_exe_dll(), s[5]),
                kind(PageKind::ImageData, tr::exe_dll_data(), s[6]),
                kind(PageKind::Mapped, tr::mapped_files_shared_memory(), s[3]),
                kind(PageKind::Jit, tr::jit_code(), s[4]),
                kind(PageKind::PrivateData, tr::private_data_heap_stacks(), s[0]),
                Segment {
                    // Unreadable processes, or classification off in Settings.
                    label: tr::private_not_classified(),
                    color: theme::track(),
                    bytes: usage.private_unclassified,
                    marked: false,
                },
                device_segment(usage),
            ]
        }
    }
}

/// GPU and NPU memory in no working set: in the totals, in neither breakdown of the
/// scan.
fn device_segment(usage: &MemoryUse) -> Segment {
    Segment {
        label: tr::device_unmapped(),
        color: theme::GRAPHICS_MEMORY,
        bytes: usage.device_unmapped,
        marked: false,
    }
}

/// A full-width bar with a legend row per segment.
fn segments_detail(segments: &[Segment], total: u64) -> Div {
    let parts: Vec<_> = segments
        .iter()
        .map(|s| {
            (
                s.label,
                Part {
                    color: s.color,
                    amount: s.bytes as f64,
                },
                uncertain(format_bytes(s.bytes), s.marked),
            )
        })
        .collect();
    breakdown_detail(&parts, total as f64)
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let memory = view.memory.as_ref()?;
    let a = &memory.attribution;
    let app = memory.app(key)?;
    let mode = view.mode;
    let marks = cx.global::<Settings>().uncertainty_marks;
    let mut processes: Vec<_> = app.processes.iter().map(|&i| &a.processes[i]).collect();
    processes.sort_by_key(|p| std::cmp::Reverse(p.usage.total(mode)));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);

    let process_rows = processes.iter().take(DETAIL_PROCESSES).map(|p| {
        small_row(
            process_label(&(*p).into()),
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
        if [tr::shared_with_other_apps(), tr::shared_within_the_app()].contains(&s.label) {
            s.marked = marks.is_some_and(|m| m.uncertain(inferred.min(s.bytes), s.bytes));
        }
    }
    let uncertain_values = freed_uncertain(marks, app)
        || fair_uncertain(marks, &app.usage, mode, total)
        || sharing_segments.iter().any(|s| s.marked);
    Some(
        crate::components::widgets::panel()
            .child(app_header(
                &app.name,
                app.kind,
                app.processes.len(),
                app.path.as_deref(),
                &app.services,
            ))
            .when(app.inaccessible_processes > 0, |d| {
                d.child(muted(tr::unreadable_app_processes(
                    app.inaccessible_processes,
                )))
            })
            .child(
                big_numbers()
                    .child(big_number(tr::freed_if_closed(), freed(app, marks)))
                    .child(big_number(
                        match mode {
                            SharedMode::Fair => tr::total_fair(),
                            SharedMode::Full => tr::total_full(),
                        },
                        uncertain(
                            at_least(total, limited),
                            fair_uncertain(marks, &app.usage, mode, total),
                        ),
                    )),
            )
            .when(view.cache_column_visible(), |d| {
                cache_details(d, view, misses(a, app))
            })
            .child(heading(tr::by_sharing()))
            .child(segments_detail(&sharing_segments, total))
            .when(uncertain_values, |d| d.child(muted(tr::uncertain_note())))
            .when(app.usage.device > 0, |d| {
                d.child(kv(tr::gpu_npu_memory(), format_bytes(app.usage.device)))
                    .child(muted(tr::device_memory_note(format_bytes(
                        app.usage.device_unmapped,
                    ))))
            })
            .child(heading(tr::by_content()))
            .child(segments_detail(
                &segments(&app.usage, mode, Breakdown::Content),
                total,
            ))
            .child(heading(tr::private_commit()))
            .child(segments_detail(
                &[
                    Segment {
                        label: tr::in_ram_private_working_set(),
                        color: theme::SERIES[0],
                        bytes: app.usage.private_total(),
                        marked: false,
                    },
                    Segment {
                        label: tr::not_in_working_set(),
                        color: theme::track(),
                        bytes: app.commit_not_resident(),
                        marked: false,
                    },
                ],
                // Not `private_commit`: the working set can briefly exceed it.
                app.usage.private_total() + app.commit_not_resident(),
            ))
            .child(muted(tr::commit_tip()))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [tr::private(), tr::shared(), tr::total()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .child(heading(tr::biggest_mapped_files()))
            .child(small_header(
                tr::file(),
                [tr::resident(), tr::procs(), tr::app_share()],
            ))
            .children(module_rows)
            .child(muted(tr::resident_note())),
    )
}

/// Formats `bytes`, marked as a lower bound when some processes could not be read
/// and their shared pages are missing.
fn at_least(bytes: u64, incomplete: bool) -> String {
    at_least_as(format_bytes(bytes), incomplete)
}

/// `amount` marked "≥" when it is a lower bound.
fn at_least_as(amount: String, incomplete: bool) -> String {
    if incomplete {
        format!("≥ {amount}")
    } else {
        amount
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_link_requires_a_known_image_and_the_same_process_instance() {
        let id = rwpi_data::model::process_map::ProcessId {
            pid: 7,
            create_time: 123,
        };
        let session = CounterSession {
            id: 5,
            name: Some("RWPI-Cache-7-123-0".into()),
            controller: Some(id),
        };
        let scan = |name: &str, create_time| {
            MemoryData::new(std::sync::Arc::new(Attribution {
                processes: vec![ProcessAttribution {
                    pid: 7,
                    create_time,
                    name: name.into(),
                    ..Default::default()
                }],
                ..Default::default()
            }))
        };
        let current = scan("rwpi-service.exe", 123);
        assert!(controller(&current, &session).is_some());
        assert!(controller(&scan("rwpi.exe", 124), &session).is_none());
        assert!(controller(&scan("unrelated.exe", 123), &session).is_none());
        assert!(controller(
            &current,
            &CounterSession {
                controller: None,
                ..session
            }
        )
        .is_none());
    }

    #[test]
    fn totals_use_group_full_shares_and_only_listed_processes() {
        let mut a = Attribution::default();
        let mut usage = MemoryUse::default();
        usage.shared_within_app.full = 4096;
        usage.shared_within_app.fair = 2048;
        let p = ProcessAttribution {
            usage,
            accessible: true,
            private_commit: 1024,
            ..Default::default()
        };
        a.processes = vec![p.clone(), p];
        usage.shared_within_app.fair = 4096;
        a.apps.push(AppAttribution {
            usage,
            processes: vec![0, 1],
            private_commit: 2048,
            ..Default::default()
        });
        let rows = [TableRow::App(0), TableRow::Process { app: 0, process: 1 }];
        let (count, group) = totals(&a, &rows, false);
        assert_eq!((count, group.processes.len()), (1, 2));
        assert_eq!(group.total(SharedMode::Full), 4096);
        assert_eq!(group.total(SharedMode::Fair), 4096);
        assert_eq!(group.private_commit, 2048);
        let (_, process) = totals(&a, &rows[1..], true);
        assert_eq!(process.processes, [1]);
        assert_eq!(process.total(SharedMode::Full), 4096);
        assert_eq!(process.total(SharedMode::Fair), 2048);
        assert_eq!(process.private_commit, 1024);
    }

    #[test]
    fn traffic_uses_decimal_megabytes_and_preserves_missing_samples() {
        assert_eq!(traffic(Some(1_000_000), Some(64)), "64.00");
        assert_eq!(traffic(Some(1_250_000), Some(128)), "160.00");
        assert_eq!(traffic(Some(0), Some(64)), "0.00");
        assert_eq!(traffic(None, Some(64)), "–");
        assert_eq!(traffic(Some(100), None), "–");
    }

    #[test]
    fn cache_misses_sort_and_total_observed_processes_once() {
        let process = |rate| ProcessAttribution {
            cache_misses_per_sec: rate,
            ..Default::default()
        };
        let app = |processes| AppAttribution {
            processes,
            ..Default::default()
        };
        let a = Attribution {
            processes: vec![
                process(Some(6)),
                process(Some(10)),
                process(None),
                process(Some(12)),
                process(Some(0)),
            ],
            apps: vec![app(vec![0, 1, 2]), app(vec![3]), app(vec![4])],
            ..Default::default()
        };
        let source = Source {
            a: &a,
            mode: SharedMode::Fair,
        };
        assert_eq!(
            source.compare_apps(0, 1, Column::CacheMisses),
            Ordering::Greater
        );
        assert_eq!(
            source.compare_processes(0, 1, Column::CacheMisses),
            Ordering::Less
        );
        assert_eq!(
            source.compare_apps(0, 1, Column::MemoryTraffic),
            Ordering::Greater
        );
        assert_eq!(
            source.compare_processes(0, 1, Column::MemoryTraffic),
            Ordering::Less
        );
        assert_eq!(misses(&a, &app(vec![2])), None);
        assert_eq!(misses(&a, &a.apps[2]), Some(0));
        let rows = [TableRow::App(0), TableRow::Process { app: 0, process: 1 }];
        assert_eq!(misses(&a, &totals(&a, &rows, false).1), Some(16));
        assert_eq!(misses(&a, &totals(&a, &rows[1..], true).1), Some(10));
        for enabled in [false, true] {
            assert_eq!(
                columns(SharedMode::Fair, None, enabled, false)
                    .iter()
                    .any(|c| c.column == Column::CacheMisses),
                enabled
            );
            for since_clear in [false, true] {
                let specs = columns(SharedMode::Fair, None, enabled, since_clear);
                assert_eq!(
                    specs
                        .iter()
                        .find(|s| s.column == Column::MemoryTraffic)
                        .map(|s| s.label),
                    enabled.then(|| traffic_label(since_clear))
                );
            }
            let period = columns(SharedMode::Fair, None, enabled, true);
            assert_eq!(
                period
                    .iter()
                    .find(|c| c.column == Column::CacheMisses)
                    .map(|c| c.label),
                enabled.then(tr::cache_total)
            );
            assert_eq!(period[1].tooltip, Some(tr::memory_peaks()));
        }
    }

    #[test]
    fn device_memory_is_listed_only_where_counted() {
        for breakdown in [Breakdown::Sharing, Breakdown::Content] {
            let labels = |npu| -> Vec<&str> {
                segment_styles(breakdown, npu)
                    .into_iter()
                    .map(|(label, _)| label)
                    .collect()
            };
            assert!(!labels(false).contains(&tr::device_unmapped()));
            assert!(labels(true).contains(&tr::device_unmapped()));
        }
        let has = |npu: bool| {
            columns(SharedMode::Fair, npu.then_some("NPU"), false, false)
                .iter()
                .any(|c| c.column == Column::DeviceMemory)
        };
        assert!(!has(false) && has(true));
    }
}
