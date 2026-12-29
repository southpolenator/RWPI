//! Individual processes from the same sample as the grouped Applications table.

use gpui::{div, prelude::*, px, rgb, AnyElement, Context, Div, EventEmitter};
use rwpi_data::collectors::{icon::local_path, process_control::FileAction, system};
use rwpi_data::model::app_cpu::AppsCpu;
use rwpi_data::model::apps::{service_name, AppKind, Service};
use rwpi_data::model::attribution::Attribution;
use rwpi_data::model::process_map::ProcessId;

use super::{
    expanded_process_name, highlight, name_cell, process_tooltip, role_badge, table_rows,
    AppIdentity, ApplicationsView, Column, ColumnSpec, Fit, Page, ProcessIdentity, RowCells,
    RowOptions, Rows, Selection, Sort, TableRow, TableSource,
};
use crate::{
    components::{
        choice,
        widgets::{heading, kv, muted, panel},
    },
    i18n as tr,
    provider::apps::Part,
    theme,
};

pub struct GroupingChanged;
impl EventEmitter<GroupingChanged> for ApplicationsView {}

fn started(create_time: u64) -> Div {
    let time = (create_time != 0)
        .then(|| system::local_date_time(create_time))
        .flatten()
        .map_or_else(|| tr::unknown().to_string(), |t| t.with_seconds());
    kv(tr::started(), time)
}

// Filters and collapsed branches can hide a running process, and a cached
// page can predate it. Use the latest full list. In the same pass the memory
// scan follows the CPU reading and can include processes started since.
pub(super) fn has_ended(
    id: ProcessId,
    cpu: Option<&Part<AppsCpu>>,
    memory: Option<&Part<Attribution>>,
) -> bool {
    if let Some(scan) = memory.filter(|scan| cpu.is_none_or(|c| c.seq <= scan.seq)) {
        return !scan
            .value
            .processes
            .iter()
            .any(|p| ProcessIdentity::from(p).id() == id);
    }
    cpu.is_some_and(|c| {
        !c.value
            .processes
            .iter()
            .any(|p| p.exit.is_none() && ProcessIdentity::from(p).id() == id)
    })
}

pub(super) fn ended_detail(id: ProcessId) -> Div {
    panel()
        .child(heading(format!("{} · PID {}", tr::exited(), id.pid)))
        .child(started(id.create_time))
}

fn executable(path: Option<&str>) -> Div {
    let section = div().flex().flex_col().gap_1().child(heading(tr::path()));
    let Some(path) = path.filter(|p| !p.is_empty()) else {
        return section.child(muted(tr::unknown()));
    };
    let link = |id: &'static str, label: &'static str| {
        div()
            .id(id)
            .text_sm()
            .cursor_pointer()
            .text_color(rgb(theme::accent()))
            .hover(|d| d.underline())
            .child(label)
    };
    // Keep wrapping hints out of the clipboard and shell arguments.
    let copy = path.to_owned();
    let actions = div()
        .flex()
        .flex_wrap()
        .gap_3()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .child(
            link("copy-process-path", tr::copy_path()).on_click(move |_, _, cx| {
                super::actions::copy_path(&copy, cx);
            }),
        )
        .when(local_path(path), |d| {
            let path = path.to_owned();
            d.child(
                link("open-process-folder", tr::open_file_location()).on_click(
                    move |_, window, cx| {
                        super::actions::run_file_action(
                            FileAction::OpenLocation,
                            path.clone(),
                            window,
                            cx,
                        );
                    },
                ),
            )
        });
    section
        .child(muted(super::wrappable_path(path)))
        .child(actions)
}

fn hosted_services(services: Option<&[Service]>) -> Div {
    match services {
        None => kv(tr::services(), tr::unknown().into()),
        Some([]) => kv(tr::services(), tr::none().into()),
        Some(services) => div()
            .flex()
            .flex_col()
            .gap_1()
            .child(heading(tr::services()))
            .children(services.iter().map(|s| {
                let display = service_name(s);
                muted(if display == s.name {
                    s.name.clone()
                } else {
                    format!("{display} ({})", s.name)
                })
            })),
    }
}

