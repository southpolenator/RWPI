//! Freeze the exact instances in the displayed row before opening a menu or
//! confirmation. A refresh may reorder the table or regroup an application.
use gpui::{div, prelude::*, px, rgb, svg, ClipboardItem, Context, PromptLevel, Window};
use gpui_component::{
    button::{Button, ButtonVariants},
    dialog::DialogFooter,
    menu::PopupMenuItem,
    WindowExt,
};
use rwpi_data::collectors::icon::local_path;
use rwpi_data::collectors::process_control::{self, Accounts, FileAction};
use rwpi_data::model::process_map::ProcessId;

use super::{ApplicationsView, ProcessIdentity, Selection, TableRow, TableSource, MAIN_ROLE};
use crate::{assets::SHIELD_ICON, components::widgets::kv, i18n as tr, theme};

#[derive(Clone)]
pub(super) struct Target {
    pub selection: Selection,
    pub destination: Option<Selection>,
    /// The displayed process's image, or the application's jump target's image.
    pub path: Option<String>,
    pub name: String,
    pub user: String,
    pub(super) ids: Vec<ProcessId>,
    pub admin: bool,
    pub enabled: bool,
}

pub(super) fn user(accounts: &Accounts, id: ProcessId) -> &str {
    accounts
        .get(&id)
        .and_then(|a| a.name.as_deref())
        .unwrap_or_else(|| tr::unknown())
}

fn users<'a>(processes: impl Iterator<Item = ProcessIdentity<'a>>, accounts: &Accounts) -> String {
    let mut names = processes
        .map(|p| user(accounts, p.id()))
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names.join(", ")
}

pub(super) fn app_users(source: &impl TableSource, app: usize, accounts: &Accounts) -> String {
    let app = source.app(app);
    users(
        app.processes
            .iter()
            .map(|&i| source.process(i))
            .filter(|p| app.exited || p.exit.is_none()),
        accounts,
    )
}

impl Target {
    fn scope(&self) -> (&'static str, String) {
        match self.ids.as_slice() {
            [id] => ("PID", id.pid.to_string()),
            ids => (tr::processes(), ids.len().to_string()),
        }
    }

    pub(super) fn of(
        source: &impl TableSource,
        row: TableRow,
        accounts: &Accounts,
    ) -> Option<Self> {
        let (selection, destination, path, name, user, ids) = match row {
            TableRow::App(index) => {
                let app = source.app(index);
                let mut ids = Vec::with_capacity(app.processes.len());
                // Prefer a known main process, then the application's own
                // executable. The oldest instance breaks ties independently of sort.
                let main = app
                    .processes
                    .iter()
                    .map(|&i| source.process(i))
                    .inspect(|p| {
                        if p.exit.is_none() {
                            ids.push(p.id());
                        }
                    })
                    .min_by_key(|p| {
                        (
                            p.exit.is_some(),
                            p.role != Some(MAIN_ROLE),
                            !p.name.eq_ignore_ascii_case(app.image),
                            p.create_time,
                            p.pid,
                        )
                    });
                (
                    Selection::App(app.key.to_owned()),
                    main.as_ref().map(|p| Selection::Process(p.id())),
                    main.and_then(|p| p.path),
                    app.name.to_string(),
                    app_users(source, index, accounts),
                    ids,
                )
            }
            TableRow::Process { app, process } => {
                let p = source.process(process);
                let ids = if p.exit.is_none() {
                    vec![p.id()]
                } else {
                    Vec::new()
                };
                (
                    Selection::Process(p.id()),
                    Some(Selection::App(source.app(app).key.to_owned())),
                    p.path,
                    p.name.to_owned(),
                    user(accounts, p.id()).to_owned(),
                    ids,
                )
            }
            TableRow::Ancestor(_) | TableRow::Exited { .. } | TableRow::Totals => return None,
        };
        let enabled = !ids.is_empty()
            && ids.iter().all(|&id| {
                process_control::eligible(id) && !accounts.get(&id).is_some_and(|a| a.critical)
            });
        let admin = enabled
            && ids
                .iter()
                .any(|id| !accounts.get(id).is_some_and(|a| a.can_end_unelevated));
        Some(Self {
            selection,
            destination,
            path: path.filter(|p| !p.is_empty()).map(str::to_owned),
            name,
            user,
            ids,
            admin,
            enabled,
        })
    }
}

