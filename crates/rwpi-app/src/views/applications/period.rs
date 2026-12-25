//! The period ("since clear") shared by the Applications pages: its
//! controls and status lines, and the CPU page's table over it, CPU use added up
//! per application since the user cleared, including processes that started and
//! exited in between.

use crate::i18n as tr;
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
    app_header, bar_cell, big_number, big_numbers, breakdown_detail, cell, exited_row,
    process_label, small_header, small_row, AppIdentity, ApplicationsView, Column, ColumnSpec,
    Part, Period, PeriodView, ProcessIdentity, RowCells, Rows, TableRow, TableSource,
    DETAIL_PROCESSES,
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

impl<'a> From<&'a AppTotals> for AppIdentity<'a> {
    fn from(app: &'a AppTotals) -> Self {
        Self {
            key: &app.key,
            kind: app.kind,
            name: &app.name,
            path: app.path.as_deref(),
            image: &app.image,
            processes: &app.processes,
            exited: app.ended(),
        }
    }
}

impl<'a> From<&'a ProcessTotals> for ProcessIdentity<'a> {
    fn from(p: &'a ProcessTotals) -> Self {
        Self {
            pid: p.pid,
            parent_pid: p.parent_pid,
            create_time: p.create_time,
            name: &p.name,
            role: p.role.as_deref(),
            window_titles: &p.window_titles,
            path: p.path.as_deref(),
            services: p.services.as_deref(),
            command_line: p.command_line.as_deref(),
            exit: p.exit,
        }
    }
}

pub(super) struct Source<'a> {
    pub(super) period: &'a CpuPeriod,
}

fn compare(a: &CpuTotals, b: &CpuTotals, column: Column) -> Ordering {
    match column {
        Column::Kernel => a.kernel.total_cmp(&b.kernel),
        Column::Switches => a.context_switches.total_cmp(&b.context_switches),
        Column::HardFaults => a.hard_faults.total_cmp(&b.hard_faults),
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

pub(super) fn rows(view: &ApplicationsView) -> Option<Rows> {
    Some(view.table_rows(&Source {
        period: period(view)?,
    }))
}

pub(super) fn columns() -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, tr::proc(), super::COL_PROCESSES),
        col(Column::Cpu, tr::avg_cpu(), COL_SHARE).tip(tr::cpu_average_tip()),
        col(Column::Kernel, tr::avg_kernel(), COL_SHARE),
        col(Column::CpuTime, tr::cpu_time(), COL_TIME),
        col(Column::Switches, tr::switches(), COL_COUNT),
        col(Column::Faults, tr::faults(), COL_COUNT),
        col(Column::HardFaults, tr::hard_faults(), 112.),
        col(Column::Io, "I/O", COL_COUNT),
        col(Column::Started, tr::started(), COL_SMALL).tip(tr::started_tip()),
        col(Column::Exited, tr::exited(), COL_SMALL).tip(tr::exited_tip()),
    ]
}

