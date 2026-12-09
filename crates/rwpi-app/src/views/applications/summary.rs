//! Summary page: what closing each application would free in RAM, next to its
//! processor use. Lists the applications of the latest CPU sample (taken every
//! second or so); RAM comes from the latest memory scan, matched by application
//! key and process ID.

use std::cmp::Ordering;

use gpui::{div, prelude::*, AnyElement, Context, Div, FontWeight, Stateful};
use rwpi_core::app_cpu::{format_cores, format_share, AppCpu, AppsCpu, ProcessCpu};
use rwpi_core::apps::AppKind;
use rwpi_core::attribution::Noticeable;
use rwpi_core::memory::format_bytes;
use rwpi_core::process_map::ProcessId;

use super::{
    app_header, big_number, cell, exited_row, labeled_toggle, process_label, process_row,
    small_header, small_row, table_rows, AppIdentity, ApplicationsView, Column, ColumnSpec,
    MemoryData, Page, ProcessIdentity, Rows, ShowPage, Sort, TableRow, TableSource,
    DETAIL_PROCESSES,
};
use crate::{
    components::widgets::{heading, muted, segment},
    settings::Settings,
    theme,
};

const COL_RAM: f32 = 104.;
const COL_CPU: f32 = 104.;

/// Not scanned yet: the application or process is newer than the memory scan.
const UNKNOWN: &str = "–";

const CORES_TOOLTIP: &str = "Processor time per second over the last update, in \
                             cores: 1 core is one logical processor busy all the \
                             time, user mode and kernel together.";

/// How the page shows amounts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Values {
    /// RAM in bytes ("3.7 GB"), CPU in cores ("0.92 cores").
    Exact,
    /// Shares of usable RAM and of all logical processors ("11.5%").
    Percent,
}

/// Formats amounts as `values` asks.
#[derive(Debug, Clone, Copy)]
struct Units {
    values: Values,
    /// RAM Windows can use, the base of RAM shares; bytes are shown without it.
    usable_ram: Option<u64>,
    logical_processors: usize,
}

impl Units {
    fn of(view: &ApplicationsView, cpu: &AppsCpu) -> Self {
        Self {
            values: view.values,
            usable_ram: view.usable_ram,
            logical_processors: cpu.logical_processors,
        }
    }

    fn ram(self, bytes: u64) -> String {
        match (self.values, self.usable_ram) {
            (Values::Percent, Some(total)) if total > 0 => {
                format_share(bytes as f64 / total as f64)
            }
            _ => format_bytes(bytes),
        }
    }

    /// `share` of all logical processors' time.
    fn cpu(self, share: f64) -> String {
        match self.values {
            Values::Percent => format_share(share),
            Values::Exact => format_cores(share * self.logical_processors as f64),
        }
    }
}

impl Units {
    /// [`Units::cpu`] with its unit, for figures without a column header.
    fn cpu_with_unit(self, share: f64) -> String {
        match self.values {
            Values::Percent => self.cpu(share),
            Values::Exact => format!("{} cores", self.cpu(share)),
        }
    }
}

/// Header of CPU figures: in cores the unit is named once, not in every row.
fn units_label(values: Values) -> &'static str {
    match values {
        Values::Exact => "CPU (cores)",
        Values::Percent => "CPU",
    }
}

/// The "Values: Exact / Percent" switch.
pub(super) fn controls(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Div {
    let option = |values: Values, label: &'static str| {
        segment(("values", values as usize), label, view.values == values).on_click(cx.listener(
            move |this, _, _, cx| {
                this.values = values;
                cx.notify();
            },
        ))
    };
    labeled_toggle(
        "Values",
        [
            option(Values::Exact, "Exact"),
            option(Values::Percent, "Percent"),
        ],
    )
}

struct Source<'a> {
    cpu: &'a AppsCpu,
    memory: Option<&'a MemoryData>,
}