pub(super) fn copy_path(path: &str, cx: &mut gpui::App) {
    cx.write_to_clipboard(ClipboardItem::new_string(path.to_owned()));
}

pub(super) fn copy_path_item(path: Option<&str>) -> PopupMenuItem {
    let item = PopupMenuItem::new(tr::copy_path());
    let Some(path) = path.map(str::to_owned) else {
        return item.disabled(true);
    };
    item.on_click(move |_, _, cx| copy_path(&path, cx))
}

fn file_label(action: FileAction) -> &'static str {
    match action {
        FileAction::OpenLocation => tr::open_file_location(),
        FileAction::Properties => tr::file_properties(),
    }
}

pub(crate) fn file_item(action: FileAction, path: Option<&str>) -> PopupMenuItem {
    let item = PopupMenuItem::new(file_label(action));
    let Some(path) = path.filter(|p| local_path(p)).map(str::to_owned) else {
        return item.disabled(true);
    };
    item.on_click(move |_, window, cx| run_file_action(action, path.clone(), window, cx))
}

pub(super) fn run_file_action(
    action: FileAction,
    path: String,
    window: &mut Window,
    cx: &mut gpui::App,
) {
    let label = file_label(action);
    window
        .spawn(cx, async move |cx| {
            if let Err(error) = cx.background_spawn(async move { action.run(path) }).await {
                let message = tr::action_failed(label, error);
                let _ = cx
                    .prompt(PromptLevel::Critical, &message, None, &[tr::close()])
                    .await;
            }
        })
        .detach();
}