/// "Period: Last refresh / Since clear", and Clear while adding up; the same on
/// every page that shows use over time.
/// The Period switch and, over a period, Clear. Always buttons, at every
/// width: it changes what every figure means.
pub(super) fn controls(period: Period, cx: &mut Context<ApplicationsView>) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .child(super::choice(
            "period",
            tr::period(),
            &[
                (Period::LastRefresh, tr::last_refresh()),
                (Period::SinceClear, tr::since_clear()),
            ],
            period,
            super::Fit::Wide,
            cx,
            |this, period, cx| this.set_period(period, cx),
        ))
        .when(period == Period::SinceClear, |d| {
            d.child(
                Button::new("clear")
                    .small()
                    .ghost()
                    .label(tr::clear())
                    .tooltip(tr::clear_tip())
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
        .map_or_else(|| tr::the_start().to_string(), |at| at.to_string());
    let unseen = if view.elevated {
        tr::applications_hidden()
    } else {
        tr::between_two_refreshes()
    };
    let length = format_period(p.measured);
    let mut lines = vec![Note::info(
        tr::period_status(&since, &length, started, exited, unseen, p.processes.len()),
        tr::period_since(&since, &length),
    )];
    if let (true, Some(traffic)) = (network, traffic) {
        let mut text = String::new();
        let mut short = None;
        // Counted less than the period, beyond the trace's start-up.
        if traffic.covered + COVERAGE_SLACK < p.measured {
            let covered = format_period(traffic.covered);
            text.push_str(&tr::traffic_coverage_note(&covered));
            short = Some(tr::traffic_counted_for_covered(&covered));
        }
        let unattributed = traffic.unattributed;
        if unattributed.external_bytes() > 0 {
            text.push_str(&tr::unseen_traffic_amount(
                format_bytes(unattributed.external_received()),
                format_bytes(unattributed.external_sent()),
            ));
            short.get_or_insert_with(|| tr::some_traffic_in_no_application().to_string());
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
        (tr::kernel(), KERNEL_COLOR),
        (tr::user_mode(), USER_COLOR),
        (tr::exited_not_split_estimated(), estimated_color()),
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
        .child(cell(count(t.hard_faults)))
        .child(cell(count(t.io())))
        .child(cell(started))
        .child(cell(exited))
        .child(bar_cell(parts(t), px(height)))
}

fn totals(period: &CpuPeriod, processes: &[usize]) -> (CpuTotals, usize, usize) {
    let mut usage = CpuTotals::default();
    let mut started = 0;
    let mut exited = 0;
    for &i in processes {
        let p = &period.processes[i];
        usage.sum(&p.totals);
        started += usize::from(p.started);
        exited += usize::from(p.exit.is_some());
    }
    (usage, started, exited)
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let period = period(view)?;
    let yes = |b: bool| if b { tr::yes_lower() } else { "" }.to_string();
    Some(match row {
        TableRow::Ancestor(_) => return None,
        TableRow::Totals => {
            let (row, ids) = view.totals_row(&period.apps);
            let (usage, started, exited) = totals(period, &ids);
            cells(
                row,
                period,
                &usage,
                started.to_string(),
                exited.to_string(),
                8.,
            )
        }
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
            let row = view.process_row(i, p.into(), period.apps.get(app)?.into());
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
                big_numbers()
                    .child(big_number(
                        tr::avg_cpu(),
                        format_share(period.share(t.time())),
                    ))
                    .child(big_number(tr::cpu_time(), format_seconds(t.time())))
                    .child(big_number(tr::kernel(), format_seconds(t.kernel))),
            )
            .child(heading(tr::kernel_and_user_mode()))
            .child(breakdown_detail(
                &[
                    Some(seconds(tr::kernel(), KERNEL_COLOR, t.kernel)),
                    Some(seconds(tr::user_mode(), USER_COLOR, t.user)),
                    (t.estimated > 0.).then(|| {
                        seconds(
                            tr::exited_not_split_estimated(),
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
            .child(heading(tr::kernel_work_period()))
            .child(kv(tr::context_switches(), count(t.context_switches)))
            .child(kv(
                tr::page_faults(),
                tr::hard(count(t.page_faults), count(t.hard_faults)),
            ))
            .child(kv(tr::i_o_operations(), count(t.io())))
            .child(muted(tr::period_io_breakdown(
                count(t.reads),
                count(t.writes),
                count(t.other_io),
            )))
            .child(kv(
                tr::processes(),
                tr::seen_started_exited(app.processes.len(), app.started, app.exited),
            ))
            .child(heading(tr::processes()))
            .child(small_header(
                tr::process(),
                [tr::cpu_time(), tr::kernel(), tr::switches()],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(tr::more_processes(more_processes)))
            })
            .child(muted(tr::threads_interval_note())),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_count_starts_exits_and_time_for_listed_instances() {
        let mut period = CpuPeriod {
            processes: vec![ProcessTotals::default(); 3],
            ..Default::default()
        };
        period.processes[0].totals.kernel = 1.;
        period.processes[1].totals.user = 8.;
        period.processes[1].started = true;
        period.processes[2].totals.estimated = 2.;
        period.processes[2].started = true;
        period.processes[2].exit = Some(Default::default());

        let (usage, started, exited) = totals(&period, &[2, 0]);
        assert_eq!((usage.time(), started, exited), (3., 1, 1));
    }
}
