//! The period ("since clear") shared by the Summary, CPU and Network pages: its
//! controls and status lines, and the CPU page's table over it, CPU use added up
//! per application since the user cleared, including processes that started and
//! exited in between.

use std::cmp::Ordering;
use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    Sizable as _,
};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::cpu_period::{
    format_period, format_seconds, AppTotals, CpuPeriod, CpuTotals, ProcessTotals,
};
use rwpi_data::model::memory::format_bytes;

use super::Note;
use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row,
    process_label, process_row, small_header, small_row, table_rows, AppIdentity, ApplicationsView,
    Column, ColumnSpec, Part, Period, PeriodView, ProcessIdentity, RowCells, Rows, Sort, TableRow,
    TableSource, DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, kv, muted},
    theme,
};

const COL_SHARE: f32 = 80.;
const COL_TIME: f32 = 96.;
const COL_COUNT: f32 = 96.;
const COL_SMALL: f32 = 72.;

const KERNEL_COLOR: u32 = theme::SERIES[1];
const USER_COLOR: u32 = theme::SERIES[0];
fn estimated_color() -> u32 {
    theme::track()
}

const AVERAGE_TOOLTIP: &str = "Average share of all logical processors' time since the \
                               clear: processor time used, divided by the time measured \
                               times the number of logical processors.";
const STARTED_TOOLTIP: &str = "Processes that started after the clear.";
const EXITED_TOOLTIP: &str = "Processes that exited after the clear; their processor time \
                              until they exited is included.";

impl<'a> From<&'a AppTotals> for AppIdentity<'a> {
    fn from(app: &'a AppTotals) -> Self {
        Self {
            key: &app.key,
            kind: app.kind,
            name: &app.name,
            processes: &app.processes,
            exited: app.ended(),
        }
    }
}

impl<'a> From<&'a ProcessTotals> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessTotals) -> Self {
        Self {
            pid: p.pid,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            command_line: p.command_line.as_deref(),
            exit: p.exit,
        }
    }
}

struct Source<'a> {
    period: &'a CpuPeriod,
}

fn compare(a: &CpuTotals, b: &CpuTotals, column: Column) -> Ordering {
    match column {
        Column::Kernel => a.kernel.total_cmp(&b.kernel),
        Column::Switches => a.context_switches.total_cmp(&b.context_switches),
        Column::Faults => a.page_faults.total_cmp(&b.page_faults),
        Column::Io => a.io().total_cmp(&b.io()),
        _ => a.time().total_cmp(&b.time()),
    }
}

impl TableSource for Source<'_> {
    fn app_count(&self) -> usize {
        self.period.apps.len()
    }

    fn app(&self, i: usize) -> AppIdentity<'_> {
        (&self.period.apps[i]).into()
    }

    fn process(&self, i: usize) -> ProcessIdentity<'_> {
        (&self.period.processes[i]).into()
    }

    fn compare_apps(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (a, b) = (&self.period.apps[a], &self.period.apps[b]);
        match column {
            Column::Processes => a.processes.len().cmp(&b.processes.len()),
            Column::Started => a.started.cmp(&b.started),
            Column::Exited => a.exited.cmp(&b.exited),
            column => compare(&a.totals, &b.totals, column),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        let (a, b) = (&self.period.processes[a], &self.period.processes[b]);
        match column {
            Column::Started => a.started.cmp(&b.started),
            Column::Exited => a.exit.is_some().cmp(&b.exit.is_some()),
            column => compare(&a.totals, &b.totals, column),
        }
    }
}

/// The period, once it has two readings.
fn period(view: &ApplicationsView) -> Option<&CpuPeriod> {
    view.period_data.as_ref().map(|p| &p.cpu)
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    Some(table_rows(
        &Source {
            period: period(view)?,
        },
        view.filter,
        &view.query,
        sort,
        &view.expanded,
        selected,
    ))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Cpu, "Avg CPU", COL_SHARE).tip(AVERAGE_TOOLTIP),
        col(Column::Kernel, "Avg kernel", COL_SHARE),
        col(Column::CpuTime, "CPU time", COL_TIME),
        col(Column::Switches, "Switches", COL_COUNT),
        col(Column::Faults, "Faults", COL_COUNT),
        col(Column::Io, "I/O", COL_COUNT),
        col(Column::Started, "Started", COL_SMALL).tip(STARTED_TOOLTIP),
        col(Column::Exited, "Exited", COL_SMALL).tip(EXITED_TOOLTIP),
    ]
}

