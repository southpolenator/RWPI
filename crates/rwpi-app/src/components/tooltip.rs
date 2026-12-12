//! Plain text tooltips. GPUI only provides the hook (`.tooltip(builder)`); the
//! tooltip itself is a view.

use gpui::{div, prelude::*, px, rgb, AnyView, App, Context, SharedString, Window};

use crate::theme;

/// Long text (command lines, explanations) wraps at this width instead of running
/// off the window.
const MAX_WIDTH: f32 = 560.;

struct TextTooltip(SharedString);

impl Render for TextTooltip {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(MAX_WIDTH))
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

/// Tooltip builder for `.tooltip(...)` showing `text`.
pub fn text(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_, cx| cx.new(|_| TextTooltip(text.clone())).into()
}
