//! One of a few options, as gpui-component draws them: a group of buttons, the
//! chosen one selected, or, where there is no room, a button naming the choice
//! that opens a menu of them; an on/off option as a switch. Every view's options
//! use it, so they look alike (and change look together, with the theme).

use crate::{i18n as tr, theme};
use std::rc::Rc;

use gpui::{div, prelude::*, rgb, AnyElement, Context, Div, ElementId, SharedString};
use gpui_component::{
    button::{Button, ButtonGroup, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    Selectable as _, Sizable as _,
};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Period {
    #[default]
    LastRefresh,
    SinceClear,
}

/// Each view owns its own accumulation and clear boundary.
pub fn period<V: 'static>(
    current: Period,
    cx: &mut Context<V>,
    pick: fn(&mut V, Period, &mut Context<V>),
    clear: fn(&mut V, &mut Context<V>),
) -> Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_none()
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .items_center()
                .gap_2()
                .child(super::widgets::muted(tr::period()))
                .child(buttons(
                    "period",
                    [
                        (Period::LastRefresh, tr::last_refresh()),
                        (Period::SinceClear, tr::since_clear()),
                    ],
                    current,
                    cx,
                    pick,
                )),
        )
        .when(current == Period::SinceClear, |d| {
            d.child(
                Button::new("clear")
                    .small()
                    .ghost()
                    .label(tr::clear())
                    .tooltip(tr::clear_tip())
                    .on_click(cx.listener(move |this, _, _, cx| clear(this, cx))),
            )
        })
}

/// Called with the option the user picked.
type Pick<V, T> = Rc<dyn Fn(&mut V, T, &mut Context<V>)>;

/// The options as a button group, the one equal to `current` selected.
pub fn buttons<V: 'static, T: Copy + PartialEq + 'static>(
    id: &'static str,
    options: impl IntoIterator<Item = (T, impl Into<SharedString>)>,
    current: T,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, T, &mut Context<V>) + 'static,
) -> AnyElement {
    let mut options: Vec<(T, SharedString)> = options
        .into_iter()
        .map(|(value, label)| (value, label.into()))
        .collect();
    if tr::rtl() {
        options.reverse();
    }
    let values: Vec<T> = options.iter().map(|(value, _)| *value).collect();
    let pick: Pick<V, T> = Rc::new(pick);
    ButtonGroup::new(id)
        .small()
        .outline()
        .children(options.into_iter().enumerate().map(|(i, (value, label))| {
            // The selected background is only a shade lighter: the others'
            // muted text is what tells the choice (as in the design).
            Button::new(ElementId::from((id, i)))
                .label(label)
                .selected(value == current)
                .when(value != current, |b| b.text_color(rgb(theme::text_muted())))
        }))
        .on_click(cx.listener(move |this, clicked: &Vec<usize>, _, cx| {
            if let Some(&value) = clicked.first().and_then(|&i| values.get(i)) {
                pick(this, value, cx);
            }
        }))
        .into_any_element()
}

/// A button reading "`label`: <current option>" that opens a menu of the
/// options, the current one checked.
pub fn menu<V: 'static, T: Copy + PartialEq + 'static>(
    id: &'static str,
    label: &'static str,
    short: bool,
    options: impl IntoIterator<Item = (T, impl Into<SharedString>)>,
    current: T,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, T, &mut Context<V>) + 'static,
) -> AnyElement {
    let options: Vec<(T, SharedString)> = options
        .into_iter()
        .map(|(value, label)| (value, label.into()))
        .collect();
    let chosen = options
        .iter()
        .find(|(value, _)| *value == current)
        .map_or_else(SharedString::default, |(_, text)| text.clone());
    let pick: Pick<V, T> = Rc::new(pick);
    let view = cx.entity().downgrade();
    let full = format!("{label}: {chosen}");
    Button::new(id)
        .small()
        .outline()
        .map(|button| {
            if short {
                button.label(chosen).tooltip(full)
            } else {
                button.label(full)
            }
        })
        .dropdown_caret(true)
        .dropdown_menu(move |menu, _, _| {
            let menu = menu.scrollable(options.len() > 10);
            options.iter().fold(menu, |menu, (value, text)| {
                let (value, view, pick) = (*value, view.clone(), pick.clone());
                menu.item(
                    PopupMenuItem::new(text.clone())
                        .checked(value == current)
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| pick(this, value, cx));
                        }),
                )
            })
        })
        .into_any_element()
}

/// An on/off option as gpui-component's switch, with "On" or "Off" after it.
pub fn switch<V: 'static>(
    id: &'static str,
    on: bool,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, bool, &mut Context<V>) + 'static,
) -> AnyElement {
    labeled_switch(id, if on { tr::on() } else { tr::off() }, on, cx, pick)
}

pub fn labeled_switch<V: 'static>(
    id: &'static str,
    label: &'static str,
    on: bool,
    cx: &mut Context<V>,
    pick: impl Fn(&mut V, bool, &mut Context<V>) + 'static,
) -> AnyElement {
    let view = cx.entity().downgrade();
    Switch::new(id)
        .checked(on)
        .small()
        .label(label)
        .on_change(move |&on, _, cx| {
            let _ = view.update(cx, |this, cx| pick(this, on, cx));
        })
        .into_any_element()
}
