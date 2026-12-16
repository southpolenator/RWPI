//! Power page: Windows' own estimate of each application's power (the Energy
//! Estimation Engine), by component: processor, graphics, display, disk,
//! network, NPU and the rest. E3 names applications, not processes; the
//! provider matches its records to the processes they name and shares them out
//! by processor time (`model::app_energy`). Needs administrator rights (or the
//! RWPI service): Windows lets only administrators start the trace that
//! receives the estimates.

use std::cmp::Ordering;
use std::time::Instant;

use gpui::{div, prelude::*, px, Context, Div, FontWeight};
use rwpi_data::collectors::power;
use rwpi_data::model::app_cpu::{format_share, AppsCpu, ProcessCpu};
use rwpi_data::model::app_energy::AppsEnergy;
use rwpi_data::model::power::{format_watts, EnergyComponents};
use rwpi_data::model::process_map::ProcessId;

use super::Note;
use super::{
    app_header, bar_cell, big_number, breakdown_detail, cell, composition_bar, exited_row, notice,
    process_label, process_row, small_header, small_row, table_rows, AppIdentity, ApplicationsView,
    Column, ColumnSpec, Part, ProcessIdentity, RowCells, Rows, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
};
use crate::components::widgets::{heading, muted};
use crate::theme;

const COL_POWER: f32 = 88.;
const COL_PART: f32 = 76.;

/// Not in the estimate: the application or process started since, or used too
/// little for E3 to list.
const NOT_ESTIMATED: &str = "–";

const POWER_TOOLTIP: &str = "Windows' estimate of the application's power, every \
                             component together, averaged over the minute or so its \
                             latest estimate covers.";
const CPU_TOOLTIP: &str = "The processor cores' power (the energy counters' PP0 rail) \
                           shared out by processor time.";
const GPU_TOOLTIP: &str = "The graphics power (the energy counters' PP1 rail) shared out \
                           by GPU time.";
const DISPLAY_TOOLTIP: &str = "A model of the display's power from its brightness and \
                               size, charged to the application in front.";
const DISK_TOOLTIP: &str = "A model of the storage's power from the application's disk \
                            I/O.";
const NETWORK_TOOLTIP: &str = "A model of the network adapters' power from the \
                               application's traffic.";
const NPU_TOOLTIP: &str = "The NPU's power charged to the application.";
const REST_TOOLTIP: &str = "Mobile broadband, power delivery losses and other energy E3 \
                            charges to the application.";

/// The components the page lists, with their colours (bars and legend).
const PARTS: [(&str, u32); 7] = [
    ("CPU", theme::SERIES[0]),
    ("GPU", theme::SERIES[6]),
    ("Display", theme::SERIES[2]),
    ("Disk", theme::SERIES[3]),
    ("Network", theme::SERIES[1]),
    ("NPU", theme::SERIES[5]),
    ("Other", theme::SERIES[4]),
];

/// `c`'s components in [`PARTS`] order.
fn amounts(c: &EnergyComponents) -> [f64; 7] {
    [c.cpu, c.gpu, c.display, c.disk, c.network, c.npu, c.rest()]
}

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// The power of `processes` (indices into `cpu.processes`); `None` when the
/// estimate names none of them.
fn power_of(cpu: &AppsCpu, energy: &AppsEnergy, processes: &[usize]) -> Option<EnergyComponents> {
    energy.components_of(processes.iter().map(|&i| instance(&cpu.processes[i])))
}

/// `column`'s figure of `c`; not estimated sorts below zero.
fn value(c: Option<&EnergyComponents>, column: Column) -> f64 {
    let Some(c) = c else {
        return -1.;
    };
    match column {
        Column::PowerCpu => c.cpu,
        Column::PowerGpu => c.gpu,
        Column::PowerDisplay => c.display,
        Column::PowerDisk => c.disk,
        Column::PowerNetwork => c.network,
        Column::PowerNpu => c.npu,
        Column::PowerOther => c.rest(),
        _ => c.total(),
    }
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    apps: Vec<Option<EnergyComponents>>,
    processes: Vec<Option<EnergyComponents>>,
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
        match column {
            Column::Processes => self.cpu.apps[a]
                .processes
                .len()
                .cmp(&self.cpu.apps[b].processes.len()),
            column => value(self.apps[a].as_ref(), column)
                .total_cmp(&value(self.apps[b].as_ref(), column)),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        value(self.processes[a].as_ref(), column)
            .total_cmp(&value(self.processes[b].as_ref(), column))
    }
}