impl Source<'_> {
    fn app_freed(&self, app: usize) -> Option<u64> {
        let app = self.memory?.app(&self.cpu.apps[app].key)?;
        Some(app.freed_if_closed())
    }

    fn process_freed(&self, process: usize) -> Option<u64> {
        let p = self
            .memory?
            .process(instance(&self.cpu.processes[process]))?;
        Some(p.freed_if_ended())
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
        match column {
            Column::Processes => self.cpu.apps[a]
                .processes
                .len()
                .cmp(&self.cpu.apps[b].processes.len()),
            Column::Cpu => self.cpu.apps[a]
                .usage
                .total()
                .total_cmp(&self.cpu.apps[b].usage.total()),
            _ => self.app_freed(a).cmp(&self.app_freed(b)),
        }
    }

    fn compare_processes(&self, a: usize, b: usize, column: Column) -> Ordering {
        match column {
            Column::Cpu => self.cpu.processes[a]
                .usage
                .total()
                .total_cmp(&self.cpu.processes[b].usage.total()),
            _ => self.process_freed(a).cmp(&self.process_freed(b)),
        }
    }
}

pub(super) fn rows(view: &ApplicationsView, sort: Sort, selected: Option<&str>) -> Option<Rows> {
    let source = Source {
        cpu: view.cpu.as_ref()?,
        memory: view.memory.as_ref(),
    };
    Some(table_rows(
        &source,
        view.filter,
        sort,
        &view.expanded,
        selected,
    ))
}

pub(super) fn columns(values: Values) -> Vec<ColumnSpec> {
    use super::col;
    vec![
        col(Column::Processes, "Proc.", super::COL_PROCESSES),
        col(Column::Freed, "RAM", COL_RAM).tip(super::memory::FREED_TOOLTIP),
        col(Column::Cpu, units_label(values), COL_CPU).tip(match values {
            Values::Exact => CORES_TOOLTIP,
            Values::Percent => super::cpu::CPU_TOOLTIP,
        }),
    ]
}

pub(super) fn status(view: &ApplicationsView, cx: &mut Context<ApplicationsView>) -> Vec<Div> {
    let mut lines = vec![view.refresh_row(cx)];
    if let Some(cpu) = &view.cpu {
        let base = match (view.values, view.usable_ram) {
            (Values::Percent, Some(total)) => format!(
                " Percentages of the {} of RAM Windows can use and of all {} logical \
                 processors.",
                format_bytes(total),
                cpu.logical_processors
            ),
            (Values::Percent, None) => format!(
                " CPU as a percentage of all {} logical processors; RAM in bytes (the \
                 usable RAM is unknown).",
                cpu.logical_processors
            ),
            (Values::Exact, _) => String::new(),
        };
        lines.push(muted(format!(
            "RAM: freed if closed (\"{UNKNOWN}\": started or exited since the scan). CPU: \
             the average over the {} since the refresh before.{base}",
            rwpi_core::cpu_period::format_period(cpu.interval)
        )));
        lines.push(super::cpu::system_line(cpu));
    }
    if let Some(memory) = view
        .memory
        .as_ref()
        .filter(|m| m.attribution.inaccessible_processes > 0)
    {
        lines.push(view.access_notice(&memory.attribution, cx));
    }
    lines
}

pub(super) fn row(
    view: &ApplicationsView,
    i: usize,
    row: TableRow,
    cx: &mut Context<ApplicationsView>,
) -> Option<AnyElement> {
    let cpu = view.cpu.as_ref()?;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::of(view, cpu);
    Some(match row {
        TableRow::App(app) => {
            let app = cpu.apps.get(app)?;
            let ram = app_ram(memory, app, marks, units);
            cells(
                view.app_row(i, app.into(), cx),
                ram,
                units.cpu(app.usage.total()),
            )
            .into_any_element()
        }
        TableRow::Process { app, process } => {
            let p = cpu.processes.get(process)?;
            let row = process_row(i, p.into(), Some(&cpu.apps.get(app)?.image));
            cells(
                row,
                process_ram(memory, p, units),
                units.cpu(p.usage.total()),
            )
            .into_any_element()
        }
        TableRow::Exited { app } => {
            let (images, usage) = super::cpu::exited_of(cpu, cpu.apps.get(app)?);
            cells(
                exited_row(i, &images),
                UNKNOWN.into(),
                units.cpu(usage.total()),
            )
            .into_any_element()
        }
    })
}

/// "Freed if closed" from the latest memory scan; "–" when the application is
/// newer than it, or has exited (an older scan's figure would be stale).
fn app_ram(
    memory: Option<&MemoryData>,
    app: &AppCpu,
    marks: Option<Noticeable>,
    units: Units,
) -> String {
    memory
        .filter(|_| !app.exited)
        .and_then(|m| m.app(&app.key))
        .map_or_else(
            || UNKNOWN.to_string(),
            |app| super::memory::freed_as(app, marks, |bytes| units.ram(bytes)),
        )
}

