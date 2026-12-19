//! Individual processes from the same sample as the grouped Applications table.

use gpui::{div, prelude::*, px, rgb, AnyElement, Context, Div, EventEmitter};
use rwpi_data::model::apps::AppKind;
use rwpi_data::model::process_map::ProcessId;

use super::{
    expanded_process_name, name_cell, process_tooltip, role_badge, table_rows, AppIdentity,
    ApplicationsView, Column, ColumnSpec, Fit, Page, ProcessIdentity, RowCells, RowOptions, Rows,
    Selection, Sort, TableRow, TableSource,
};
use crate::{
    components::{
        choice,
        widgets::{heading, muted, panel},
    },
    i18n as tr, theme,
};

pub struct GroupingChanged;
impl EventEmitter<GroupingChanged> for ApplicationsView {}

impl ProcessIdentity<'_> {
    pub(super) fn is_parent_of(&self, child: &ProcessIdentity) -> bool {
        child.parent_pid != 0
            && child.parent_pid != child.pid
            && self.pid == child.parent_pid
            && self.create_time != 0
            && self.create_time <= child.create_time
            && self.exit.is_none_or(|exit| exit.time >= child.create_time)
    }

    pub(super) fn id(&self) -> ProcessId {
        ProcessId {
            pid: self.pid,
            create_time: self.create_time,
        }
    }
}

pub(super) fn process_rows(
    source: &impl TableSource,
    accounts: &super::Accounts,
    filter: Option<AppKind>,
    query: &str,
    sort: Sort,
    options: RowOptions<'_>,
) -> Rows {
    let query = query.trim().to_lowercase();
    let pid = query.parse::<u32>().ok();
    let mut indices = Vec::new();
    for app in 0..source.app_count() {
        let group = source.app(app);
        if filter.is_some_and(|kind| kind != group.kind) {
            continue;
        }
        let matches_group =
            query.is_empty() || (pid.is_none() && group.name.to_lowercase().contains(&query));
        for &index in group.processes {
            let p = source.process(index);
            let matches = match pid {
                Some(id) => p.pid == id,
                None => matches_group || p.name.to_lowercase().contains(&query),
            };
            if !matches {
                continue;
            }
            indices.push((app, index));
        }
    }
    // Unlike expanded children, all instances compete in a single sort, including
    // workers that exited during the period. Never merge reused PIDs.
    indices.sort_unstable_by(|&(app_a, a), &(app_b, b)| {
        let (x, y) = (source.process(a), source.process(b));
        let order = match sort.column {
            Column::Kind => source.app(app_a).kind.cmp(&source.app(app_b).kind),
            Column::Name => x.name.to_lowercase().cmp(&y.name.to_lowercase()),
            Column::Pid => x.pid.cmp(&y.pid),
            Column::User => {
                super::actions::user(accounts, x.id()).cmp(super::actions::user(accounts, y.id()))
            }
            col => source.compare_processes(a, b, col),
        };
        sort.apply(order).then_with(|| x.id().cmp(&y.id()))
    });
    let rows: Vec<_> = indices
        .into_iter()
        .map(|(app, process)| TableRow::Process { app, process })
        .collect();
    Rows::new(source, accounts, rows, options)
}

// A PID alone can name a different process by the time a sample is taken.
// A period can even contain several instances with the same PID.
fn parent_id<'a, T>(child: &ProcessIdentity<'_>, processes: &'a [T]) -> Option<ProcessId>
where
    ProcessIdentity<'a>: From<&'a T>,
{
    processes
        .iter()
        .map(ProcessIdentity::from)
        .filter(|p| p.is_parent_of(child))
        .max_by_key(|p| p.create_time)
        .map(|p| p.id())
}

impl ApplicationsView {
    pub(super) fn process_targets(&self, index: usize) -> Option<(String, Option<ProcessId>)> {
        let (app, child) = self.identities(*self.rows.get(index)?)?;
        let parent = if self.page == Page::Memory {
            parent_id(&child, &self.memory.as_ref()?.attribution.processes)
        } else if self.page == Page::Power && self.since_clear() {
            parent_id(&child, &self.power_period.as_ref()?.cpu.processes)
        } else if self.since_clear() {
            parent_id(&child, &self.period_data.as_ref()?.cpu.processes)
        } else {
            parent_id(&child, &self.cpu.as_ref()?.processes)
        };
        Some((app.key.to_owned(), parent))
    }

