//! CPU page: processor time per application and what makes the kernel work for
//! it (context switches, page faults, I/O); the detail panel inspects an
//! application's kernel time down to its busiest threads.

use std::cmp::Ordering;

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_collectors::app_cpu::INSPECTED_THREADS;
use rwpi_core::app_cpu::{
    format_cpu_time, format_rate, format_share, thread_state, AppCpu, AppsCpu, CpuUse, ProcessCpu,
    ThreadCpu,
};
use rwpi_core::apps::AppKind;
use rwpi_core::cpu::format_count;
use rwpi_core::cpu_period::format_period;

use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row,
    labeled_toggle, legend, process_label, process_row, small_header, small_row, table_rows,
    AppIdentity, ApplicationsView, Column, ColumnSpec, Part, Period, ProcessIdentity, Rows, Sort,
    TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::{
        tooltip,
        widgets::{heading, kv, muted, segment, segmented},
    },
    theme,
};

const COL_SHARE: f32 = 72.;
const COL_COUNT: f32 = 72.;
const COL_RATE: f32 = 88.;
const COL_TIME: f32 = 88.;

/// As in the CPU view.
const KERNEL_COLOR: u32 = theme::SERIES[1];
const USER_COLOR: u32 = theme::SERIES[0];

pub(super) const CPU_TOOLTIP: &str = "Share of all logical processors' time over the last \
                                      update, user mode and kernel together; a thread \
                                      busy all the time on 8 logical processors is 12.5%.";
const KERNEL_TOOLTIP: &str = "The part of CPU spent in the kernel on the application's \
                              behalf: system calls (I/O, waits), page faults, context \
                              switches. Select an application to see what drives it.";
const SWITCHES_TOOLTIP: &str = "Context switches per second: how often its threads were \
                                switched in, after a wait, I/O or preemption. Each one \
                                costs kernel time.";
const FAULTS_TOOLTIP: &str = "Page faults per second, soft and hard: the kernel mapping \
                              memory in. Hard faults read from disk.";
const IO_TOOLTIP: &str = "I/O operations per second: reads, writes and other I/O (device \
                          and file controls). Each is a system call.";
const TIME_TOOLTIP: &str = "Processor time used since the processes started.";

/// The CPU sample as a table.
pub(super) struct Source<'a> {
    pub(super) cpu: &'a AppsCpu,
}

/// Compares two uses by `column`, smallest first.
fn compare(a: &CpuUse, b: &CpuUse, column: Column) -> Ordering {
    match column {
        Column::Kernel => a.kernel.total_cmp(&b.kernel),
        Column::Threads => a.threads.cmp(&b.threads),
        Column::Handles => a.handles.cmp(&b.handles),
        Column::Switches => a.context_switches.total_cmp(&b.context_switches),
        Column::Faults => a.page_faults.total_cmp(&b.page_faults),
        Column::Io => a.io().total_cmp(&b.io()),
        Column::CpuTime => a.cpu_time.cmp(&b.cpu_time),
        _ => a.total().total_cmp(&b.total()),
    }
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.cpu.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.cpu.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.cpu.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (a, b) = (&self.cpu.apps[a], &self.cpu.apps[b]);
        match column {
            Column::Processes => a.processes.len().cmp(&b.processes.len()),
            column => compare(&a.usage, &b.usage, column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        compare(
            &self.cpu.processes[a].usage,
            &self.cpu.processes[b].usage,
            column,
        )
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let cpu = view.cpu.as_ref()?;
    Some(table_rows(
        &Source { cpu },
        view.filter,
        sort,
        &view.expanded,
        selected,
    ))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Cpu, "CPU", COL_SHARE).tip(CPU_TOOLTIP),
        col(Column::Kernel, "Kernel", COL_SHARE).tip(KERNEL_TOOLTIP),
        col(Column::Threads, "Threads", COL_COUNT),
        col(Column::Handles, "Handles", COL_COUNT),
        col(Column::Switches, "Switches/s", COL_RATE).tip(SWITCHES_TOOLTIP),
        col(Column::Faults, "Faults/s", COL_RATE).tip(FAULTS_TOOLTIP),
        col(Column::Io, "I/O/s", COL_COUNT).tip(IO_TOOLTIP),
        col(Column::CpuTime, "CPU time", COL_TIME).tip(TIME_TOOLTIP),
    ]
}

