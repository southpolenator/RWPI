//! Small building blocks shared by views: panels, headings, tiles, swatches.

use gpui::{div, prelude::*, px, rgb, Div, FontWeight, SharedString};

use crate::{components::tooltip, i18n as tr, theme};

/// Width of a [`figures`] entry, as the RAM view's category boxes.
const FIGURE_WIDTH: f32 = 300.;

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
        .when(tr::rtl(), |d| d.text_right())
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
}

pub fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .when(tr::rtl(), |d| d.text_right())
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .child(text.into())
}

pub fn kv(key: &'static str, value: String) -> Div {
    div()
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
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

/// One figure of a summary: a label, its value and, muted after it, what it
/// compares with ("of 961 MB").
#[derive(Debug, Clone, PartialEq)]
pub struct Figure {
    pub label: &'static str,
    pub value: String,
    pub of: Option<String>,
    pub tip: Option<String>,
}

impl Figure {
    pub fn new(label: &'static str, value: impl Into<String>) -> Self {
        Self {
            label,
            value: value.into(),
            of: None,
            tip: None,
        }
    }

    pub fn of(mut self, of: Option<String>) -> Self {
        self.of = of;
        self
    }

    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
}

/// Figures in rows, with the label on the leading side.
pub fn figures(id: &'static str, items: Vec<Figure>) -> Div {
    div()
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .flex_wrap()
        .gap_x_10()
        .gap_y_1()
        .children(items.into_iter().enumerate().map(|(i, f)| {
            div()
                .id((id, i))
                .w(px(FIGURE_WIDTH))
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .justify_between()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(f.label),
                )
                .child(
                    div().flex_none().flex().gap_1().child(f.value).children(
                        f.of.map(|of| div().text_color(rgb(theme::text_muted())).child(of)),
                    ),
                )
                .when_some(f.tip, |d, tip| d.tooltip(tooltip::text(tip)))
        }))
}
