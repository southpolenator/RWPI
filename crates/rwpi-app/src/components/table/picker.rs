//! Shared Columns side panel for the single-page tables.
use gpui::{div, prelude::*, px, rgb, Context, Div, Entity, Window};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    input::{Input, InputEvent, InputState},
    table::TableState,
    Disableable as _, Icon, Selectable as _, Sizable as _,
};

use super::{ListColumn, ListTable};
use crate::{
    assets,
    components::{
        scrollbar::{scroll_y, ScrollState},
        widgets::heading,
    },
    i18n as tr, theme,
};

pub struct Picker<V> {
    open: bool,
    input: Entity<InputState>,
    scroll: ScrollState,
    get: fn(&mut V) -> &mut Self,
}

impl<V: 'static> Picker<V> {
    pub fn new(window: &mut Window, cx: &mut Context<V>, get: fn(&mut V) -> &mut Self) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(tr::filter_by_name()));
        cx.subscribe(&input, move |view, _, event: &InputEvent, cx| {
            if let InputEvent::Change = event {
                get(view).scroll = ScrollState::default();
                cx.notify();
            }
        })
        .detach();
        Self {
            open: false,
            input,
            scroll: ScrollState::default(),
            get,
        }
    }

    pub fn language_changed(&self, window: &mut Window, cx: &mut Context<V>) {
        self.input.update(cx, |input, cx| {
            input.set_placeholder(tr::filter_by_name(), window, cx)
        });
    }

    pub fn button(&self, narrow: bool, cx: &Context<V>) -> Button {
        let get = self.get;
        Button::new("list-columns")
            .small()
            .outline()
            .icon(Icon::empty().path(assets::COLUMNS_ICON))
            .when(!narrow, |b| b.label(tr::columns()))
            .tooltip(tr::columns())
            .selected(self.open)
            .on_click(cx.listener(move |view, _, window, cx| {
                let picker = get(view);
                picker.open = !picker.open;
                if picker.open {
                    picker.input.update(cx, |input, cx| {
                        input.set_value("", window, cx);
                        input.focus(window, cx);
                    });
                }
                cx.notify();
            }))
    }

    pub fn panel<C: ListColumn>(
        &self,
        table: &Entity<TableState<ListTable<C>>>,
        extra: Option<Checkbox>,
        change: fn(&mut V, C, bool, &mut Context<V>),
        cx: &Context<V>,
    ) -> Option<Div> {
        if !self.open {
            return None;
        }
        let get = self.get;
        let query = self.input.read(cx).value().trim().to_lowercase();
        let list = table.read(cx).delegate();
        let choices = list
            .available
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, col)| col.label().to_lowercase().contains(&query))
            .map(|(id, col)| {
                let view = cx.weak_entity();
                let checked = list.columns.contains(&col);
                Checkbox::new(("column", id))
                    .small()
                    .accessibility_label(col.label())
                    .child(super::highlight::text(col.label(), &query))
                    .checked(checked)
                    .disabled(checked && list.columns.len() == 1)
                    .on_change(move |_, _, cx| {
                        let _ = view.update(cx, |this, cx| change(this, col, !checked, cx));
                    })
            });
        let content = div()
            .flex()
            .flex_col()
            .gap_2()
            .px_4()
            .pt_1()
            .pb_4()
            .children(extra)
            .children(choices);
        Some(
            div()
                .w(px(300.))
                .max_w(gpui::relative(0.5))
                .flex_none()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(rgb(theme::border()))
                .child(
                    div()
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
                                .justify_between()
                                .when(tr::rtl(), |d| d.flex_row_reverse())
                                .child(heading(tr::columns()))
                                .child(
                                    Button::new("close-columns")
                                        .small()
                                        .ghost()
                                        .icon(Icon::empty().path(assets::CLOSE_ICON))
                                        .tooltip(tr::close())
                                        .on_click(cx.listener(move |view, _, _, cx| {
                                            get(view).open = false;
                                            cx.notify();
                                        })),
                                ),
                        )
                        .child(Input::new(&self.input).small().cleanable(true)),
                )
                .child(
                    scroll_y("list-column-options", &self.scroll, content)
                        .flex_1()
                        .min_h(px(0.)),
                ),
        )
    }
}
