//! CPU page: processor time per application and what makes the kernel work for
//! it (context switches, page faults, I/O); the detail panel inspects an
//! application's kernel time down to its busiest threads.

use crate::i18n as tr;
use std::cmp::Ordering;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use rwpi_data::collectors::app_cpu::INSPECTED_THREADS;
use rwpi_data::model::app_cpu::{
    format_cpu_time, format_rate, format_share, thread_state, AppCpu, AppsCpu, CpuUse, ProcessCpu,
    ThreadCpu,
};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::cpu_period::format_period;

use super::Note;
use super::{
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, exited_row,
    process_label, small_header, small_row, AppIdentity, ApplicationsView, Column, ColumnSpec,
    Part, ProcessIdentity, RowCells, Rows, TableRow, TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::{
        tooltip,
        widgets::{heading, kv, muted},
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
        Column::HardFaults => a.hard_faults.total_cmp(&b.hard_faults),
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    let cpu = view.cpu.as_ref()?;
    Some(view.table_rows(&Source { cpu }))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Cpu, "CPU", COL_SHARE).tip(tr::cpu_tip()),
        col(Column::Kernel, tr::kernel(), COL_SHARE).tip(tr::kernel_time_tip()),
        col(Column::Threads, tr::threads(), COL_COUNT),
        col(Column::Handles, tr::handles(), COL_COUNT),
        col(Column::Switches, tr::switches_s(), COL_RATE).tip(tr::switches_tip()),
        col(Column::Faults, tr::faults_s(), COL_RATE).tip(tr::faults_tip()),
        col(Column::HardFaults, tr::hard_faults_s(), 112.).tip(tr::faults_tip()),
        col(Column::Io, "I/O/s", COL_COUNT).tip(tr::io_tip()),
        col(Column::CpuTime, tr::cpu_time(), COL_TIME).tip(tr::processor_time_tip()),
    ]
}

/// How busy the processors were and how much of it no process was charged for.
pub(super) fn system_line(cpu: &AppsCpu) -> Note {
    let processes = cpu.processes_total();
    let unattributed = if cpu.exit_events {
        tr::rounding()
    } else {
        tr::unseen_processes()
    };
    Note::info(
        tr::cpu_breakdown(
            unattributed,
            format_share(cpu.system.busy),
            format_share(processes.total()),
            format_share(processes.kernel),
            format_share(cpu.system.interrupt),
            format_share(cpu.system.dpc),
            format_share(cpu.system.unattributed),
        ),
        tr::processors_busy(format_share(cpu.system.busy)),
    )
}

/// Unattributed processor time worth a notice: more than rounding.
const NOTICEABLY_UNATTRIBUTED: f64 = 0.01;

/// Says that processes which started and exited between updates were missed,
/// and how to count them, when they used a noticeable share.
pub(super) fn unattributed_notice(
    view: &ApplicationsView,
    cpu: &AppsCpu,
    cx: &mut Context<ApplicationsView>,
) -> Option<Note> {
    (!cpu.exit_events && !view.elevated && cpu.system.unattributed >= NOTICEABLY_UNATTRIBUTED).then(
        || {
            let share = format_share(cpu.system.unattributed);
            view.restart_note(
                tr::unattributed_cpu(&share),
                tr::count_apps(),
                tr::unattributed_share(&share),
                cx,
            )
        },
    )
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let Some(cpu) = &view.cpu else {
        return Vec::new();
    };
    let count = |kind: AppKind| cpu.apps.iter().filter(|app| app.kind == kind).count();
    let total = cpu.processes_total();
    let mut legend_items = vec![(tr::kernel(), KERNEL_COLOR), (tr::user_mode(), USER_COLOR)];
    if cpu.exit_events {
        legend_items.push((tr::exited_not_split_estimated(), estimated_color()));
    }
    let mut lines = vec![
        Note::info(
            tr::cpu_counts((
                count(AppKind::Application),
                count(AppKind::Service),
                count(AppKind::Windows),
                count(AppKind::Kernel),
                cpu.processes.iter().filter(|p| p.exit.is_none()).count(),
                format_count(u64::from(total.threads)),
                format_count(u64::from(total.handles)),
                format_period(cpu.interval),
            )),
            tr::cpu_interval(format_period(cpu.interval)),
        ),
        system_line(cpu),
    ];
    lines.extend(unattributed_notice(view, cpu, cx));
    lines.push(Note::legend(&legend_items));
    lines
}

/// Processor time of exited processes known only from cycles.
fn estimated_color() -> u32 {
    theme::track()
}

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
            color: estimated_color(),
            amount: usage.estimated,
        },
    ]
}