    pub(super) fn go_to(&mut self, target: Selection, cx: &mut Context<Self>) {
        self.set_processes(matches!(target, Selection::Process(_)), cx);
        self.list.cursor = Some(target.clone());
        self.focus_table = true;
        self.list.selected = Some(target);
        self.detail_scroll = Default::default();
        self.reveal = true;
        cx.notify();
    }

    pub fn processes(&self) -> bool {
        self.processes
    }

    pub fn set_processes(&mut self, processes: bool, cx: &mut Context<Self>) {
        if self.processes != processes {
            self.processes = processes;
            self.focus_table = true;
            self.detail_scroll = Default::default();
            std::mem::swap(&mut self.list, &mut self.other_list);
            cx.emit(GroupingChanged);
            cx.notify();
        }
    }

    pub(super) fn grouping_control(&self, fit: Fit, cx: &mut Context<Self>) -> AnyElement {
        let options = [(false, tr::applications()), (true, tr::processes())];
        if fit == Fit::Narrow {
            choice::menu(
                "grouping",
                tr::show(),
                options,
                self.processes,
                cx,
                Self::set_processes,
            )
        } else {
            choice::buttons("grouping", options, self.processes, cx, Self::set_processes)
        }
    }

    pub(super) fn table_rows(&self, source: &impl TableSource) -> Rows {
        let list = &self.list;
        let options = RowOptions {
            selected: list.selected.as_ref(),
            collapsed: self.preferences.tree.then_some(&list.collapsed),
            reveal: self.reveal,
            ancestry: Some(&self.ancestry),
            show_ancestors: self.show_ancestors,
        };
        if self.processes {
            process_rows(
                source,
                &self.accounts,
                list.filter,
                &list.query,
                self.active_sort,
                options,
            )
        } else {
            table_rows(
                source,
                &self.accounts,
                list.filter,
                &list.query,
                self.active_sort,
                &self.expanded,
                options,
            )
        }
    }

    fn process_icon(&self, app: &AppIdentity, process: &ProcessIdentity) -> super::AppIcon {
        super::AppIcon {
            process: self
                .process_icons
                .get(&process.id())
                .cloned()
                .unwrap_or_default(),
            ..app.icon()
        }
    }

    pub(super) fn process_row(&self, row: usize, p: ProcessIdentity, app: AppIdentity) -> RowCells {
        let missing = self
            .tree
            .as_ref()
            .and_then(|tree| tree.branches.get(&p.id()))
            .and_then(|branch| branch.missing_parent);
        let mut tip = process_tooltip(&p);
        if let Some(pid) = missing {
            tip = format!("{} {pid} · {}\n{tip}", tr::parent_pid(), tr::unknown());
        }
        let name = name_cell()
            .id(("process-name", row))
            .gap_2()
            .tooltip(self.row_tooltip(tip))
            .child(self.process_icon(&app, &p));
        let (name, pid) = if self.processes {
            let name = name
                .child(div().min_w(px(0.)).truncate().child(p.name.to_string()))
                .children(p.role.map(role_badge))
                .children(p.exit.as_ref().map(|e| muted(super::exit_label(e))));
            (
                name,
                crate::components::table::cell(p.pid.to_string(), true),
            )
        } else {
            (expanded_process_name(name, &p, app.image), div())
        };
        let name = name.when_some(missing, |d, pid| {
            d.child(
                div()
                    .min_w(px(0.))
                    .truncate()
                    .text_xs()
                    .text_color(rgb(theme::text_muted()))
                    .child(format!("PPID {pid} ?")),
            )
        });
        RowCells::new(name, Some(app.kind), pid).dim(p.exit.is_some())
    }

