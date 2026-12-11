//! The window toolbar (area tabs, elevation status), the strip with the current
//! area's views below it, and the hover pop-up showing another area's views.

use gpui::{div, prelude::*, px, relative, rgb, svg, Div, ElementId, Pixels, Stateful};

use crate::{assets::SHIELD_ICON, components::tooltip, theme};

const TOOLBAR_HEIGHT: f32 = 40.;
/// Accent underline of the shown area's tab (its bottom border). Elements placed
/// `top_full()` inside a tab start this much above the tab's bottom edge.
pub const TAB_UNDERLINE: Pixels = px(2.);

/// The toolbar strip; children are laid out in a row, `spacer()` pushes the rest
/// to the right edge. Area tabs fill its full height.
pub fn toolbar() -> Div {
    div()
        .w_full()
        .h(px(TOOLBAR_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .bg(rgb(theme::CHROME))
        .border_b_1()
        .border_color(rgb(theme::BORDER))
        .text_sm()
}

pub fn spacer() -> Div {
    div().flex_1()
}

/// Width of a tab's live figure ("100%"), fixed so the tab does not change width
/// as the figure changes.
const TAB_FIGURE_WIDTH: f32 = 34.;

/// A live figure on an area tab, with a meter drawn behind it.
pub struct TabFigure {
    pub text: String,
    /// Fill of the meter, 0 (empty) to 1 (the tab's full height).
    pub meter: f32,
}

/// An area tab (icon + label, and a live figure such as the area's total load).
/// `selected`: its area is shown; `open`: its menu is showing. The caller adds
/// `on_click`/`on_hover` and the menu as a child.
pub fn area_tab(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: &'static str,
    figure: Option<TabFigure>,
    selected: bool,
    open: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .relative()
        .h_full()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .border_b(TAB_UNDERLINE)
        .cursor_pointer()
        .map(|d| {
            if selected {
                d.border_color(rgb(theme::ACCENT))
                    .bg(rgb(theme::BACKGROUND))
                    .text_color(rgb(theme::TEXT))
            } else {
                d.border_color(gpui::transparent_black())
                    .text_color(rgb(theme::TEXT_MUTED))
                    .hover(|s| s.bg(rgb(theme::PANEL)))
            }
        })
        .when(open, |d| d.bg(rgb(theme::PANEL)))
        .child(svg().path(icon).size(px(15.)).text_color(rgb(if selected {
            theme::TEXT
        } else {
            theme::TEXT_MUTED
        })))
        .child(label)
        // The figure spans the tab's height above the underline, so the meter
        // rises from the underline; the text is centred over it. The text is
        // `TEXT`, not muted, to stay readable on a filled meter.
        .children(figure.map(|figure| {
            div()
                .relative()
                .h_full()
                .flex()
                .items_center()
                .justify_end()
                // A little wider than the text, so the meter frames it.
                .w(px(TAB_FIGURE_WIDTH + 4.))
                .px_0p5()
                .bg(rgb(theme::TAB_METER_TRACK))
                .text_color(rgb(theme::TEXT))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .bottom_0()
                        .h(relative(figure.meter.clamp(0., 1.)))
                        .bg(rgb(theme::TAB_METER)),
                )
                .child(div().relative().child(figure.text))
        }))
}

/// Height of a [`views_group`], borders included. It starts on the toolbar's bottom
/// border line and ends on the strip's bottom border line, so its own top and bottom
/// borders coincide with those lines.
const VIEWS_HEIGHT: f32 = 34.;

/// Space under the toolbar for the shown area's views. The views themselves are a
/// [`views_group`] centred under the area's tab, positioned over this strip.
pub fn view_strip() -> Div {
    div()
        .w_full()
        // The group overlaps the toolbar's 1 px border, so the strip is 1 px less.
        .h(px(VIEWS_HEIGHT - 1.))
        .flex_none()
        .border_b_1()
        .border_color(rgb(theme::BORDER))
}

/// An area's views as a row of buttons, framed. In the strip only the side borders
/// show (top and bottom fall on the toolbar's and strip's lines); as the pop-up for
/// a hovered tab (`popup`) it also gets a background, rounded bottom and shadow, in
/// the very same place, so the pop-up previews the strip.
pub fn views_group(id: impl Into<ElementId>, popup: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(VIEWS_HEIGHT))
        .flex()
        .items_center()
        .gap_1()
        .px_1()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .when(popup, |d| {
            d.rounded_b_lg().bg(rgb(theme::BACKGROUND)).shadow_lg()
        })
}

/// An icon-only toolbar button, named by its tooltip. The caller adds `on_click`.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    tip: &'static str,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_md()
        .cursor_pointer()
        .when(active, |d| d.bg(rgb(theme::PANEL)))
        .hover(|s| s.bg(rgb(theme::PANEL)))
        .tooltip(tooltip::text(tip))
        .child(svg().path(icon).size(px(15.)).text_color(rgb(if active {
            theme::TEXT
        } else {
            theme::TEXT_MUTED
        })))
}

/// Shield icon with an "Administrator" label: green when running elevated, red
/// otherwise; "Service", green, when not elevated but the elevated RWPI service
/// (`service`, its process ID) collects what needs those rights. The caller
/// attaches `on_click` when neither (restart elevated).
pub fn admin_indicator(
    id: impl Into<ElementId>,
    elevated: bool,
    service: Option<u32>,
    waiting: bool,
) -> Stateful<Div> {
    let by_service = !elevated && service.is_some();
    let tip: gpui::SharedString = match (elevated, service, waiting) {
        (true, _, _) => "Running as administrator".into(),
        (false, Some(pid), _) => format!(
            "Data that needs administrator rights comes from the RWPI service (process {pid})"
        )
        .into(),
        (false, None, false) => "Restart as administrator".into(),
        (false, None, true) => "Waiting for permission to restart as administrator…".into(),
    };
    let color = if elevated || by_service {
        theme::GOOD
    } else {
        theme::BAD
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_1p5()
        .px_2()
        .py_0p5()
        .rounded_md()
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .when(!elevated && !by_service && !waiting, |d| {
            d.cursor_pointer().hover(|s| s.bg(rgb(theme::PANEL)))
        })
        .tooltip(tooltip::text(tip))
        .child(svg().path(SHIELD_ICON).size(px(14.)).text_color(rgb(color)))
        .child(if by_service {
            "Service"
        } else {
            "Administrator"
        })
}