impl ApplicationsView {
    pub(super) fn confirm_end(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ending || !target.enabled {
            return;
        }
        let view = cx.entity().downgrade();
        let focus = cx.focus_handle();
        let end_focus = focus.clone();
        window.open_dialog(cx, move |dialog, _, _| {
            let (label, value) = target.scope();
            let details = div()
                .flex()
                .flex_col()
                .gap_1()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(rgb(theme::chrome()))
                .child(kv(tr::user(), super::wrappable_path(&target.user)).gap_3())
                .child(kv(label, value));
            let content = div()
                .flex()
                .flex_col()
                .gap_3()
                .text_sm()
                .when(tr::rtl(), |d| d.text_right())
                .child(details)
                .child(tr::end_warning())
                .when(target.admin, |d| {
                    d.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(tr::rtl(), |d| d.flex_row_reverse())
                            .child(
                                svg()
                                    .path(SHIELD_ICON)
                                    .flex_none()
                                    .size(px(16.))
                                    .text_color(rgb(theme::warning())),
                            )
                            .child(tr::end_admin()),
                    )
                });
            let view = view.clone();
            let title = tr::end_question(&target.name);
            let target = target.clone();
            let end = move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut gpui::App| {
                let _ = view.update(cx, |view, cx| view.end_task(target.clone(), window, cx));
                true
            };
            dialog
                .centered()
                .w(px(412.))
                .close_button(false)
                .title(title)
                .child(content)
                .keyboard(true)
                .on_ok(end.clone())
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-end")
                                .label(tr::cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("end-task")
                                .track_focus(&end_focus)
                                .danger()
                                .label(tr::end_task())
                                .on_click(move |event, window, cx| {
                                    window.close_dialog(cx);
                                    end(event, window, cx);
                                }),
                        ),
                )
        });
        focus.focus(window, cx);
    }

    fn end_task(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        if self.ending {
            return;
        }
        self.ending = true;
        self.focus_table = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { crate::terminate::end(&target.ids, target.admin) })
                .await;
            if let Err(error) = result {
                let message = tr::action_failed(tr::end_task(), error);
                let _ = cx
                    .prompt(PromptLevel::Critical, &message, None, &[tr::close()])
                    .await;
            }
            let _ = this.update(cx, |view, cx| {
                view.ending = false;
                view.refresh(cx);
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{cpu, AppCpu, AppsCpu, ExitInfo, ProcessCpu};
    use super::*;
    use rwpi_data::collectors::process_control::Account;

    #[test]
    fn jumps_use_the_live_main_instance_and_its_owning_application() {
        let process = |pid, create_time, name: &str, role: Option<&str>| ProcessCpu {
            pid,
            create_time,
            name: name.into(),
            role: role.map(str::to_owned),
            ..Default::default()
        };
        let mut data = AppsCpu {
            apps: vec![AppCpu {
                key: "editor".into(),
                image: "Editor.exe".into(),
                processes: vec![0, 1, 2, 3],
                ..Default::default()
            }],
            processes: vec![
                process(300, 1, "helper.exe", None),
                process(400, 4, "Editor.exe", None),
                process(500, 2, "editor.exe", None),
                process(600, 5, "Editor.exe", Some(MAIN_ROLE)),
            ],
            ..Default::default()
        };
        let target = |data: &AppsCpu, row| {
            Target::of(&cpu::Source { cpu: data }, row, &Accounts::new()).expect("selectable row")
        };
        data.processes[0].path = Some(r"C:\Tools\helper.exe".into());
        assert_eq!(target(&data, TableRow::App(0)).path, None);
        let path = r"C:\My Editor\Editor.exe";
        data.processes[3].path = Some(path.into());
        let app = target(&data, TableRow::App(0));
        let main = target(&data, TableRow::Process { app: 0, process: 3 });
        let child = target(&data, TableRow::Process { app: 0, process: 0 });
        // A refresh while the menu is open must not redirect any action.
        data.processes[3].create_time = 9;
        data.processes[3].path = Some(r"C:\Other\reused.exe".into());
        assert_eq!(child.path.as_deref(), Some(r"C:\Tools\helper.exe"));
        assert_eq!(app.path.as_deref(), Some(path));
        assert_eq!(main.path.as_deref(), Some(path));
        assert_eq!(app.destination, Some(main.selection));
        assert_eq!(main.destination, Some(app.selection));

        data.processes[3].exit = Some(ExitInfo::default());
        let fallback = target(&data, TableRow::Process { app: 0, process: 2 });
        assert_eq!(
            target(&data, TableRow::App(0)).destination,
            Some(fallback.selection)
        );
    }

    #[test]
    fn a_group_requires_elevation_if_any_live_member_does() {
        let process = |pid, time, exited: bool| ProcessCpu {
            pid,
            create_time: time,
            exit: exited.then(ExitInfo::default),
            ..Default::default()
        };
        let data = AppsCpu {
            processes: vec![
                process(101, 20, false),
                process(103, 30, false),
                process(101, 10, true),
            ],
            apps: vec![AppCpu {
                processes: vec![0, 1, 2],
                ..Default::default()
            }],
            ..Default::default()
        };
        let source = cpu::Source { cpu: &data };
        let first = source.process(0).id();
        let second = source.process(1).id();
        let mine = Account {
            name: Some("me".into()),
            can_end_unelevated: true,
            critical: false,
        };
        let mut accounts = Accounts::from([(first, mine.clone()), (second, mine)]);
        let app =
            |accounts: &Accounts| Target::of(&source, TableRow::App(0), accounts).expect("app");
        let child = |process, accounts: &Accounts| {
            Target::of(&source, TableRow::Process { app: 0, process }, accounts).expect("child")
        };
        let original = app(&accounts);
        assert!(original.enabled && !original.admin);
        assert_eq!(original.ids, [first, second]);
        assert_eq!(original.scope(), (tr::processes(), "2".into()));
        assert_eq!(child(0, &accounts).scope(), ("PID", "101".into()));
        assert_eq!(original.user, "me");
        assert!(!child(2, &accounts).enabled);
        accounts.remove(&second);
        assert!(app(&accounts).admin);
        accounts.insert(
            second,
            Account {
                name: Some("other".into()),
                ..Default::default()
            },
        );
        assert!(app(&accounts).admin);
        assert_eq!(app(&accounts).user, "me, other");
        assert!(!child(0, &accounts).admin);
        assert_eq!(child(0, &accounts).ids, [first]);
        assert!(child(1, &accounts).admin);
        accounts.get_mut(&second).expect("second").critical = true;
        assert!(!app(&accounts).enabled);
        assert!(!child(1, &accounts).enabled);
        assert!(Target::of(&source, TableRow::Totals, &accounts).is_none());
        assert!(Target::of(&source, TableRow::Exited { app: 0 }, &accounts).is_none());
    }
}