/// The CPU sample and the estimate shared out between its processes.
fn data(view: &ApplicationsView) -> Option<(&AppsCpu, &AppsEnergy)> {
    Some((view.cpu.as_deref()?, view.energy.as_deref()?))
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let (cpu, energy) = data(view)?;
    let source = Source {
        cpu,
        apps: cpu
            .apps
            .iter()
            .map(|a| power_of(cpu, energy, &a.processes))
            .collect(),
        processes: (0..cpu.processes.len())
            .map(|i| power_of(cpu, energy, &[i]))
            .collect(),
    };
    Some(table_rows(
        &source,
        view.filter,
        &view.query,
        sort,
        &view.expanded,
        selected,
    ))
}

/// The columns; NPU only on a machine with one.
pub(super) fn columns(npu: bool) -> Vec<ColumnSpec> {
    use super::col;
    let mut columns = vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Power, "Power", COL_POWER).tip(POWER_TOOLTIP),
        col(Column::PowerCpu, "CPU", COL_PART).tip(CPU_TOOLTIP),
        col(Column::PowerGpu, "GPU", COL_PART).tip(GPU_TOOLTIP),
        col(Column::PowerDisplay, "Display", COL_PART).tip(DISPLAY_TOOLTIP),
        col(Column::PowerDisk, "Disk", COL_PART).tip(DISK_TOOLTIP),
        col(Column::PowerNetwork, "Network", COL_PART).tip(NETWORK_TOOLTIP),
    ];
    if npu {
        columns.push(col(Column::PowerNpu, "NPU", COL_PART).tip(NPU_TOOLTIP));
    }
    columns.push(col(Column::PowerOther, "Other", COL_PART).tip(REST_TOOLTIP));
    columns
}

/// Unelevated: what the page needs, with the restart link.
pub(super) fn unavailable(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    view.restart_notice(
        "Windows estimates each application's power (the Energy Estimation Engine) and \
         reports it through an event trace, which Windows lets only administrators \
         start. Install the RWPI service (Settings › Service), or "
            .into(),
        "to see it.",
        cx,
    )
}

/// Shown while no estimate has arrived yet.
pub(super) const WAITING: &str = "Waiting for Windows' energy estimate (it makes one about \
                                  once a minute)…";

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Note> {
    let mut lines = Vec::new();
    let Some((_, energy)) = data(view) else {
        return lines;
    };
    let data = view.data.read(cx);
    let arrived = data
        .energy()
        .map(|part| {
            let ago = Instant::now().saturating_duration_since(part.taken);
            format!(", received {}", power::local_time().earlier_by(ago))
        })
        .unwrap_or_default();
    let unknown = data
        .energy()
        .and_then(|part| part.value.unknown)
        .and_then(|u| u.watts());
    let mut line = format!(
        "Windows' latest energy estimate, over {} s{arrived}: {} in all, of which {} is \
         of no running process (exited since, or interrupts). An estimate naming \
         several processes of one program is shared out by their processor time; \
         \"{NOT_ESTIMATED}\": not in the estimate (started since, or too little).",
        energy.duration_ms / 1000,
        format_watts(energy.total),
        format_watts(energy.unmatched),
    );
    if let Some(unknown) = unknown {
        line.push_str(&format!(
            " Windows could not attribute a further {} (reported now and then on battery).",
            format_watts(unknown)
        ));
    }
    let short = format!(
        "{} estimated, {} of no running process",
        format_watts(energy.total),
        format_watts(energy.unmatched),
    );
    lines.push(Note::info(line, short));
    lines.push(Note::info(
        "CPU and GPU are the energy counters' figures shared out by processor and GPU \
         time; display, disk and network are Windows' models, the display charged to the \
         application in front.",
        "Display, disk and network are modelled",
    ));
    lines.push(Note::legend(&PARTS));
    lines
}

/// A figure, or "–" without an estimate.
fn watts(c: Option<&EnergyComponents>, f: impl Fn(&EnergyComponents) -> f64) -> String {
    c.map_or_else(|| NOT_ESTIMATED.into(), |c| format_watts(f(c)))
}

fn parts(c: &EnergyComponents) -> Vec<Part> {
    PARTS
        .iter()
        .zip(amounts(c))
        .map(|(&(_, color), amount)| Part { color, amount })
        .collect()
}

