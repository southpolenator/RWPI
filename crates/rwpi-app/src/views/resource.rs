//! Layout shared by the scrolling resource views.

use gpui::{div, prelude::*, px, size, Div, Pixels, SharedString, Size};

use crate::components::{
    scrollbar::{scroll_both, ScrollState},
    widgets::heading,
};

const INSET: f32 = 12.;
// Each panel has 16 px padding and a 1 px border on each side.
const PANEL_EDGE: f32 = 17.;
const AXIS_GAP: f32 = 8.;
const MIN_PLOT_WIDTH: f32 = 320.;
// A full chart with axes, its heading and a row of figures or RAM tabs.
// Further rows, including wrapped legends, scroll with the chart.
const MIN_HEIGHT: f32 = 320.;

pub(super) struct Page {
    scroll: ScrollState,
    axis_width: f32,
}

impl Page {
    pub fn new(axis_width: f32) -> Self {
        Self {
            scroll: ScrollState::default(),
            axis_width,
        }
    }

    pub fn min_size(&self) -> Size<Pixels> {
        let width = 2. * (INSET + PANEL_EDGE) + self.axis_width + AXIS_GAP + MIN_PLOT_WIDTH;
        size(px(width), px(MIN_HEIGHT))
    }

    pub fn render(&self, id: &'static str, content: impl IntoElement) -> Div {
        // The work area can cap the window below its requested minimum.
        // Keep the axes and tiles readable even then.
        scroll_both(
            id,
            &self.scroll,
            div()
                .min_w(self.min_size().width)
                .p(px(INSET))
                .child(content),
        )
        .size_full()
    }
}

/// Let the title take spare space on the first line. Each legend entry
/// can move to the next line independently of the others.
pub(super) fn header(title: impl Into<SharedString>, legend: impl IntoIterator<Item = Div>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_baseline()
        .gap_x_4()
        .gap_y_1()
        .line_height(px(20.))
        .child(heading(title).flex_grow(1.))
        .children(legend)
}

pub(super) fn stat_row() -> Div {
    div().flex().flex_wrap().gap_x_6().gap_y_2()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::cpu::{CHART_HEIGHT, DETAIL_WIDTH, TILE_WIDTH};

    #[test]
    fn smallest_pages_fit_the_plot_tiles_and_details() {
        // CPU, Power, RAM/GPU/NPU, and the three throughput charts.
        for axis in [36., 44., 56., 64.] {
            let page = Page::new(axis).min_size();
            let inner = page.width - px(2. * (INSET + PANEL_EDGE));
            assert!(inner >= px(2. * TILE_WIDTH + 8.));
            assert!(inner >= px(DETAIL_WIDTH));
            assert!(inner - px(axis + AXIS_GAP) >= px(320.));
            // Chart and time axis, one heading, a row of figures and two gaps.
            let height = CHART_HEIGHT + 20. + 20. + 52. + 2. * 12.;
            assert!(page.height >= px(height + 2. * (INSET + PANEL_EDGE)));
        }
    }
}
