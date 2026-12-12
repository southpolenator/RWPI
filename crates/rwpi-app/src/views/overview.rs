//! Overview screen: high-level system summary.

use gpui::{div, prelude::*, rgb, Context, SharedString, Window};

use crate::theme;

pub struct OverviewView {
    os_version: SharedString,
}

impl OverviewView {
    pub fn new() -> Self {
        let os_version = match rwpi_data::collectors::system::windows_version() {
            Ok(v) => v.to_string(),
            Err(e) => {
                tracing::warn!("failed to query Windows version: {e:#}");
                "Unknown Windows version".to_string()
            }
        };
        Self {
            os_version: os_version.into(),
        }
    }
}

impl crate::views::MinSize for OverviewView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for OverviewView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .items_center()
            .gap_3()
            .child(div().text_2xl().child("Rust Windows Performance Insights"))
            .child(
                div()
                    .text_color(rgb(theme::text_muted()))
                    .child(self.os_version.clone()),
            )
    }
}
