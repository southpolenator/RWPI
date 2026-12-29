//! The tab strip owns table management. Column visibility shares the
//! resizable details pane with application and process inspection.
use super::*;
use gpui_component::{
    checkbox::Checkbox,
    dialog::DialogFooter,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    IconName, Selectable as _, WindowExt as _,
};
use sorting::Id;

pub(super) struct Picker {
    pub open: bool,
    search: Entity<InputState>,
    query: String,
    group: Option<Page>,
}

impl Picker {
    pub fn new(window: &mut Window, cx: &mut Context<ApplicationsView>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter_by_name()));
        cx.subscribe(&search, |view, input, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                view.picker.query = input.read(cx).value().trim().to_lowercase();
                view.detail_scroll = Default::default();
                cx.notify();
            }
        })
        .detach();
        Self {
            open: false,
            search,
            query: String::new(),
            group: None,
        }
    }
    pub fn language_changed(&self, window: &mut Window, cx: &mut App) {
        self.search.update(cx, |input, cx| {
            input.set_placeholder(tr::filter_by_name(), window, cx)
        });
    }
}

struct DragTable(Id, String);
impl Render for DragTable {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_2()
            .bg(rgb(theme::panel()))
            .rounded_md()
            .shadow_md()
            .child(self.1.clone())
    }
}

#[derive(Clone, Copy)]
enum Action {
    Columns,
    Create,
    Duplicate(Id),
    Rename(Id),
    Delete(Id),
    Hide(Id),
    Show(Id),
    Restore,
    Reset(Id),
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Self::Columns => tr::columns(),
            Self::Create => tr::create_table(),
            Self::Duplicate(_) => tr::duplicate_table(),
            Self::Rename(_) => tr::rename_table(),
            Self::Delete(_) => tr::delete_table(),
            Self::Hide(_) => tr::hide_table(),
            Self::Restore | Self::Show(_) => tr::show_all_tables(),
            Self::Reset(_) => tr::reset(),
        }
    }
}

impl ApplicationsView {
    fn choose(&mut self, id: Id, cx: &mut Context<Self>) {
        self.preferences.update(|p| p.activate(id));
        let page = self.preferences.current().page();
        self.show(Some(page), cx);
        cx.emit(ShowPage(page));
    }
    fn pick_columns(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.unselect(cx);
        self.picker.open = open;
        self.picker.group = None;
        self.detail_scroll = Default::default();
        self.picker
            .search
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.focus_table = !open;
        if open {
            self.picker
                .search
                .read(cx)
                .focus_handle(cx)
                .focus(window, cx)
        }
        cx.notify();
    }