    // Row indices belong to the displayed sample, which can differ from the
    // latest CPU reading on Memory and Since clear pages.
    fn identities(&self, row: TableRow) -> Option<(AppIdentity<'_>, ProcessIdentity<'_>)> {
        let TableRow::Process { app, process } = row else {
            return None;
        };
        if self.page == Page::Memory {
            let data = &self.memory.as_ref()?.attribution;
            Some((
                data.apps.get(app)?.into(),
                data.processes.get(process)?.into(),
            ))
        } else if self.since_clear() && self.page != Page::Power {
            let data = &self.period_data.as_ref()?.cpu;
            Some((
                data.apps.get(app)?.into(),
                data.processes.get(process)?.into(),
            ))
        } else {
            let data = if self.page == Page::Power && self.since_clear() {
                &self.power_period.as_ref()?.cpu
            } else {
                self.cpu.as_deref()?
            };
            Some((
                data.apps.get(app)?.into(),
                data.processes.get(process)?.into(),
            ))
        }
    }

    pub(super) fn process_detail(
        &self,
        row: TableRow,
        columns: &[ColumnSpec],
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let (app, process) = self.identities(row)?;
        let key = app.key.to_string();
        // Reuse the page's formatted cells, including unavailable and estimated
        // amounts. Skip the PID in the header and the optional trailing bar.
        let cells = self.table_row(usize::MAX, row, cx)?;
        let figures = columns
            .iter()
            .skip(1)
            .zip(cells.process_figures())
            .map(|(column, value)| {
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .child(muted(column.label))
                    .child(
                        div()
                            .flex_none()
                            .w(px(column.width))
                            .h(px(32.))
                            .child(value),
                    )
            });
        let mut detail = panel()
            .child(super::detail_heading(
                process.name,
                self.process_icon(&app, &process),
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .flex_wrap()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .child(muted(format!("PID {}", process.pid)))
                    .child(muted(format!(
                        "{} {}",
                        tr::parent_pid(),
                        match process.parent_pid {
                            0 => "–".to_string(),
                            pid => pid.to_string(),
                        }
                    )))
                    .children(process.role.map(role_badge)),
            ))
            .child(
                div()
                    .id("process-owner")
                    .cursor_pointer()
                    .text_color(rgb(theme::accent()))
                    .text_sm()
                    .hover(|d| d.underline())
                    .child(format!("{} · {}", tr::applications(), app.name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go_to(Selection::App(key.clone()), cx);
                    })),
            )
            .children(
                process
                    .exit
                    .as_ref()
                    .map(|e| muted(super::exit_description(e))),
            )
            .child(div().flex().flex_col().children(figures));
        if self.page == Page::Cpu && !self.since_clear() {
            let TableRow::Process { process: i, .. } = row else {
                return None;
            };
            let p = self.cpu.as_ref()?.processes.get(i)?;
            detail = detail.child(super::cpu::process_threads(p));
        }
        Some(
            detail
                .children(
                    process
                        .window_titles
                        .iter()
                        .map(|title| muted(title.clone())),
                )
                .when_some(process.command_line, |d, line| {
                    d.child(heading(tr::command_lines()))
                        .child(muted(super::wrappable_path(line)))
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::app_cpu::{ExitInfo, ProcessCpu};

    fn process(pid: u32, parent_pid: u32, create_time: u64, exit: Option<u64>) -> ProcessCpu {
        ProcessCpu {
            pid,
            parent_pid,
            create_time,
            exit: exit.map(|time| ExitInfo {
                time,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn parent_must_have_been_alive_when_the_child_started() {
        let child = process(20, 8, 100, None);
        let candidates = [
            process(8, 0, 110, None),
            process(8, 0, 20, Some(90)),
            process(8, 0, 0, None),
            process(5, 0, 50, None),
            process(8, 0, 95, Some(105)),
        ];
        assert_eq!(parent_id(&(&child).into(), &candidates[..4]), None);
        assert_eq!(
            parent_id(&(&child).into(), &candidates),
            Some(ProcessId {
                pid: 8,
                create_time: 95
            })
        );
    }

    #[test]
    fn parent_navigation_requires_a_known_distinct_parent() {
        let sample = [process(8, 0, 50, None), process(0, 0, 1, None)];
        for pid in [0, 20, 9, 8] {
            let child = process(20, pid, 100, None);
            let expected = (pid == 8).then_some(ProcessId {
                pid,
                create_time: 50,
            });
            assert_eq!(parent_id(&(&child).into(), &sample), expected);
        }
    }
}