/// "Period: Last refresh / Since clear", and Clear while adding up.
pub(super) fn controls(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    let option = |period: Period, label: &'static str| {
        segment(("period", period as usize), label, view.period == period)
            .on_click(cx.listener(move |this, _, _, cx| this.set_period(period, cx)))
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(labeled_toggle(
            "Period",
            [
                option(Period::LastRefresh, "Last refresh"),
                option(Period::SinceClear, "Since clear"),
            ],
        ))
        .when(view.period == Period::SinceClear, |d| {
            d.child(segmented([segment("clear", "Clear", false)
                .tooltip(tooltip::text("Start adding up again from now"))
                .on_click(cx.listener(|this, _, _, cx| this.clear(cx)))]))
        })
}

/// How busy the processors were and how much of it no process was charged for.
pub(super) fn system_line(cpu: &AppsCpu) -> Div {
    let processes = cpu.processes_total();
    let unattributed = if cpu.exit_events {
        "rounding"
    } else {
        "processes that started and exited between updates, and rounding"
    };
    muted(format!(
        "Processors {} busy: processes {} (kernel {}), interrupts {}, DPCs {} (drivers' \
         work, charged to no process), not attributed {} ({unattributed})",
        format_share(cpu.system.busy),
        format_share(processes.total()),
        format_share(processes.kernel),
        format_share(cpu.system.interrupt),
        format_share(cpu.system.dpc),
        format_share(cpu.system.unattributed),
    ))
}

/// Unattributed processor time worth a notice: more than rounding.
const NOTICEABLY_UNATTRIBUTED: f64 = 0.01;

/// Says that processes which started and exited between updates were missed,
/// and how to count them, when they used a noticeable share.
pub(super) fn unattributed_notice(
    view: &ApplicationsView,
    cpu: &AppsCpu,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    (!cpu.exit_events && !view.elevated && cpu.system.unattributed >= NOTICEABLY_UNATTRIBUTED).then(
        || {
            view.restart_notice(
                format!(
                    "{} of processor time went to no listed process: most likely to \
                     processes that started and exited between two updates, which \
                     Windows reports only to administrators. ",
                    format_share(cpu.system.unattributed)
                ),
                "to count them in their applications.",
                cx,
            )
        },
    )
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let Some(cpu) = &view.cpu else {
        return Vec::new();
    };
    let count = |kind: AppKind| cpu.apps.iter().filter(|app| app.kind == kind).count();
    let total = cpu.processes_total();
    let mut legend_items = vec![("Kernel", KERNEL_COLOR), ("User mode", USER_COLOR)];
    if cpu.exit_events {
        legend_items.push(("Exited, not split (estimated)", ESTIMATED_COLOR));
    }
    let mut lines = vec![
        view.refresh_row(cx),
        muted(format!(
            "{} apps · {} services · {} Windows · {} kernel · {} processes · {} threads · \
             {} handles · CPU over the {} since the refresh before",
            count(AppKind::Application),
            count(AppKind::Service),
            count(AppKind::Windows),
            count(AppKind::Kernel),
            cpu.processes.iter().filter(|p| p.exit.is_none()).count(),
            format_count(u64::from(total.threads)),
            format_count(u64::from(total.handles)),
            format_period(cpu.interval),
        )),
        system_line(cpu),
    ];
    lines.extend(unattributed_notice(view, cpu, cx));
    lines.push(legend(&legend_items));
    lines
}

/// Processor time of exited processes known only from cycles.
const ESTIMATED_COLOR: u32 = theme::TRACK;

fn parts(usage: &CpuUse) -> [Part; 3] {
    [
        Part {
            color: KERNEL_COLOR,
            amount: usage.kernel,
        },
        Part {
            color: USER_COLOR,
            amount: usage.user,
        },
        Part {
            color: ESTIMATED_COLOR,
            amount: usage.estimated,
        },
    ]
}

