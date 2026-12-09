//! Small building blocks shared by views: panels, headings, tiles, swatches.

use gpui::{div, prelude::*, px, rgb, Div, ElementId, FontWeight, SharedString, Stateful};

use crate::theme;

pub fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(theme::PANEL))
        .border_1()
        .border_color(rgb(theme::BORDER))
}

pub fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text.into())
}

pub fn kv(key: &'static str, value: String) -> Div {
    div()
        .flex()
        .justify_between()
        .text_sm()
        .child(div().text_color(rgb(theme::TEXT_MUTED)).child(key))
        .child(value)
}

pub fn swatch(color: u32) -> Div {
    div()
        .size(px(10.))
        .flex_none()
        .rounded(px(3.))
        .bg(rgb(color))
}

/// One option of a [`segmented`] control; the caller attaches `on_click`.
pub fn segment(id: impl Into<ElementId>, label: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_0p5()
        .rounded_md()
        .text_xs()
        .cursor_pointer()
        .map(|d| {
            if on {
                d.bg(rgb(theme::SELECTED)).text_color(rgb(theme::TEXT))
            } else {
                d.text_color(rgb(theme::TEXT_MUTED))
                    .hover(|s| s.bg(rgb(theme::PANEL)))
            }
        })
        .child(label)
}

/// A row of mutually exclusive [`segment`]s.
pub fn segmented(options: impl IntoIterator<Item = Stateful<Div>>) -> Div {
    div()
        .flex()
        .p_0p5()
        .rounded_md()
        .bg(rgb(theme::CHROME))
        .border_1()
        .border_color(rgb(theme::BORDER))
        .children(options)
}
