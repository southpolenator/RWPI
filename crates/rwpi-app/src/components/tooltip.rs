//! Plain text and column header tooltips. GPUI provides the hover hook.

use gpui::{
    div, prelude::*, px, rems, rgb, svg, AnyView, App, Context, Div, FontWeight, Pixels,
    SharedString, Window,
};

use crate::{i18n as tr, theme};

/// Long text (command lines, explanations) wraps at this width instead of running
/// off the window.
const MAX_WIDTH: f32 = 560.;

struct TextTooltip(SharedString);

fn panel() -> Div {
    div()
        .when(tr::rtl(), |d| d.text_right())
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::panel()))
        .text_xs()
        .text_color(rgb(theme::text()))
}

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        panel()
            .max_w(px(MAX_WIDTH))
            .px_2()
            .py_1()
            .child(self.0.clone())
    }
}

#[derive(Clone)]
pub struct Header {
    pub title: &'static str,
    pub explanation: Option<&'static str>,
    pub icon: &'static str,
    pub total: Option<SharedString>,
    pub legend: Option<fn() -> Div>,
}

impl Header {
    pub fn new(title: &'static str, explanation: Option<&'static str>, icon: &'static str) -> Self {
        Self {
            title,
            explanation: explanation.filter(|&text| !text.is_empty() && text != title),
            icon,
            total: None,
            legend: None,
        }
    }

    pub fn builder(self) -> impl Fn(&mut Window, &mut App) -> AnyView {
        move |_, cx| cx.new(|_| self.clone()).into()
    }
}

impl Render for Header {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let width = px(460.).min(window.viewport_size().width - px(24.));
        // The tooltip is measured at minimum content size. Give long
        // paragraphs a definite width so their wrapped height is included.
        let inner = width - px(2.) - window.rem_size() * 1.5;
        let body = |text: SharedString| {
            let long = text.lines().any(|line| line_width(line, window) > inner);
            div()
                .whitespace_normal()
                .when(long, |d| d.w(inner))
                .child(wrapped(text, inner, window))
        };
        panel()
            .max_w(width)
            .px_3()
            .py_2()
            .shadow_md()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .child(
                        svg()
                            .path(self.icon)
                            .size(px(16.))
                            .flex_none()
                            .text_color(rgb(theme::accent())),
                    )
                    .child(
                        div()
                            .min_w(px(0.))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title),
                    ),
            )
            .children(self.explanation.map(|s| body(s.into())))
            .when_some(self.legend, |d, legend| d.child(legend()))
            .when_some(self.total.clone(), |d, text| {
                d.child(
                    div()
                        .mt_1()
                        .pt_2()
                        .border_t_1()
                        .border_color(rgb(theme::border()))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(tr::total()))
                        .child(body(text)),
                )
            })
    }
}

// GPUI wraps shaped glyphs in paint order. Break long RTL paragraphs in
// reading order first, leaving paths and other unbroken tokens to GPUI.
fn wrap_rtl(text: &str, fits: impl Fn(&str) -> bool) -> String {
    let mut result = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            result.push('\n');
        }
        if !line.contains(|c: char| ('\u{0590}'..='\u{06ff}').contains(&c)) {
            result.push_str(line);
            continue;
        }
        let mut start = 0;
        let mut previous = 0;
        for end in line.match_indices(' ').map(|(i, _)| i).chain([line.len()]) {
            if previous > start && !fits(&line[start..end]) {
                result.push_str(&line[start..previous]);
                result.push('\n');
                start = previous + 1;
            }
            previous = end;
        }
        result.push_str(&line[start..]);
    }
    result
}

fn line_width(line: &str, window: &Window) -> Pixels {
    let run = window.text_style().to_run(line.len());
    let font_size = rems(0.75).to_pixels(window.rem_size());
    window
        .text_system()
        .shape_line(line.to_owned().into(), font_size, &[run], None)
        .width
}

fn wrapped(text: SharedString, width: Pixels, window: &Window) -> SharedString {
    if tr::rtl() {
        wrap_rtl(&text, |line| line_width(line, window) <= width).into()
    } else {
        text
    }
}

/// Tooltip builder for `.tooltip(...)` showing `text`.
pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| {
        let width = px(MAX_WIDTH - 2.) - window.rem_size();
        let text = wrapped(text.clone(), width, window);
        cx.new(|_| TextTooltip(text)).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtl_wrap_keeps_reading_order_and_existing_breaks() {
        assert_eq!(
            wrap_rtl(
                "ذاكرة GPU في النظام\n\nrwpi-service.exe",
                |s| s.chars().count() <= 9
            ),
            "ذاكرة GPU\nفي النظام\n\nrwpi-service.exe"
        );
    }
}
