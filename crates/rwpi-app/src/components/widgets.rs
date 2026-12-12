//! Small building blocks shared by views: panels, headings, tiles, swatches.

use gpui::{div, prelude::*, px, rgb, Div, FontWeight, SharedString};

use crate::theme;

pub fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(theme::panel()))
        .border_1()
        .border_color(rgb(theme::border()))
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
        .text_color(rgb(theme::text_muted()))
        .child(text.into())
}

pub fn kv(key: &'static str, value: String) -> Div {
    div()
        .flex()
        .justify_between()
        .text_sm()
        .child(div().text_color(rgb(theme::text_muted())).child(key))
        .child(value)
}

pub fn swatch(color: u32) -> Div {
    div()
        .size(px(10.))
        .flex_none()
        .rounded(px(3.))
        .bg(rgb(color))
}
