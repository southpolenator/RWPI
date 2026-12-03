//! Application bootstrap: GPUI app and main window.

use gpui::{
    div, prelude::*, px, rgb, size, AnyElement, App, Bounds, Context, Entity, Window, WindowBounds,
    WindowOptions,
};

use crate::{
    components::sidebar::{nav_item, sidebar},
    theme,
    views::{memory::MemoryView, overview::OverviewView},
};

pub fn run() {
    gpui_platform::application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1280.0), px(860.0)), cx);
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Screen {
    Overview,
    Memory,
}

impl Screen {
    const ALL: [Screen; 2] = [Screen::Overview, Screen::Memory];

    fn label(self) -> &'static str {
        match self {
            Screen::Overview => "Overview",
            Screen::Memory => "Memory",
        }
    }
}

/// Window root: owns the app-wide chrome and the currently shown view.
struct RootView {
    screen: Screen,
    overview: Entity<OverviewView>,
    memory: Entity<MemoryView>,
}

impl RootView {
    fn new(cx: &mut Context<Self>) -> Self {
        Self {
            screen: Screen::Memory,
            overview: cx.new(|_| OverviewView::new()),
            memory: cx.new(MemoryView::new),
        }
    }

    fn active_view(&self) -> AnyElement {
        match self.screen {
            Screen::Overview => self.overview.clone().into_any_element(),
            Screen::Memory => self.memory.clone().into_any_element(),
        }
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let nav = sidebar().children(Screen::ALL.map(|screen| {
            nav_item(screen.label(), screen.label(), screen == self.screen).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.screen = screen;
                    cx.notify();
                },
            ))
        }));
        div()
            .size_full()
            .flex()
            .bg(rgb(theme::BACKGROUND))
            .text_color(rgb(theme::TEXT))
            .child(nav)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .child(self.active_view()),
            )
    }
}