/// "Period: Last refresh / Since clear", and Clear while adding up; the same on
/// every page that shows use over time.
/// The Period switch and, over a period, Clear. Always buttons, at every
/// width: it changes what every figure means.
pub(super) fn controls(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(super::choice(
            "period",
            "Period",
            &[
                (Period::LastRefresh, "Last refresh"),
                (Period::SinceClear, "Since clear"),
            ],
            view.period,
            false,
            cx,
            |this, period, cx| this.set_period(period, cx),
        ))
        .when(view.period == Period::SinceClear, |d| {
            d.child(
                Button::new("clear")
                    .small()
                    .ghost()
                    .label("Clear")
                    .tooltip("Start adding up again from now")
                    .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
            )
        })
}

/// When the period started, how long it is and what it saw; with `network`,
/// also how much of it traffic was counted. Shared by every page showing it.
pub(super) fn lines(view: &ApplicationsView, network: bool) -> Vec<Note> {
    let Some(PeriodView {
        cpu: p,
        since,
        network: traffic,
        ..
    }) = &view.period_data
    else {
        return Vec::new();
    };
    let (started, exited) = p
        .apps
        .iter()
        .fold((0, 0), |(s, e), app| (s + app.started, e + app.exited));
    let since = rwpi_data::collectors::power::clock_time_of(*since)
        .map_or_else(|| "the start".to_string(), |at| at.to_string());
    let unseen = if view.elevated {
        "while the Applications view was hidden"
    } else {
        "between two refreshes"
    };
    let length = format_period(p.measured);
    let mut lines = vec![Note::info(
        format!(
            "Since {since} ({length}): {} processes, {started} started and {exited} \
             exited since. The period starts with the app, or at Clear; processes that \
             started and exited {unseen} are not counted.",
            p.processes.len(),
        ),
        format!("Since {since} ({length})"),
    )];
    if let (true, Some(traffic)) = (network, traffic) {
        let mut text = String::new();
        let mut short = None;
        // Counted less than the period, beyond the trace's start-up.
        if traffic.covered + COVERAGE_SLACK < p.measured {
            let covered = format_period(traffic.covered);
            text.push_str(&format!(
                "Traffic was counted for {covered} of the period: the trace runs only \
                 while an Applications page shows it (Settings › Scanning). "
            ));
            short = Some(format!("Traffic counted for {covered}"));
        }
        let unattributed = traffic.unattributed;
        if !unattributed.is_empty() {
            text.push_str(&format!(
                "{} received and {} sent by processes that started and exited \
                 unseen are in no application.",
                format_bytes(unattributed.received),
                format_bytes(unattributed.sent)
            ));
            short.get_or_insert_with(|| "Some traffic in no application".to_string());
        }
        if let Some(short) = short {
            lines.push(Note::info(text, short));
        }
    }
    lines
}

/// Traffic counted for less than the period by more than this is noted.
const COVERAGE_SLACK: Duration = Duration::from_secs(5);

pub(super) fn status(view: &ApplicationsView) -> Vec<Note> {
    let mut lines = Vec::new();
    lines.extend(self::lines(view, false));
    lines.push(Note::legend(&[
        ("Kernel", KERNEL_COLOR),
        ("User mode", USER_COLOR),
        ("Exited, not split (estimated)", estimated_color()),
    ]));
    lines
}

fn parts(t: &CpuTotals) -> [Part; 3] {
    [
        Part {
            color: KERNEL_COLOR,
            amount: t.kernel,
        },
        Part {
            color: USER_COLOR,
            amount: t.user,
        },
        Part {
            color: estimated_color(),
            amount: t.estimated,
        },
    ]
}

fn count(n: f64) -> String {
    format_count(n.round() as u64)
}