    fn handle_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            Action::Columns => self.pick_columns(true, window, cx),
            Action::Create | Action::Duplicate(_) | Action::Rename(_) | Action::Delete(_) => {
                self.table_dialog(action, window, cx)
            }
            Action::Show(id) => self.choose(id, cx),
            Action::Restore => {
                self.preferences.update(|p| p.restore());
                cx.notify()
            }
            Action::Hide(id) => {
                self.preferences.update(|p| p.remove(id, self.present));
                self.choose(self.preferences.active, cx)
            }
            Action::Reset(id) => {
                self.preferences.update(|p| p.reset(id));
                self.update_demands(cx);
                cx.notify()
            }
        }
    }

    fn menu_item(view: WeakEntity<Self>, action: Action, label: String) -> PopupMenuItem {
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            let _ = view.update(cx, |v, cx| v.handle_action(action, window, cx));
        })
    }

    fn table_dialog(&self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let editing = match action {
            Action::Rename(id) | Action::Delete(id) => self.preferences.find(id),
            _ => None,
        };
        let deleting = matches!(action, Action::Delete(_));
        let old = editing.map_or("", |t| t.label()).to_owned();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(tr::name())
                .default_value(old.clone())
        });
        let focus = input.read(cx).focus_handle(cx);
        let view = cx.weak_entity();
        window.open_dialog(cx, move |dialog, _, _| {
            let rename = match action {
                Action::Rename(id) => Some(id),
                _ => None,
            };

            let view = view.clone();
            let input_for_ok = input.clone();
            let submit = move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
                let name = input_for_ok.read(cx).value();
                view.update(cx, |this, cx| {
                    if !deleting && !this.preferences.valid_name(&name, rename) {
                        return false;
                    }
                    match action {
                        Action::Delete(id) => {
                            this.preferences.update(|p| p.remove(id, this.present));
                            this.choose(this.preferences.active, cx)
                        }
                        Action::Rename(id) => {
                            this.preferences.update(|p| p.rename(id, &name));
                            cx.notify()
                        }
                        Action::Create | Action::Duplicate(_) => {
                            let copy = match action {
                                Action::Duplicate(id) => Some(id),
                                _ => None,
                            };
                            let id = this.preferences.update(|p| p.create(&name, copy));
                            this.choose(id, cx);
                            this.pick_columns(true, window, cx);
                        }
                        _ => return false,
                    }
                    true
                })
                .unwrap_or(false)
            };
            dialog
                .centered()
                .w(px(420.))
                .title(action.label())
                .keyboard(true)
                .on_ok(submit.clone())
                .when(deleting, |d| d.child(old.clone()))
                .when(!deleting, |d| {
                    d.child(Input::new(&input))
                        .child(muted(tr::table_name_hint()))
                })
                .footer(
                    DialogFooter::new()
                        .child(
                            Button::new("cancel-table")
                                .label(tr::cancel())
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            Button::new("submit-table")
                                .label(action.label())
                                .when(deleting, |b| b.danger())
                                .when(!deleting, |b| b.primary())
                                .on_click(move |event, window, cx| {
                                    if submit(event, window, cx) {
                                        window.close_dialog(cx)
                                    }
                                }),
                        ),
                )
        });
        if !deleting {
            focus.focus(window, cx)
        }
    }

    fn add_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = Button::new("add-app-table")
            .small()
            .outline()
            .icon(IconName::Plus)
            .tooltip(tr::create_table());
        let hidden: Vec<_> = self
            .preferences
            .tables
            .iter()
            .filter(|t| t.hidden && t.available(self.present))
            .map(|t| (t.id, t.label().to_owned()))
            .collect();
        if hidden.is_empty() {
            return button
                .on_click(
                    cx.listener(|this, _, window, cx| {
                        this.handle_action(Action::Create, window, cx)
                    }),
                )
                .into_any_element();
        }
        let view = cx.weak_entity();
        button
            .dropdown_menu(move |menu, _, cx| {
                let Some(v) = view.upgrade() else { return menu };
                let this = v.read(cx);
                let make = |action: Action| {
                    Self::menu_item(view.clone(), action, action.label().to_owned())
                };
                let mut menu = menu
                    .item(make(Action::Create))
                    .separator()
                    .label(tr::hidden_tables());
                for (id, label) in &hidden {
                    if this.preferences.find(*id).is_some() {
                        menu = menu.item(Self::menu_item(
                            view.clone(),
                            Action::Show(*id),
                            label.clone(),
                        ));
                    }
                }
                menu.separator().item(make(Action::Restore))
            })
            .into_any_element()
    }

    fn tab_menu(&self, id: Id, menu: PopupMenu, view: WeakEntity<Self>) -> PopupMenu {
        let item = |a: Action| Self::menu_item(view.clone(), a, a.label().into());
        let target = view.clone();
        let menu = menu.item(
            PopupMenuItem::new(tr::columns()).on_click(move |_, window, cx| {
                let _ = target.update(cx, |this, cx| {
                    this.choose(id, cx);
                    this.handle_action(Action::Columns, window, cx);
                });
            }),
        );
        let last = self.preferences.visible(self.present).count() <= 1;
        match id {
            Id::Builtin(_) => menu
                .item(item(Action::Duplicate(id)))
                .item(item(Action::Reset(id)))
                .separator()
                .item(item(Action::Hide(id)).disabled(last)),
            Id::Custom(_) => menu
                .item(item(Action::Rename(id)))
                .item(item(Action::Duplicate(id)))
                .separator()
                .item(item(Action::Delete(id)).disabled(last)),
        }
    }

    pub(super) fn tabs(&self, fit: Fit, cx: &mut Context<Self>) -> TabBar {
        let tables: Vec<_> = self.preferences.visible(self.present).collect();
        let ids: Vec<_> = tables.iter().map(|t| t.id).collect();
        let menu_ids = ids.clone();
        let view = cx.weak_entity();
        TabBar::new("app-pages")
            .underline()
            .small()
            .track_scroll(&self.tabs_scroll)
            .menu(self.tabs_scroll.max_offset().x > px(0.))
            .selected_index(
                ids.iter()
                    .position(|id| *id == self.preferences.active)
                    .unwrap_or(0),
            )
            .children(tables.iter().map(|t| {
                let id = t.id;
                let label = t.label().to_owned();
                Tab::new()
                    .label(label.clone())
                    .on_drag(DragTable(id, label), |drag, _, _, cx| {
                        cx.new(|_| DragTable(drag.0, drag.1.clone()))
                    })
                    .on_drop(cx.listener(move |this, drag: &DragTable, _, cx| {
                        this.preferences.update(|p| p.move_tab(drag.0, id));
                        cx.notify()
                    }))
            }))
            .when(!cx.global::<Settings>().processes_tab.is_on(), |tabs| {
                tabs.prefix(
                    div()
                        .flex_none()
                        .pr_3()
                        .child(self.grouping_control(fit, cx)),
                )
            })
            .last_empty_space(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .child(self.add_button(cx)),
            )
            .suffix(self.refresh_stamp(fit, cx))
            .context_menu(move |i, menu, _, cx| {
                let (Some(id), Some(entity)) = (menu_ids.get(i), view.upgrade()) else {
                    return menu;
                };
                entity.read(cx).tab_menu(*id, menu, view.clone())
            })
            .on_click(cx.listener(move |this, i: &usize, _, cx| {
                if let Some(&id) = ids.get(*i) {
                    this.choose(id, cx)
                }
            }))
    }

    pub(super) fn columns_button(&self, fit: Fit, cx: &mut Context<Self>) -> Button {
        Button::new("app-columns")
            .small()
            .outline()
            .icon(Icon::empty().path(crate::assets::COLUMNS_ICON))
            .when(fit != Fit::Narrow, |b| b.label(tr::columns()))
            .tooltip(tr::columns())
            .selected(self.picker.open)
            .on_click(
                cx.listener(|this, _, window, cx| this.pick_columns(!this.picker.open, window, cx)),
            )
    }
    pub(super) fn column_picker(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>();
        let label = self.preferences.current().label();
        let pages = || Page::ALL.into_iter().skip(1).filter(|&p| self.allowed(p));
        let group = self.picker.group.filter(|&p| self.allowed(p));
        let filters = std::iter::once(None)
            .chain(pages().map(Some))
            .enumerate()
            .map(|(i, page)| {
                Button::new(("column-group", i))
                    .small()
                    .outline()
                    .label(page.map_or_else(tr::all, Page::label))
                    .selected(group == page)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.picker.group = page;
                        this.detail_scroll = Default::default();
                        cx.notify();
                    }))
            });
        let header = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .py_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(tr::columns()),
                    )
                    .child(muted(label.to_owned()).flex_1().min_w(px(0.)).truncate())
                    .child(self.close_detail(cx)),
            )
            .child(Input::new(&self.picker.search).small().cleanable(true));
        let mut content = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pb_4()
            .pt_1()
            .child(div().flex().flex_wrap().gap_1().children(filters));
        let visibility = self.visibility();
        let choice = |key: &'static str, label: &'static str, default: bool| {
            let view = cx.weak_entity();
            Checkbox::new(key)
                .small()
                .accessibility_label(label)
                .child(highlight::text(label, &self.picker.query))
                .checked(visibility.visible(key, default))
                .on_change(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        let period = this.since_clear();
                        this.preferences
                            .update(|p| p.toggle_column(p.active, period, key, default));
                        this.update_demands(cx);
                        cx.notify()
                    });
                })
        };
        let matches = |label: &str| label.to_lowercase().contains(&self.picker.query);
        let count = if self.processes {
            ("Pid", "PID")
        } else {
            ("Processes", tr::processes())
        };
        let bar = self
            .preferences
            .current()
            .base
            .is_some_and(|p| self.specs(p, true).1);
        for (key, label, default) in [
            ("Kind", tr::app_type(), settings.type_column.is_on()),
            (count.0, count.1, true),
            ("User", tr::user(), settings.user_column.is_on()),
            ("Bar", tr::bars(), true),
        ] {
            if group.is_none() && (key != "Bar" || bar) && matches(label) {
                content = content.child(choice(key, label, default))
            }
        }
        for page in pages().filter(|p| group.is_none_or(|g| g == *p)) {
            let mut group = false;
            for spec in self.specs(page, true).0.into_iter().skip(1) {
                if !matches(page.label()) && !matches(spec.label) {
                    continue;
                }
                if !group {
                    content = content.child(
                        div()
                            .pt_2()
                            .text_sm()
                            .text_color(rgb(theme::text_muted()))
                            .child(highlight::text(page.label(), &self.picker.query)),
                    );
                    group = true;
                }
                let check = choice(
                    spec.column.key(),
                    spec.label,
                    self.default_column(spec.column),
                );
                content = content.child(
                    div()
                        .id(("pick", spec.column as usize))
                        .child(check)
                        .when_some(spec.tooltip, |d, text| d.tooltip(tooltip::text(text))),
                );
            }
        }
        div().size_full().flex().flex_col().child(header).child(
            scroll_y("column-options", &self.detail_scroll, content)
                .flex_1()
                .w_full(),
        )
    }
}