impl<'a> ProcessIdentity<'a> {
    fn matching_field(&self, query: &str) -> Option<&'a str> {
        std::iter::once(self.name)
            .chain(self.path)
            .find(|s| s.to_lowercase().contains(query))
    }

    pub(super) fn matches_query(&self, query: &str) -> bool {
        self.matching_field(query).is_some()
    }

    pub(super) fn search_label(&self, query: &str, owner: Option<&str>) -> AnyElement {
        highlight::name(self.name, query, || {
            self.path
                .filter(|p| p.to_lowercase().contains(query))
                .or(owner)
        })
    }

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
                None => matches_group || p.matches_query(&query),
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
        let parent = if self.anchor() == Page::Memory {
            parent_id(&child, &self.memory.as_ref()?.attribution.processes)
        } else if self.anchor() == Page::Power && self.since_clear() {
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
        self.picker.open = false;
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
            self.update_demands(cx);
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
                false,
                options,
                self.processes,
                cx,
                Self::set_processes,
            )
        } else {
            choice::buttons("grouping", options, self.processes, cx, Self::set_processes)
        }
    }

    pub(super) fn ordered_rows(&self, source: &impl TableSource) -> Rows {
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

    pub(super) fn app_label(&self, row: usize, app: &AppIdentity) -> AnyElement {
        let query = &self.list.query;
        highlight::name(app.name, query, || {
            let &TableRow::App(index) = self.rows.get(row)? else {
                return None;
            };
            app.processes.iter().find_map(|&process| {
                let (_, p) = self.identities(TableRow::Process {
                    app: index,
                    process,
                })?;
                p.matching_field(query)
            })
        })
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
        let query = self.list.query.as_str();
        let (name, pid) = if self.processes {
            let by_pid = query.parse::<u32>().ok();
            let name_query = if by_pid.is_some() { "" } else { query };
            let name = name
                .child(
                    div()
                        .min_w(px(0.))
                        .truncate()
                        .child(p.search_label(name_query, Some(app.name))),
                )
                .children(p.role.map(role_badge))
                .children(p.exit.as_ref().map(|e| muted(super::exit_label(e))));
            let pid = p.pid.to_string();
            let hits = (by_pid == Some(p.pid))
                .then_some(0..pid.len())
                .into_iter()
                .collect();
            (
                name,
                crate::components::table::cell_content(highlight::marked(pid, hits), true),
            )
        } else {
            (expanded_process_name(name, &p, app.image, query), div())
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
        if self.anchor() == Page::Memory {
            let data = &self.memory.as_ref()?.attribution;
            Some((
                data.apps.get(app)?.into(),
                data.processes.get(process)?.into(),
            ))
        } else if self.since_clear() && self.anchor() != Page::Power {
            let data = &self.period_data.as_ref()?.cpu;
            Some((
                data.apps.get(app)?.into(),
                data.processes.get(process)?.into(),
            ))
        } else {
            let data = if self.anchor() == Page::Power && self.since_clear() {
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

    pub(super) fn row_detail(
        &self,
        row: TableRow,
        columns: &[ColumnSpec],
        cx: &mut Context<Self>,
    ) -> Option<Div> {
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
        if let TableRow::App(i) = row {
            let source = self.cpu_source()?;
            let app = source.app(i);
            return Some(
                panel()
                    .child(super::app_header(
                        app.name,
                        app.kind,
                        app.processes.len(),
                        app.path,
                        &[],
                    ))
                    .child(div().flex().flex_col().children(figures)),
            );
        }
        let (app, process) = self.identities(row)?;
        let key = app.key.to_string();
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
            .child(started(process.create_time))
            .children(
                self.inspection
                    .panel(process.id(), process.exit.is_some(), cx),
            )
            .child(executable(process.path))
            .child(hosted_services(process.services))
            .child(div().flex().flex_col().children(figures));
        if self.page == Page::Network && !self.since_clear() {
            detail = detail.child(super::network::socket_table(self));
        }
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
                .child(heading(tr::command_lines()))
                .child(muted(
                    process
                        .command_line
                        .filter(|line| !line.is_empty())
                        .map_or_else(|| tr::unknown().to_string(), super::wrappable_path),
                )),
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
    fn missing_row_checks_the_latest_complete_sample_by_instance() {
        use rwpi_data::model::attribution::ProcessAttribution;
        let id = ProcessId {
            pid: 42,
            create_time: 10,
        };
        let mut cpu = Part {
            seq: 2,
            taken: std::time::Instant::now(),
            value: AppsCpu {
                processes: vec![process(42, 0, 10, Some(15)), process(42, 0, 20, None)],
                ..Default::default()
            }
            .into(),
        };
        let mut scan = Part {
            seq: 1,
            taken: cpu.taken,
            value: Attribution {
                processes: vec![ProcessAttribution {
                    pid: 42,
                    create_time: 10,
                    ..Default::default()
                }],
                ..Default::default()
            }
            .into(),
        };
        assert!(!has_ended(id, None, None));
        assert!(!has_ended(id, None, Some(&scan)));
        assert!(has_ended(id, Some(&cpu), Some(&scan)));
        std::sync::Arc::make_mut(&mut cpu.value).processes.remove(0);
        assert!(has_ended(id, Some(&cpu), None));
        let replacement = ProcessId {
            create_time: 20,
            ..id
        };
        assert!(!has_ended(replacement, Some(&cpu), Some(&scan)));
        scan.seq = 2;
        assert!(has_ended(replacement, Some(&cpu), Some(&scan)));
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
