//! Plain text tooltips. GPUI only provides the hook (`.tooltip(builder)`); the
//! tooltip itself is a view.

use gpui::{div, prelude::*, px, rems, rgb, AnyView, App, Context, SharedString, Window};

use crate::{i18n as tr, theme};

/// Long text (command lines, explanations) wraps at this width instead of running
/// off the window.
const MAX_WIDTH: f32 = 560.;

struct TextTooltip(SharedString);

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(MAX_WIDTH))
            .when(tr::rtl(), |d| d.text_right())
            .px_2()
            .py_1()
            .rounded_md()
            .border_1()
            .border_color(rgb(theme::border()))
            .bg(rgb(theme::panel()))
            .text_xs()
            .text_color(rgb(theme::text()))
            .child(self.0.clone())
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

/// Tooltip builder for `.tooltip(...)` showing `text`.
pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |window, cx| {
        let text = if tr::rtl() {
            let font_size = rems(0.75).to_pixels(window.rem_size());
            let width = px(MAX_WIDTH - 2.) - window.rem_size();
            wrap_rtl(&text, |line| {
                let run = window.text_style().to_run(line.len());
                window
                    .text_system()
                    .shape_line(line.to_owned().into(), font_size, &[run], None)
                    .width
                    <= width
            })
            .into()
        } else {
            text.clone()
        };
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