fn cells(row: RowCells, npu: bool, c: Option<EnergyComponents>, height: f32) -> RowCells {
    let c = c.as_ref();
    let row = row
        .child(cell(watts(c, EnergyComponents::total)).font_weight(FontWeight::SEMIBOLD))
        .child(cell(watts(c, |c| c.cpu)))
        .child(cell(watts(c, |c| c.gpu)))
        .child(cell(watts(c, |c| c.display)))
        .child(cell(watts(c, |c| c.disk)))
        .child(cell(watts(c, |c| c.network)))
        .when(npu, |row| row.child(cell(watts(c, |c| c.npu))))
        .child(cell(watts(c, EnergyComponents::rest)));
    let bar = c.map(parts).unwrap_or_default();
    row.child(bar_cell(composition_bar(&bar, px(height))))
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<RowCells> {
    let (cpu, energy) = data(view)?;
    let npu = view.present.npu;
    Some(match row {
        TableRow::App(app) => {
            let a = cpu.apps.get(app)?;
            let c = power_of(cpu, energy, &a.processes);
            cells(view.app_row(i, a.into(), cx), npu, c, 8.)
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            cells(row, npu, power_of(cpu, energy, &[process]), 6.)
        }
        TableRow::Exited { app } => {
            let (images, _) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            let exited: Vec<usize> = cpu.apps[app]
                .processes
                .iter()
                .copied()
                .filter(|&p| cpu.processes[p].exit.is_some())
                .collect();
            let c = power_of(cpu, energy, &exited);
            cells(exited_row(i, &images), npu, c, 6.)
        }
    })
}

pub(super) fn detail(view: &ApplicationsView, key: &str) -> Option<Div> {
    let (cpu, energy) = data(view)?;
    let app = cpu.app(key)?;
    let c = power_of(cpu, energy, &app.processes);
    let mut processes: Vec<(&ProcessCpu, Option<EnergyComponents>)> = app
        .processes
        .iter()
        .map(|&i| (&cpu.processes[i], power_of(cpu, energy, &[i])))
        .collect();
    processes.sort_by(|a, b| {
        value(b.1.as_ref(), Column::Power).total_cmp(&value(a.1.as_ref(), Column::Power))
    });
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|(p, c)| {
            let c = c.as_ref();
            small_row(
                process_label(&(*p).into()),
                [
                    watts(c, EnergyComponents::total),
                    watts(c, |c| c.cpu),
                    watts(c, |c| c.display),
                ],
            )
        })
        .collect();
    let share = c
        .filter(|_| energy.total > 0.)
        .map(|c| format_share(c.total() / energy.total));
    let kinds: Vec<(&'static str, Part, String)> = c
        .as_ref()
        .map(|c| {
            PARTS
                .iter()
                .zip(parts(c))
                .filter(|(_, part)| part.amount > 0.)
                .map(|(&(label, _), part)| (label, part, format_watts(part.amount)))
                .collect()
        })
        .unwrap_or_default();
    let total = c.map_or(0., |c| c.total());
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
                    .child(big_number(
                        "Power",
                        watts(c.as_ref(), EnergyComponents::total),
                    ))
                    .children(share.map(|s| big_number("Of the estimate", s))),
            )
            .when(c.is_none(), |d| {
                d.child(notice(
                    "Windows' latest estimate names none of this application's processes: \
                     they started since, or used too little for it to list them.",
                ))
            })
            .when(!kinds.is_empty(), |d| {
                d.child(heading("By component"))
                    .child(breakdown_detail(&kinds, total))
            })
            .when(c.is_some_and(|c| c.display > 0.), |d| {
                d.child(muted(
                    "Display: Windows charges the display's power to the application in \
                     front while it is.",
                ))
            })
            .child(heading("Processes"))
            .child(small_header("Process", ["Power", "CPU", "Display"]))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_npu_column_is_listed_only_with_an_npu() {
        let has = |npu| columns(npu).iter().any(|c| c.column == Column::PowerNpu);
        assert!(has(true));
        assert!(!has(false));
    }

    #[test]
    fn not_estimated_sorts_below_zero() {
        let zero = EnergyComponents::default();
        assert!(value(None, Column::Power) < value(Some(&zero), Column::Power));
        let c = EnergyComponents {
            cpu: 1.,
            mbb: 0.25,
            loss: 0.5,
            ..EnergyComponents::default()
        };
        assert_eq!(value(Some(&c), Column::PowerOther), 0.75);
        assert_eq!(value(Some(&c), Column::Power), 1.75);
    }
}