fn cells(row: RowCells, usage: &CpuUse, height: f32) -> RowCells {
    row.child(cell(format_share(usage.total())).font_weight(FontWeight::SEMIBOLD))
        .child(cell(format_share(usage.kernel)))
        .child(cell(format_count(u64::from(usage.threads))))
        .child(cell(format_count(u64::from(usage.handles))))
        .child(cell(format_rate(usage.context_switches)))
        .child(cell(format_rate(usage.page_faults)))
        .child(cell(format_rate(usage.hard_faults)))
        .child(cell(format_rate(usage.io())))
        .child(cell(format_cpu_time(usage.cpu_time)))
        .child(bar_cell(parts(usage), px(height)))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let cpu = view.cpu.as_ref()?;
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&cpu.apps);
            cells(row, &usage_of(cpu, &ids), 8.)
        }
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            cells(view.app_row(i, app.into(), cx), &app.usage, 8.)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = view.process_row(i, p.into(), cpu.apps.get(app)?.into());
            cells(row, &p.usage, 6.)
        }
        TableRow::Exited { app } => {
            let (images, usage) = exited_of(cpu, cpu.apps.get(app)?);
            cells(exited_row(i, &images), &usage, 6.)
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
        1 => tr::one_recent_exit().to_string(),
        n => tr::recent_exits(n),
    };
    text.push_str(tr::exit_time_note());
    if estimated > 0 {
        text.push_str(&tr::estimated_exits(estimated));
    }
    Some(muted(text))
}

pub(super) fn usage_of(cpu: &AppsCpu, processes: &[usize]) -> CpuUse {
    let mut usage = CpuUse::default();
    for &i in processes {
        usage.add(&cpu.processes[i].usage);
    }
    usage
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
        (None, None) => tr::thread(t.tid),
    }
}

fn thread_tooltip(p: &ProcessCpu, t: &ThreadCpu) -> String {
    tr::thread_tip((
        &p.name,
        p.pid,
        t.tid,
        t.name.as_deref().unwrap_or(tr::none_lower()),
        t.start.as_deref().unwrap_or(tr::unknown_lower()),
        thread_state(t.state, t.wait_reason),
        t.priority,
        format_share(t.user),
        format_share(t.kernel),
        format_rate(t.context_switches),
    ))
}

fn thread_rows<'a>(
    threads: &'a [(&'a ProcessCpu, &'a ThreadCpu)],
) -> impl Iterator<Item = gpui::Stateful<Div>> + 'a {
    threads.iter().enumerate().map(|(n, (p, t))| {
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
    })
}

pub(super) fn process_threads(process: &ProcessCpu) -> Div {
    let threads = process
        .threads
        .iter()
        .take(INSPECTED_THREADS)
        .map(|t| (process, t))
        .collect::<Vec<_>>();
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(heading(tr::busiest_threads()))
        .child(small_header(
            tr::thread_tid(),
            ["CPU", tr::kernel(), tr::switch_s()],
        ))
        .children(thread_rows(&threads))
        .when(threads.is_empty(), |d| {
            d.child(muted(tr::no_active_threads()))
        })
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
    let thread_rows = thread_rows(&threads);

    let kernel_part = usage
        .kernel_part()
        .map_or_else(|| "–".into(), |part| tr::thread_share(part * 100.));
    let share = |label: &'static str, color: u32, amount: f64| {
        (label, Part { color, amount }, format_share(amount))
    };
    let thread_note: Option<Div> = match (view.elevated, app.kind) {
        (false, AppKind::Kernel) => Some(view.restart_notice(
            tr::kernel_threads_note().into(),
            tr::show_driver_threads(),
            cx,
        )),
        (false, _) if unresolved => Some(muted(tr::protected_threads_note())),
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
                big_numbers()
                    .child(big_number("CPU", format_share(usage.total())))
                    .child(big_number(tr::kernel(), format_share(usage.kernel)))
                    .child(big_number(tr::cpu_time(), format_cpu_time(usage.cpu_time))),
            )
            .child(heading(tr::kernel_and_user_mode()))
            .child(breakdown_detail(
                &[
                    Some(share(tr::kernel(), KERNEL_COLOR, usage.kernel)),
                    Some(share(tr::user_mode(), USER_COLOR, usage.user)),
                    // Only processes known just from their exit event have it.
                    (usage.estimated > 0.).then(|| {
                        share(
                            tr::exited_not_split_estimated(),
                            estimated_color(),
                            usage.estimated,
                        )
                    }),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
                usage.total(),
            ))
            .child(muted(tr::kernel_part(&kernel_part)))
            .children(exited_note(cpu, app))
            .child(heading(tr::kernel_work()))
            .child(kv(
                tr::context_switches_s(),
                format_rate(usage.context_switches),
            ))
            .child(kv(
                tr::page_faults_s(),
                tr::hard(
                    format_rate(usage.page_faults),
                    format_rate(usage.hard_faults),
                ),
            ))
            .child(kv(tr::i_o_operations_s(), format_rate(usage.io())))
            .child(muted(tr::io_breakdown(
                format_rate(usage.reads),
                format_rate(usage.writes),
                format_rate(usage.other_io),
            )))
            .child(kv(tr::threads(), format_count(u64::from(usage.threads))))
            .child(kv(tr::handles(), format_count(u64::from(usage.handles))))
            .child(muted(tr::kernel_time_note()))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                ["CPU", tr::kernel(), tr::switch_s()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .child(heading(tr::busiest_threads()))
            .child(small_header(
                tr::thread_tid(),
                ["CPU", tr::kernel(), tr::switch_s()],
            ))
            .children(thread_rows)
            .when(threads.is_empty(), |d| {
                d.child(muted(tr::no_active_threads()))
            })
            .child(muted(tr::thread_names_note()))
            .children(thread_note),
    )
}