/// The process instance a CPU row describes.
fn instance(p: &ProcessCpu) -> ProcessId {
    ProcessId {
        pid: p.pid,
        create_time: p.create_time,
    }
}

/// What ending only `p` frees, from the latest memory scan; "–" as for
/// applications.
fn process_ram(memory: Option<&MemoryData>, p: &ProcessCpu, units: Units) -> String {
    memory
        .filter(|_| p.exit.is_none())
        .and_then(|m| m.process(instance(p)))
        .map_or_else(
            || UNKNOWN.to_string(),
            |p| super::memory::process_freed_as(p, |bytes| units.ram(bytes)),
        )
}

fn cells(row: Stateful<Div>, ram: String, cpu: String) -> Stateful<Div> {
    row.child(cell(COL_RAM, ram).font_weight(FontWeight::SEMIBOLD))
        .child(cell(COL_CPU, cpu).font_weight(FontWeight::SEMIBOLD))
}

/// A link to another page, for the selected application.
fn page_link(
    label: &'static str,
    page: Page,
    cx: &mut Context<ApplicationsView>,
) -> impl IntoElement {
    div()
        .id(label)
        .text_sm()
        .text_color(gpui::rgb(theme::ACCENT))
        .cursor_pointer()
        .hover(|s| s.underline())
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(ShowPage(page))))
        .child(label)
}

pub(super) fn detail(
    view: &ApplicationsView,
    key: &str,
    cx: &mut Context<ApplicationsView>,
) -> Option<Div> {
    let cpu = view.cpu.as_ref()?;
    let app = cpu.app(key)?;
    let memory = view.memory.as_ref();
    let marks = cx.global::<Settings>().uncertainty_marks;
    let units = Units::of(view, cpu);

    let mut processes: Vec<_> = app.processes.iter().map(|&i| &cpu.processes[i]).collect();
    processes.sort_by(|a, b| b.usage.total().total_cmp(&a.usage.total()));
    let more_processes = processes.len().saturating_sub(DETAIL_PROCESSES);
    let process_rows: Vec<Div> = processes
        .iter()
        .take(DETAIL_PROCESSES)
        .map(|p| {
            small_row(
                process_label(&(*p).into()),
                [
                    process_ram(memory, p, units),
                    units.cpu(p.usage.total()),
                    units.cpu(p.usage.kernel),
                ],
            )
        })
        .collect();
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
                        "RAM freed if closed",
                        app_ram(memory, app, marks, units),
                    ))
                    .child(big_number("CPU", units.cpu_with_unit(app.usage.total()))),
            )
            .child(
                div()
                    .flex()
                    .gap_6()
                    .child(page_link("Memory details", Page::Memory, cx))
                    .child(page_link("CPU and kernel time", Page::Cpu, cx)),
            )
            .child(heading("Processes"))
            .child(small_header(
                "Process",
                ["RAM", units_label(view.values), "Kernel"],
            ))
            .children(process_rows)
            .when(more_processes > 0, |d| {
                d.child(muted(format!("{more_processes} more processes")))
            })
            .when(app.kind == AppKind::Kernel, |d| {
                d.child(muted(
                    "The kernel's own memory (pools, drivers, file cache) is in no \
                     process; see the RAM view.",
                ))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    fn units(values: Values, usable_ram: Option<u64>) -> Units {
        Units {
            values,
            usable_ram,
            logical_processors: 8,
        }
    }

    #[test]
    fn exact_shows_bytes_and_cores_percent_shows_shares() {
        let exact = units(Values::Exact, Some(32 * GB));
        assert_eq!(exact.ram(4 * GB), format_bytes(4 * GB));
        // An eighth of 8 processors is one core.
        assert_eq!(exact.cpu(0.125), "1.00");
        assert_eq!(exact.cpu_with_unit(0.125), "1.00 cores");
        assert_eq!(units_label(Values::Exact), "CPU (cores)");
        let percent = units(Values::Percent, Some(32 * GB));
        assert_eq!(percent.ram(4 * GB), "12.5%");
        assert_eq!(percent.cpu(0.115), "11.5%");
    }

    #[test]
    fn ram_stays_in_bytes_without_the_usable_ram() {
        assert_eq!(units(Values::Percent, None).ram(GB), format_bytes(GB));
    }
}