fn cells(
    row: RowCells,
    period: &CpuPeriod,
    t: &CpuTotals,
    started: String,
    exited: String,
    height: f32,
) -> RowCells {
    row.child(cell(format_share(period.share(t.time()))).font_weight(FontWeight::SEMIBOLD))
        .child(cell(format_share(period.share(t.kernel))))
        .child(cell(format_seconds(t.time())))
        .child(cell(count(t.context_switches)))
        .child(cell(count(t.page_faults)))
        .child(cell(count(t.io())))
        .child(cell(started))
        .child(cell(exited))
        .child(bar_cell(composition_bar(&parts(t), px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let period = period(view)?;
    let yes = |b: bool| if b { "yes" } else { "" }.to_string();
    Some(match row {
        TableRow::App(app) => {
            let app = period.apps.get(app)?;
            cells(
                view.app_row(i, app.into(), cx),
                period,
                &app.totals,
                app.started.to_string(),
                app.exited.to_string(),
                8.,
            )
        }
        TableRow::Process { app, process } => {
            let p = period.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&period.apps.get(app)?.image));
            cells(
                row,
                period,
                &p.totals,
                yes(p.started),
                yes(p.exit.is_some()),
                6.,
            )
        }
        TableRow::Exited { app } => {
            let app = period.apps.get(app)?;
            let mut totals = CpuTotals::default();
            let mut images = Vec::new();
            let mut started = 0;
            for p in app.processes.iter().map(|&i| &period.processes[i]) {
                if p.exit.is_some() {
                    totals.sum(&p.totals);
                    images.push(p.name.as_str());
                    started += usize::from(p.started);
                }
            }
            let exited = images.len();
            cells(
                exited_row(i, &images),
                period,
                &totals,
                started.to_string(),
                exited.to_string(),
                6.,
            )
        }
    })
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    _cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let period = period(view)?;
    let app = period.app(key)?;
    let t = &app.totals;

    let mut processes: Vec<&ProcessTotals> = app
        .processes
        .iter()
        .map(|&i| &period.processes[i])
        .collect();
    processes.sort_by(|a, b| b.totals.time().total_cmp(&a.totals.time()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|p| {
            small_row(
                process_label(&(*p).into()),
                [
                    format_seconds(p.totals.time()),
                    format_seconds(p.totals.kernel),
                    count(p.totals.context_switches),
                ],
            )
        })
        .collect();
    let seconds = |label: &'static str, color: u32, amount: f64| {
        (label, Part { color, amount }, format_seconds(amount))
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
                    .child(big_number("Avg CPU", format_share(period.share(t.time()))))
                    .child(big_number("CPU time", format_seconds(t.time())))
                    .child(big_number("Kernel", format_seconds(t.kernel))),
            )
            .child(heading("Kernel and user mode"))
            .child(breakdown_detail(
                &[
                    Some(seconds("Kernel", KERNEL_COLOR, t.kernel)),
                    Some(seconds("User mode", USER_COLOR, t.user)),
                    (t.estimated > 0.).then(|| {
                        seconds(
                            "Exited, not split (estimated)",
                            estimated_color(),
                            t.estimated,
                        )
                    }),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>(),
                t.time(),
            ))
            .child(heading("What the kernel did for it"))
            .child(kv("Context switches", count(t.context_switches)))
            .child(kv(
                "Page faults",
                format!("{} ({} hard)", count(t.page_faults), count(t.hard_faults)),
            ))
            .child(kv("I/O operations", count(t.io())))
            .child(muted(format!(
                "Reads {}, writes {}, other {} (device and file controls).",
                count(t.reads),
                count(t.writes),
                count(t.other_io),
            )))
            .child(kv(
                "Processes",
                format!(
                    "{} seen, {} started, {} exited",
                    app.processes.len(),
                    app.started,
                    app.exited
                ),
            ))
            .child(heading("Processes"))
            .child(small_header("Process", ["CPU time", "Kernel", "Switches"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .child(muted(
                "Threads are shown for the last refresh: Period › Last refresh.",
            )),
    )
}
