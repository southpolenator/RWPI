//! Memory page: private memory plus a share of shared pages, broken down by how
//! pages are shared or by what they contain.

use std::cmp::Ordering;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::attribution::{
    AppAttribution, Attribution, MemoryUse, Noticeable, PageKind, ProcessAttribution, SharedMode,
};
use rwpi_data::model::memory::format_bytes;

use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, labeled_toggle,
    legend, process_label, process_row, small_header, small_row, table_rows, AppIdentity,
    ApplicationsView, Column, ColumnSpec, Part, ProcessIdentity, Rows, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, kv, muted, segment},
    settings::Settings,
    theme,
};

const DETAIL_MODULES: usize = 10;

const COL_BYTES: f32 = 88.;
const COL_SHARED: f32 = 104.;
const COL_COMMIT: f32 = 116.;

pub(super) const FREED_TOOLTIP: &str = "Freed if closed: memory released when every \
                                        process of the application exits (private pages, \
                                        pages no other application uses, and GPU and NPU \
                                        memory in no working set). * marks values that \
                                        could be noticeably off because the sharers of \
                                        some shared memory are inferred, or some GPU or \
                                        NPU memory may be counted already (thresholds in \
                                        Settings). For a process: memory released if only \
                                        it exits.";

const DEVICE_TOOLTIP: &str = "RAM held for the application's GPU or NPU work \
                              (textures, models, buffers), as the graphics kernel \
                              reports it (as administrator: shared allocations split \
                              between their users). Part of it is mapped into its \
                              processes and is in their shared memory; the part that \
                              cannot be is added to Freed and Total.";

const DEVICE_UNMAPPED: &str = "GPU & NPU, in no working set";

const SHARED_WITH_OTHERS: &str = "Shared with other apps";
const SHARED_WITHIN_APP: &str = "Shared within the app";

/// Explains the "*" mark on uncertain values.
const UNCERTAIN_NOTE: &str = "* Could be noticeably off (thresholds in Settings): it \
                              includes shared memory (sections without a file) whose \
                              sharers Windows does not name; they are inferred by matching \
                              views of the same size (and contents, see Settings) in \
                              other processes. Or it includes GPU or NPU memory, of which only \
                              the part that cannot be in the working sets is counted, so \
                              more of it may be outside them.";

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
            Column::Private => a.usage.private_total().cmp(&b.usage.private_total()),
            Column::Shared => a.usage.shared_total(mode).cmp(&b.usage.shared_total(mode)),
            Column::Commit => a.private_commit.cmp(&b.private_commit),
            Column::DeviceMemory => a.usage.device.cmp(&b.usage.device),
            _ => a.usage.total(mode).cmp(&b.usage.total(mode)),
        }
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let memory = view.memory.as_ref()?;
    let source = Source {
        a: &memory.attribution,
        mode: view.mode,
    };
    Some(table_rows(
        &source,
        view.filter,
        sort,
        &view.expanded,
        selected,
    ))
}

/// The columns; GPU and NPU memory only where it is counted, labelled `device`
/// ("GPU & NPU", "NPU").
pub(super) fn columns(mode: SharedMode, device: Option<&'static str>) -> Vec<ColumnSpec> {
    let mut columns = vec![
        super::col(Column::Processes, "Proc.", super::COL_PROCESSES),
        super::col(Column::Freed, "Freed", COL_BYTES).tip(FREED_TOOLTIP),
        super::col(Column::Private, "Private", COL_BYTES),
        super::col(
            Column::Shared,
            match mode {
                SharedMode::Fair => "Shared (fair)",
                SharedMode::Full => "Shared (full)",
            },
            COL_SHARED,
        ),
        super::col(Column::Total, "Total", COL_BYTES),
    ];
    if let Some(label) = device {
        columns.push(super::col(Column::DeviceMemory, label, COL_BYTES).tip(DEVICE_TOOLTIP));
    }
    columns.push(super::col(Column::Commit, "Private commit", COL_COMMIT));
    columns
}