fn cells(row: Stateful<Div>, usage: &CpuUse, height: f32) -> Stateful<Div> {
    row.child(cell(COL_SHARE, format_share(usage.total())).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_SHARE, format_share(usage.kernel)))
        .child(cell(COL_COUNT, format_count(u64::from(usage.threads))))
        .child(cell(COL_COUNT, format_count(u64::from(usage.handles))))
        .child(cell(COL_RATE, format_rate(usage.context_switches)))
        .child(cell(COL_RATE, format_rate(usage.page_faults)))
        .child(cell(COL_COUNT, format_rate(usage.io())))
        .child(cell(COL_TIME, format_cpu_time(usage.cpu_time)))
        .child(bar_cell(composition_bar(&parts(usage), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let cpu = view.cpu.as_ref()?;
    Some(match row {
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            cells(view.app_row(i, app.into(), cx), &app.usage, 8.).into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            // The name takes the process-count column too.
            cells(row, &p.usage, 6.).into_any_element()
        }
        TableRow::Exited { app } => {
            let (images, usage) = exited_of(cpu, cpu.apps.get(app)?);
            cells(exited_row(i, &images), &usage, 6.).into_any_element()
        }
    })
}

/// How many of an application's processes exited recently and that their
/// processor time until then is included.
fn exited_note(cpu: &AppsCpu, app: &AppCpu) -> Option<Div> {
    let exited: Vec<_> = app
        .processes
        .iter()
        .filter_map(|&i| cpu.processes[i].exit)
        .collect();
    if exited.is_empty() {
        return None;
    }
    let estimated = exited.iter().filter(|e| e.estimated).count();
    let mut text = match exited.len() {
        1 => "1 process exited in the last 10 seconds".to_string(),
        n => format!("{n} processes exited in the last 10 seconds"),
    };
    text.push_str("; their processor time until they exited is included.");
    if estimated > 0 {
        text.push_str(&format!(
            " {estimated} of them were gone before they could be opened: their time is \
             estimated from cycles and not split into kernel and user mode."
        ));
    }
    Some(muted(text))
}

/// Image names and combined use of an application's exited processes.
pub(super) fn exited_of<'a>(cpu: &'a AppsCpu, app: &AppCpu) -> (Vec<&'a str>, CpuUse) {
    let mut usage = CpuUse::default();
    let mut images = Vec::new();
    for p in app.processes.iter().map(|&i| &cpu.processes[i]) {
        if p.exit.is_some() {
            usage.add(&p.usage);
            images.push(p.name.as_str());
        }
    }
    (images, usage)
}

/// A thread's label in the detail panel: its name, else its start module.
fn thread_label(t: &ThreadCpu) -> String {
    match (&t.name, &t.start) {
        (Some(name), _) => name.clone(),
        (None, Some(start)) => start.clone(),
        (None, None) => format!("Thread {}", t.tid),
    }
}

