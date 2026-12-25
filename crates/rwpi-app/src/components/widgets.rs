//! Small building blocks shared by views: panels, headings, tiles, swatches.

use gpui::{div, prelude::*, px, rgb, Div, FontWeight, SharedString};

use crate::{i18n as tr, theme};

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

/// A column total with its comparison and explanation for the heading tooltip.
#[derive(Debug, Clone, PartialEq)]
pub struct Figure<C> {
    pub column: C,
    pub label: &'static str,
    pub value: String,
    pub of: Option<String>,
    pub tip: Option<String>,
}

impl<C> Figure<C> {
    pub fn new(column: C, label: &'static str, value: impl Into<String>) -> Self {
        Self {
            column,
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

    pub fn detail(&self) -> String {
        let mut detail = format!("{}  {}", self.label, self.value);
        if let Some(of) = &self.of {
            detail.push(' ');
            detail.push_str(of);
        }
        if let Some(tip) = &self.tip {
            detail.push('\n');
            detail.push_str(tip);
        }
        detail
    }

    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.tip = Some(tip.into());
        self
    }
}