/// "Shared pages" and "Bars" toggles.
pub(super) fn controls(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> [Div; 2] {
    let mode = |mode: SharedMode, label: &'static str| {
        segment(("mode", mode as usize), label, view.mode == mode).on_click(cx.listener(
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
            view.breakdown == breakdown,
        )
        .on_click(cx.listener(move |this, _, _, cx| {
            this.breakdown = breakdown;
            cx.notify();
        }))
    };
    [
        labeled_toggle(
            "Shared pages",
            [
                mode(SharedMode::Fair, "Split fairly"),
                mode(SharedMode::Full, "Charge fully"),
            ],
        ),
        labeled_toggle(
            "Bars",
            [
                breakdown(Breakdown::Sharing, "By sharing"),
                breakdown(Breakdown::Content, "By content"),
            ],
        ),
    ]
}

/// Refresh row, scan summary, access notice and bar legend.
pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let Some(memory) = &view.memory else {
        return Vec::new();
    };
    let a = &memory.attribution;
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
    let mut lines = vec![view.refresh_row(cx), summary];
    if a.inaccessible_processes > 0 {
        lines.push(view.access_notice(a, cx));
    }
    lines.push(legend(&segment_styles(
        view.breakdown,
        view.device_memory.is_some(),
    )));
    lines
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let a = &view.memory.as_ref()?.attribution;
    let marks = cx.global::<Settings>().uncertainty_marks;
    Some(match row {
        TableRow::App(app) => {
            let app = a.apps.get(app)?;
            app_cells(
                view.app_row(i, app.into(), cx),
                app,
                view.mode,
                marks,
                view.device_memory.is_some(),
            )
            .child(bar_cell(composition_bar(
                &parts(&app.usage, view.mode, view.breakdown),
                px(8.),
            )))
            .into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = a.processes.get(process)?;
            process_cells(
                process_row(i, p.into(), Some(&a.apps.get(app)?.image)),
                p,
                view.mode,
                view.device_memory.is_some(),
            )
            .child(bar_cell(composition_bar(
                &parts(&p.usage, view.mode, view.breakdown),
                px(6.),
            )))
            .into_any_element()
        }
        // A memory scan lists only running processes.
        TableRow::Exited { .. } => return None,
    })
}

fn app_cells(
    row: Stateful<Div>,
    app: &AppAttribution,
    mode: SharedMode,
    marks: Option<Noticeable>,
    npu: bool,
) -> Stateful<Div> {
    let unknown_shared = app.inaccessible_processes == app.processes.len();
    let limited = app.inaccessible_processes > 0;
    row.child(cell(COL_BYTES, freed(app, marks)).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_BYTES, format_bytes(app.usage.private_total())))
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
        .when(npu, |row| {
            row.child(cell(COL_BYTES, format_bytes(app.usage.device)))
        })
        .child(cell(COL_COMMIT, format_bytes(app.private_commit)))
}

fn process_cells(
    row: Stateful<Div>,
    p: &ProcessAttribution,
    mode: SharedMode,
    npu: bool,
) -> Stateful<Div> {
    let limited = !p.accessible;
    row.child(cell(COL_BYTES, process_freed_as(p, format_bytes)))
        .child(cell(COL_BYTES, format_bytes(p.usage.private_total())))
        .child(cell(
            COL_SHARED,
            if limited {
                "–".to_string()
            } else {
                format_bytes(p.usage.shared_total(mode))
            },
        ))
        .child(cell(COL_BYTES, at_least(p.usage.total(mode), limited)))
        .when(npu, |row| {
            row.child(cell(COL_BYTES, format_bytes(p.usage.device)))
        })
        .child(cell(COL_COMMIT, format_bytes(p.private_commit)))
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
        .filter(|s| npu || s.label != DEVICE_UNMAPPED)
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
            device_segment(usage),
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
                device_segment(usage),
            ]
        }
    }
}

/// GPU and NPU memory in no working set: in the totals, in neither breakdown of the
/// scan.
fn device_segment(usage: &MemoryUse) -> Segment {
    Segment {
        label: DEVICE_UNMAPPED,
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
        if [SHARED_WITH_OTHERS, SHARED_WITHIN_APP].contains(&s.label) {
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
                    .child(big_number("Freed if closed", freed(app, marks)))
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
            .child(segments_detail(&sharing_segments, total))
            .when(uncertain_values, |d| d.child(muted(UNCERTAIN_NOTE)))
            .when(app.usage.device > 0, |d| {
                d.child(kv("GPU & NPU memory", format_bytes(app.usage.device)))
                    .child(muted(format!(
                        "RAM held for the application's GPU or NPU work. The part mapped \
                         into its processes is in their shared memory above; the rest, at \
                         least {}, is held for the device only, which the scan cannot see, \
                         and is added to the totals.",
                        format_bytes(app.usage.device_unmapped)
                    )))
            })
            .child(heading("By content"))
            .child(segments_detail(
                &segments(&app.usage, mode, Breakdown::Content),
                total,
            ))
            .child(heading("Private commit"))
            .child(segments_detail(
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
                 Windows does not report the split. See the RAM view for page file use.",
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
    fn device_memory_is_listed_only_where_counted() {
        for breakdown in [Breakdown::Sharing, Breakdown::Content] {
            let labels = |npu| -> Vec<&str> {
                segment_styles(breakdown, npu)
                    .into_iter()
                    .map(|(label, _)| label)
                    .collect()
            };
            assert!(!labels(false).contains(&DEVICE_UNMAPPED));
            assert!(labels(true).contains(&DEVICE_UNMAPPED));
        }
        let has = |npu: bool| {
            columns(SharedMode::Fair, npu.then_some("NPU"))
                .iter()
                .any(|c| c.column == Column::DeviceMemory)
        };
        assert!(!has(false) && has(true));
    }
}
