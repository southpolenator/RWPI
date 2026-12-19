//! The main window's minimum size: what the toolbar needs to show every tab and
//! its controls, and what every view needs for its page.
//!
//! The toolbar is measured as laid out rather than computed from its styles, so
//! any look (Settings › Display › Toolbar) gets its own minimum without the
//! sizes being repeated here. Its tab list scrolls, so it can be laid out
//! shorter than its tabs: the minimum puts the tabs' full length back in. Each
//! frame's measurement is compared with the minimum last set, and the window
//! is told only when it changed.

use std::{cell::Cell, rc::Rc};

use gpui::{px, size, App, Bounds, Pixels, Size, Window};
use rwpi_data::collectors::window::set_min_client_size;

/// The toolbar's minimum size: `along` it (its width when horizontal, its height
/// when vertical) to show every tab and control, and `across` it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolbarNeed {
    pub along: Pixels,
    pub across: Pixels,
}

/// How long a toolbar laid out at `toolbar` length must be to show all tabs
/// (`tabs` long together) and its controls, given that its tab list got
/// `tabs_shown` and the spacer `spacer` of it. Everything else (padding, gaps,
/// controls) keeps its length.
pub fn toolbar_length(toolbar: Pixels, tabs_shown: Pixels, spacer: Pixels, tabs: Pixels) -> Pixels {
    (toolbar - tabs_shown - spacer + tabs).max(px(0.))
}

/// The smallest window that fits the toolbar and, next to it, every view: with
/// a horizontal toolbar, as wide as the widest of them and as tall as the
/// toolbar and the tallest page together; with a vertical toolbar, the same
/// turned by 90°. `views` are the smallest pages the views can be drawn on.
pub fn window_min_size(
    vertical: bool,
    toolbar: ToolbarNeed,
    views: &[Size<Pixels>],
) -> Size<Pixels> {
    views.iter().fold(
        if vertical {
            size(toolbar.across, toolbar.along)
        } else {
            size(toolbar.along, toolbar.across)
        },
        |min, page| {
            let needed = if vertical {
                size(toolbar.across + page.width, page.height)
            } else {
                size(page.width, toolbar.across + page.height)
            };
            size(min.width.max(needed.width), min.height.max(needed.height))
        },
    )
}

fn along(vertical: bool, s: Size<Pixels>) -> Pixels {
    if vertical {
        s.height
    } else {
        s.width
    }
}

fn across(vertical: bool, s: Size<Pixels>) -> Pixels {
    if vertical {
        s.width
    } else {
        s.height
    }
}

/// Round outwards so the client never loses a fraction of a logical pixel
/// needed by the toolbar or the page.
fn physical_minimum(min: Size<Pixels>, scale: f32) -> (u32, u32) {
    let physical = |p: Pixels| (f32::from(p) * scale).ceil().max(0.) as u32;
    (physical(min.width), physical(min.height))
}

/// Measures the toolbar while it is drawn and keeps the window's minimum size
/// up to date. One per window, shared by the elements' prepaint listeners.
#[derive(Default)]
pub struct MinWindowSize {
    /// The tabs' length along the toolbar, all of them.
    tabs: Cell<Pixels>,
    /// What the tab list and the spacer got of the toolbar's length.
    tabs_shown: Cell<Pixels>,
    spacer: Cell<Pixels>,
    /// The minimum client size last set, in physical pixels.
    applied: Cell<Option<(u32, u32)>>,
}

impl MinWindowSize {
    /// For the tab list's `on_children_prepainted`: the tabs' extent.
    pub fn on_tabs(
        self: &Rc<Self>,
        vertical: bool,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let this = self.clone();
        move |tabs, _, _| {
            let (start, end) = if vertical {
                (
                    tabs.iter().map(|b| b.top()).min(),
                    tabs.iter().map(|b| b.bottom()).max(),
                )
            } else {
                (
                    tabs.iter().map(|b| b.left()).min(),
                    tabs.iter().map(|b| b.right()).max(),
                )
            };
            this.tabs
                .set(start.zip(end).map_or(px(0.), |(start, end)| end - start));
        }
    }