fn thread_tooltip(p: &ProcessCpu, t: &ThreadCpu) -> String {
    format!(
        "{} · PID {} · TID {}\nName: {}\nStarts in: {}\nState: {}\nPriority: {}\n\
         User {}, kernel {}, {} context switches/s",
        p.name,
        p.pid,
        t.tid,
        t.name.as_deref().unwrap_or("none"),
        t.start.as_deref().unwrap_or("unknown"),
        thread_state(t.state, t.wait_reason),
        t.priority,
        format_share(t.user),
        format_share(t.kernel),
        format_rate(t.context_switches),
    )
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let cpu = view.cpu.as_ref()?;
    let app = cpu.app(key)?;
    let usage = &app.usage;

    let mut processes: Vec<&ProcessCpu> =
        app.processes.iter().map(|&i| &cpu.processes[i]).collect();
    processes.sort_by(|a, b| b.usage.total().total_cmp(&a.usage.total()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|p| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_share(p.usage.total()),
                    format_share(p.usage.kernel),
                    format_rate(p.usage.context_switches),
                ],
            )
        })
        .collect();

    let mut threads: Vec<(&ProcessCpu, &ThreadCpu)> = processes
        .iter()
        .flat_map(|p| p.threads.iter().map(move |t| (*p, t)))
        .collect();
    threads.sort_by(|a, b| b.1.total().total_cmp(&a.1.total()));
    threads.truncate(INSPECTED_THREADS);
    let unresolved = threads
        .iter()
        .any(|(_, t)| t.name.is_none() && t.start.is_none());
    let thread_rows = threads.iter().enumerate().map(|(n, (p, t))| {
        div()
            .id(("thread", n))
            .tooltip(tooltip::text(thread_tooltip(p, t)))
            .child(small_row(
                format!("{} · {}", thread_label(t), t.tid),
                [
                    format_share(t.total()),
                    format_share(t.kernel),
                    format_rate(t.context_switches),
                ],
            ))
    });

    let kernel_part = usage.kernel_part().map_or_else(
        || "–".into(),
        |part| format!("{:.0}% of its CPU", part * 100.),
    );
    let share = |label: &'static str, color: u32, amount: f64| {
        (label, Part { color, amount }, format_share(amount))
    };
    let thread_note: Option<Div> = match (view.elevated, app.kind) {
        (false, AppKind::Kernel) => Some(
            view.restart_notice(
                "Kernel threads start in a driver, which Windows names only to \
             administrators. "
                    .into(),
                "to see which drivers' threads run.",
                cx,
            ),
        ),
        (false, _) if unresolved => Some(muted(
            "Threads of other users' and protected processes cannot be opened, so \
             their names and start modules are unknown without administrator rights.",
        )),
        _ => None,
    };
    Some(
        crate::components::widgets::panel()
            .child(app_header(
                &app.name,
                app.kind,
                app.processes.len(),
                app.path.as_deref(),
                &app.services,
            ))
            .child(
                div()
                    .flex()
                    .gap_8()
                    .child(big_number("CPU", format_share(usage.total())))
                    .child(big_number("Kernel", format_share(usage.kernel)))
                    .child(big_number("CPU time", format_cpu_time(usage.cpu_time))),
            )
            .child(heading("Kernel and user mode"))
            .child(breakdown_detail(
                &[
                    Some(share("Kernel", KERNEL_COLOR, usage.kernel)),
                    Some(share("User mode", USER_COLOR, usage.user)),
                    // Only processes known just from their exit event have it.
                    (usage.estimated > 0.).then(|| {
                        share(
                            "Exited, not split (estimated)",
                            ESTIMATED_COLOR,
                            usage.estimated,
                        )
                    }),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
                usage.total(),
            ))
            .child(muted(format!("Kernel: {kernel_part}.")))
            .children(exited_note(cpu, app))
            .child(heading("What the kernel does for it"))
            .child(kv(
                "Context switches/s",
                format_rate(usage.context_switches),
            ))
            .child(kv(
                "Page faults/s",
                format!(
                    "{} ({} hard)",
                    format_rate(usage.page_faults),
                    format_rate(usage.hard_faults)
                ),
            ))
            .child(kv("I/O operations/s", format_rate(usage.io())))
            .child(muted(format!(
                "Reads {}, writes {}, other {} (device and file controls) per second.",
                format_rate(usage.reads),
                format_rate(usage.writes),
                format_rate(usage.other_io),
            )))
            .child(kv("Threads", format_count(u64::from(usage.threads))))
            .child(kv("Handles", format_count(u64::from(usage.handles))))
            .child(muted(
                "Kernel time is Windows working for the application: system calls \
                 (file and network I/O, waiting on and waking other threads), page \
                 faults and the context switches they cause. Rates well above similar \
                 applications' point to the cause; the threads below show where. \
                 Interrupts and DPCs are drivers' work, charged to no process (see the \
                 summary above the table).",
            ))
            .child(heading("Processes"))
            .child(small_header("Process", ["CPU", "Kernel", "Switch/s"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .child(heading("Busiest threads"))
            .child(small_header("Thread · TID", ["CPU", "Kernel", "Switch/s"]))
            .children(thread_rows)
            .when(threads.is_empty(), |d| {
                d.child(muted("No thread ran during the last update."))
            })
            .child(muted(
                "Named by the program, else by the module the thread started in. \
                 Hover for its state; a thread waiting on page-ins, locks or I/O \
                 shows why it spends time in the kernel.",
            ))
            .children(thread_note),
    )
}
