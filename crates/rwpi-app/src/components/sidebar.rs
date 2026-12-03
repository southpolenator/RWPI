//! Navigation between views.

use gpui::{div, prelude::*, px, rgb, Div, ElementId, FontWeight, Stateful};

use crate::theme;

/// The sidebar container; add `nav_item`s as children.
pub fn sidebar() -> Div {
    div()
        .w(px(188.))
        .h_full()
        .flex_none()
        .flex()
        .flex_col()
        .gap_0p5()
        .p_2p5()
        .bg(rgb(theme::SIDEBAR))
        .border_r_1()
        .border_color(rgb(theme::BORDER))
        .child(
            div()
                .px_2p5()
                .pt_1()
                .pb_4()
                .font_weight(FontWeight::SEMIBOLD)
                .child("RWPI"),
        )
}

/// A clickable navigation entry; the caller attaches `on_click`.
pub fn nav_item(id: impl Into<ElementId>, label: &'static str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2p5()
        .py_1p5()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .map(|d| {
            if active {
                d.bg(rgb(theme::PANEL)).text_color(rgb(theme::TEXT))
            } else {
                d.text_color(rgb(theme::TEXT_MUTED))
                    .hover(|s| s.bg(rgb(theme::PANEL)))
            }
        })
        .child(label)
}