    /// For the toolbar's `on_children_prepainted`, whose children are the tab
    /// list, the spacer and the controls, in that order.
    pub fn on_toolbar(
        self: &Rc<Self>,
        vertical: bool,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let this = self.clone();
        move |children, _, _| {
            let len = |ix: usize| children.get(ix).map_or(px(0.), |b| along(vertical, b.size));
            this.tabs_shown.set(len(0));
            this.spacer.set(len(1));
        }
    }

    /// For the window root's `on_children_prepainted`, called after the
    /// toolbar's (children are prepainted first): `toolbar` is the toolbar's
    /// index among the root's children. Sets the window's minimum size when it
    /// changed.
    pub fn on_root(
        self: &Rc<Self>,
        vertical: bool,
        toolbar: usize,
        views: Vec<Size<Pixels>>,
    ) -> impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static {
        let this = self.clone();
        move |children, window, cx| {
            let Some(bar) = children.get(toolbar) else {
                return;
            };
            let need = ToolbarNeed {
                along: toolbar_length(
                    along(vertical, bar.size),
                    this.tabs_shown.get(),
                    this.spacer.get(),
                    this.tabs.get(),
                ),
                across: across(vertical, bar.size),
            };
            let mut min = window_min_size(vertical, need, &views);
            // A minimum beyond the screen would leave part of the window off
            // it; the tab list scrolls instead.
            if let Some(display) = window.display(cx) {
                let screen = display.visible_bounds().size;
                min = size(min.width.min(screen.width), min.height.min(screen.height));
            }
            this.apply(min, window.scale_factor(), cx);
        }
    }

    fn apply(&self, min: Size<Pixels>, scale: f32, cx: &mut App) {
        let min = physical_minimum(min, scale);
        if self.applied.replace(Some(min)) == Some(min) {
            return;
        }
        tracing::debug!("window's minimum client size: {} × {} px", min.0, min.1);
        // Not while GPUI is drawing: growing the window calls into its window
        // procedure at once.
        cx.spawn(async move |_| {
            if let Err(e) = set_min_client_size(min.0, min.1) {
                tracing::warn!("cannot set the window's minimum size: {e:#}");
            }
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: f32, height: f32) -> Size<Pixels> {
        size(px(width), px(height))
    }

    #[test]
    fn the_toolbar_needs_room_for_every_tab() {
        // A 900 px toolbar whose tab list got 500 px for 700 px of tabs.
        assert_eq!(
            toolbar_length(px(900.), px(500.), px(100.), px(700.)),
            px(1000.)
        );
        // Tabs that fit: the spacer's slack is not needed.
        assert_eq!(
            toolbar_length(px(900.), px(700.), px(100.), px(700.)),
            px(800.)
        );
    }

    #[test]
    fn horizontal_toolbar_sets_the_width_and_adds_to_the_height() {
        let toolbar = ToolbarNeed {
            along: px(800.),
            across: px(40.),
        };
        let views = [page(100., 100.), page(900., 200.)];
        assert_eq!(
            window_min_size(false, toolbar, &views),
            size(px(900.), px(40. + 200.))
        );
    }

    #[test]
    fn vertical_toolbar_sets_the_height_and_adds_to_the_width() {
        let toolbar = ToolbarNeed {
            along: px(600.),
            across: px(120.),
        };
        let views = [page(100., 100.), page(150., 100.)];
        assert_eq!(
            window_min_size(true, toolbar, &views),
            size(px(120. + 150.), px(600.))
        );
    }

    #[test]
    fn minimum_keeps_the_full_page_at_fractional_display_scales() {
        let toolbar = ToolbarNeed {
            along: px(430.),
            across: px(39.),
        };
        let views = [page(652., 320.), page(450., 320.), page(520., 320.)];
        let top = window_min_size(false, toolbar, &views);
        let side = window_min_size(true, toolbar, &views);
        for (scale, top_px, side_px) in [
            (1., (652, 359), (691, 430)),
            (1.25, (815, 449), (864, 538)),
            (1.75, (1141, 629), (1210, 753)),
            (2., (1304, 718), (1382, 860)),
        ] {
            assert_eq!(physical_minimum(top, scale), top_px);
            assert_eq!(physical_minimum(side, scale), side_px);
        }
    }

    #[test]
    fn without_views_the_toolbar_alone_decides() {
        let toolbar = ToolbarNeed {
            along: px(500.),
            across: px(55.),
        };
        assert_eq!(
            window_min_size(false, toolbar, &[]),
            size(px(500.), px(55.))
        );
    }
}
