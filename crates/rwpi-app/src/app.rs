//! Application bootstrap: GPUI app and main window.

use gpui::{
    div, prelude::*, px, rgb, size, App, Bounds, Context, Entity, Window, WindowBounds,
    WindowOptions,
};

use crate::{theme, views::overview::OverviewView};

pub fn run() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(800.0), px(500.0)), cx);
        let opened = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_window, cx| cx.new(RootView::new),
        );
        if let Err(e) = opened {
            tracing::error!("failed to open main window: {e:#}");
            cx.quit();
            return;
        }
        cx.activate(true);
    });
}

/// Window root: owns the app-wide chrome and the currently shown view.
struct RootView {
    overview: Entity<OverviewView>,
}

impl RootView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            overview: cx.new(|_| OverviewView::new()),
        }
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .child(self.overview.clone())
    }
}
