//! The window toolbar (area tabs, elevation status), the strip with the current
//! area's views next to it, and the hover pop-up showing another area's views.
//!
//! The toolbar sits on any window edge and its buttons and live figures are
//! drawn as Settings › Display › Toolbar says ([`Layout`]).

use gpui::{
    anchored, deferred, div, point, prelude::*, px, relative, rgb, svg, Anchor, App, Bounds, Div,
    ElementId, Pixels, Stateful, Window,
};

use crate::{
    assets::{KIND_SERVICE_ICON, SHIELD_ICON},
    components::tooltip,
    settings::{Settings, ToolbarButtons, ToolbarPosition, ToolbarUsage},
    theme,
};

/// Accent line marking the shown area's tab, on its side towards the page (its
/// border there). Elements placed outside the tab start this much inside it.
const TAB_UNDERLINE: Pixels = px(2.);
/// Height of a tab's icon-and-label part: one line, or the label under the icon.
const ONE_LINE_HEIGHT: f32 = 38.;
const TEXT_BELOW_HEIGHT: f32 = 48.;
/// Height added by a live figure on a line of its own.
const FIGURE_LINE_HEIGHT: f32 = 16.;
/// Width of a tab's live figure ("100%") on the label's line, fixed so the tab
/// does not change width as the figure changes.
const TAB_FIGURE_WIDTH: f32 = 34.;
const ICON_SIZE: f32 = 15.;

/// How the toolbar is drawn, from the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub position: ToolbarPosition,
    pub buttons: ToolbarButtons,
    pub usage: ToolbarUsage,
}

impl Layout {
    pub fn of(settings: &Settings) -> Self {
        Self {
            position: settings.toolbar_position,
            buttons: settings.toolbar_buttons,
            usage: settings.toolbar_usage,
        }
    }

    pub fn vertical(self) -> bool {
        self.position.vertical()
    }

    /// Height of an area tab, the same for every tab so they line up.
    fn tab_height(self) -> f32 {
        let main = match self.buttons {
            ToolbarButtons::TextBelow => TEXT_BELOW_HEIGHT,
            _ => ONE_LINE_HEIGHT,
        };
        match self.usage {
            ToolbarUsage::NextLine => main + FIGURE_LINE_HEIGHT,
            _ => main,
        }
    }

    /// The name a button shows: the full one, the short one or none.
    fn name(self, label: &'static str, short: &'static str) -> Option<&'static str> {
        match self.buttons {
            ToolbarButtons::Text | ToolbarButtons::TextBelow => Some(label),
            ToolbarButtons::ShortText => Some(short),
            ToolbarButtons::IconOnly => None,
        }
    }
}

/// The toolbar; children are laid out along it, `spacer()` pushes the rest to its
/// far end. Area tabs span its full height (across a vertical one: its width).
pub fn toolbar(layout: Layout) -> Div {
    let bar = div()
        .flex_none()
        .flex()
        .bg(rgb(theme::CHROME))
        .border_color(rgb(theme::BORDER))
        .text_sm();
    match layout.position {
        ToolbarPosition::Top | ToolbarPosition::Bottom => bar
            .w_full()
            // The tabs plus the border line towards the page.
            .h(px(layout.tab_height() + 1.))
            .items_center()
            .gap_3()
            .px_4()
            .map(|d| {
                if layout.position == ToolbarPosition::Top {
                    d.border_b_1()
                } else {
                    d.border_t_1()
                }
            }),
        ToolbarPosition::Left | ToolbarPosition::Right => {
            bar.h_full().flex_col().gap_0p5().py_1().map(|d| {
                if layout.position == ToolbarPosition::Left {
                    d.border_r_1()
                } else {
                    d.border_l_1()
                }
            })
        }
    }
}

/// The area tabs, in a row or, on a vertical toolbar, a column. When the window is
/// too small for them they scroll (Shift+wheel on a horizontal toolbar) rather
/// than push the controls, Settings among them, out of the window.
/// `on_tabs` gets the tabs' bounds while they are drawn, scrolled out of view or not.
pub fn tab_list(
    layout: Layout,
    on_tabs: impl Fn(Vec<Bounds<Pixels>>, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let list = div()
        .on_children_prepainted(on_tabs)
        .id("area-tabs")
        .flex()
        .gap_0p5();
    if layout.vertical() {
        list.flex_col().min_h(px(0.)).overflow_y_scroll()
    } else {
        list.h_full().min_w(px(0.)).overflow_x_scroll()
    }
}

/// The controls at the toolbar's far end (administrator indicator, Settings).
pub fn controls(layout: Layout) -> Div {
    let controls = div().flex_none().flex().items_center();
    if layout.vertical() {
        controls.flex_col().gap_2().pt_1().pb_1()
    } else {
        controls.gap_3()
    }
}

pub fn spacer() -> Div {
    div().flex_1()
}

/// A live figure on an area tab.
pub struct TabFigure {
    pub text: String,
    /// Fill of the meter, 0 (empty) to 1 (full).
    pub meter: f32,
}

/// What an area tab shows.
pub struct AreaTab {
    pub icon: &'static str,
    pub label: &'static str,
    pub short_label: &'static str,
    /// A live figure such as the area's total load.
    pub figure: Option<TabFigure>,
    /// Its area is shown.
    pub selected: bool,
    /// Its views pop-up is showing.
    pub open: bool,
    /// It has such a pop-up, which then stands in for a tooltip.
    pub has_views: bool,
}

/// An area tab, drawn as `layout` says. The caller adds `on_click`/`on_hover`
/// and the views as a child.
pub fn area_tab(id: impl Into<ElementId>, layout: Layout, tab: AreaTab) -> Stateful<Div> {
    let AreaTab {
        icon,
        label,
        short_label,
        figure,
        selected,
        open,
        has_views,
    } = tab;
    let name = layout.name(label, short_label);
    let figure_in_tip = layout.usage == ToolbarUsage::Background;
    let tip =
        (!has_views && (name != Some(label) || (figure_in_tip && figure.is_some()))).then(|| {
            match &figure {
                Some(figure) if figure_in_tip => format!("{label}: {}", figure.text),
                _ => label.to_string(),
            }
        });
    let meter = figure.as_ref().map(|f| f.meter.clamp(0., 1.));
    let (same_line, next_line) = match layout.usage {
        ToolbarUsage::SameLine => (figure, None),
        ToolbarUsage::NextLine => (None, figure),
        ToolbarUsage::Background | ToolbarUsage::Off => (None, None),
    };

    let icon = svg()
        .path(icon)
        .size(px(ICON_SIZE))
        .flex_none()
        .text_color(rgb(if selected {
            theme::TEXT
        } else {
            theme::TEXT_MUTED
        }));
    let content = if layout.buttons == ToolbarButtons::TextBelow {
        div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_0p5()
            .child(icon)
            .children(name.map(|name| div().text_xs().child(name)))
    } else {
        div()
            .flex()
            .items_center()
            .gap_2()
            // Down a vertical toolbar, names line up on the left.
            .when(
                !layout.vertical() || layout.buttons == ToolbarButtons::IconOnly,
                |d| d.justify_center(),
            )
            .child(icon)
            .children(name)
    };
    let main = div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .gap_2()
        .map(|d| match layout.buttons {
            ToolbarButtons::Text | ToolbarButtons::ShortText => d.px_3(),
            ToolbarButtons::TextBelow | ToolbarButtons::IconOnly => d.px_2(),
        })
        .child(content.flex_1())
        .children(same_line.map(same_line_figure));

    div()
        .id(id)
        .relative()
        .flex_none()
        .flex()
        .flex_col()
        .map(|d| {
            if layout.vertical() {
                d.h(px(layout.tab_height()))
            } else {
                d.h_full()
            }
        })
        .map(|d| match layout.position {
            ToolbarPosition::Top => d.border_b(TAB_UNDERLINE),
            ToolbarPosition::Bottom => d.border_t(TAB_UNDERLINE),
            ToolbarPosition::Left => d.border_r(TAB_UNDERLINE),
            ToolbarPosition::Right => d.border_l(TAB_UNDERLINE),
        })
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
        // The meter fills the tab from the bottom, behind its icon and name.
        .when(layout.usage == ToolbarUsage::Background, |d| {
            d.children(meter.map(|meter| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(relative(meter))
                    .bg(rgb(theme::TAB_METER))
            }))
        })
        .child(main)
        .when(layout.usage == ToolbarUsage::NextLine, |d| {
            d.child(next_line_figure(next_line))
        })
        .when_some(tip, |d, tip| d.tooltip(tooltip::text(tip)))
}

/// The figure after the name, spanning the tab's height, so its meter rises from
/// the tab's bottom; the text is centred over it. The text is `TEXT`, not muted,
/// to stay readable on a filled meter.
fn same_line_figure(figure: TabFigure) -> Div {
    div()
        .relative()
        .flex_none()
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
}

/// The figure on a line of its own under the name, over a meter filling from the
/// left. Tabs without a figure keep the line empty, so all tabs line up.
fn next_line_figure(figure: Option<TabFigure>) -> Div {
    div()
        .flex_none()
        .h(px(FIGURE_LINE_HEIGHT))
        .px_1()
        .pb_0p5()
        .flex()
        .children(figure.map(|figure| {
            div()
                .relative()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .overflow_hidden()
                .text_xs()
                .bg(rgb(theme::TAB_METER_TRACK))
                .text_color(rgb(theme::TEXT))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(figure.meter.clamp(0., 1.)))
                        .bg(rgb(theme::TAB_METER)),
                )
                .child(div().relative().child(figure.text))
        }))
}

/// Size across the strip of a [`views_group`], borders included: its height under
/// or over a horizontal toolbar, its width beside a vertical one. It starts on
/// the toolbar's border line and ends on the strip's border line, so its own
/// borders there coincide with those lines.
const VIEWS_HEIGHT: f32 = 34.;
const VIEWS_WIDTH: f32 = 92.;

/// Size of the [`view_strip`] across it: its height next to a horizontal toolbar,
/// its width next to a vertical one.
pub fn strip_thickness(position: ToolbarPosition) -> Pixels {
    px(if position.vertical() {
        VIEWS_WIDTH
    } else {
        VIEWS_HEIGHT
    } - 1.)
}

/// Space between the toolbar and the page for the shown area's views. The views
/// themselves are a [`views_group`] placed next to the area's tab, over this strip.
pub fn view_strip(position: ToolbarPosition) -> Div {
    // The group overlaps the toolbar's 1 px border, so the strip is 1 px less.
    let strip = div().flex_none().border_color(rgb(theme::BORDER));
    match position {
        ToolbarPosition::Top => strip.w_full().h(strip_thickness(position)).border_b_1(),
        ToolbarPosition::Bottom => strip.w_full().h(strip_thickness(position)).border_t_1(),
        ToolbarPosition::Left => strip.h_full().w(strip_thickness(position)).border_r_1(),
        ToolbarPosition::Right => strip.h_full().w(strip_thickness(position)).border_l_1(),
    }
}

/// An area's views as buttons, framed: a row beside a horizontal toolbar, a
/// column beside a vertical one. In the strip only the borders across it show
/// (the others fall on the toolbar's and strip's lines); as the pop-up for a
/// hovered tab (`popup`) it also gets a background, rounded corners away from the
/// toolbar and a shadow, in the very same place, so the pop-up previews the strip.
pub fn views_group(
    id: impl Into<ElementId>,
    position: ToolbarPosition,
    popup: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .gap_1()
        .border_1()
        .border_color(rgb(theme::BORDER))
        .map(|d| {
            if position.vertical() {
                d.w(px(VIEWS_WIDTH)).flex_col().p_1()
            } else {
                d.h(px(VIEWS_HEIGHT)).items_center().px_1()
            }
        })
        .when(popup, |d| {
            d.bg(rgb(theme::BACKGROUND))
                .shadow_lg()
                .map(|d| match position {
                    ToolbarPosition::Top => d.rounded_b_lg(),
                    ToolbarPosition::Bottom => d.rounded_t_lg(),
                    ToolbarPosition::Left => d.rounded_r_lg(),
                    ToolbarPosition::Right => d.rounded_l_lg(),
                })
        })
}

/// `views` (a [`views_group`]) placed on the far side of a tab from the toolbar,
/// over the strip: centred on a horizontal toolbar's tab, level with a vertical
/// one's, snapped inside the window near its edges. Deferred so the pop-up draws
/// over the page; `priority` puts the pop-up above the strip. Add it as the tab's
/// child.
pub fn place_views(position: ToolbarPosition, views: Stateful<Div>, priority: usize) -> Div {
    // Absolute positions are inside the tab's underline border; the offsets move
    // the group out to the tab's edge, onto the toolbar's border line.
    let (holder, anchor, offset) = match position {
        ToolbarPosition::Top => (
            div().absolute().top_full().left(relative(0.5)),
            Anchor::TopCenter,
            point(px(0.), TAB_UNDERLINE),
        ),
        ToolbarPosition::Bottom => (
            div().absolute().bottom_full().left(relative(0.5)),
            Anchor::BottomCenter,
            point(px(0.), -TAB_UNDERLINE),
        ),
        ToolbarPosition::Left => (
            div().absolute().left_full().top_0(),
            Anchor::TopLeft,
            point(TAB_UNDERLINE, px(0.)),
        ),
        ToolbarPosition::Right => (
            div().absolute().right_full().top_0(),
            Anchor::TopRight,
            point(-TAB_UNDERLINE, px(0.)),
        ),
    };
    holder.child(
        deferred(
            anchored()
                .anchor(anchor)
                .offset(offset)
                .snap_to_window_with_margin(px(8.))
                .child(views),
        )
        .with_priority(priority),
    )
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
        .child(
            svg()
                .path(icon)
                .size(px(ICON_SIZE))
                .text_color(rgb(if active {
                    theme::TEXT
                } else {
                    theme::TEXT_MUTED
                })),
        )
}

/// Where what needs administrator rights is collected, as an icon the size of
/// [`icon_button`]'s, whatever the toolbar's button style, its meaning in the
/// tooltip: a green shield when running elevated, the service icon (green) when
/// not elevated but the elevated RWPI service (`service`, its process ID)
/// collects it, a red shield otherwise. The caller attaches `on_click` in the
/// last case (restart elevated).
pub fn admin_indicator(
    id: impl Into<ElementId>,
    elevated: bool,
    service: Option<u32>,
    waiting: bool,
) -> Stateful<Div> {
    let (icon, color) = indicator_icon(elevated, service);
    let tip: gpui::SharedString = match (elevated, service, waiting) {
        (true, _, _) => "Running as administrator".into(),
        (false, Some(pid), _) => format!(
            "Data that needs administrator rights comes from the RWPI service (process {pid})"
        )
        .into(),
        (false, None, false) => {
            "Not running as administrator: some data is missing. Click to restart as administrator"
                .into()
        }
        (false, None, true) => "Waiting for permission to restart as administrator…".into(),
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_md()
        .when(service.is_none() && !elevated && !waiting, |d| {
            d.cursor_pointer().hover(|s| s.bg(rgb(theme::PANEL)))
        })
        .tooltip(tooltip::text(tip))
        .child(svg().path(icon).size(px(ICON_SIZE)).text_color(rgb(color)))
}

/// The administrator indicator's icon and colour.
fn indicator_icon(elevated: bool, service: Option<u32>) -> (&'static str, u32) {
    match (elevated, service) {
        (true, _) => (SHIELD_ICON, theme::GOOD),
        (false, Some(_)) => (KIND_SERVICE_ICON, theme::GOOD),
        (false, None) => (SHIELD_ICON, theme::BAD),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(buttons: ToolbarButtons, usage: ToolbarUsage) -> Layout {
        Layout {
            position: ToolbarPosition::Top,
            buttons,
            usage,
        }
    }

    #[test]
    fn a_figure_on_its_own_line_makes_tabs_taller() {
        let one_line = layout(ToolbarButtons::Text, ToolbarUsage::SameLine);
        assert_eq!(one_line.tab_height(), ONE_LINE_HEIGHT);
        for usage in [ToolbarUsage::Background, ToolbarUsage::Off] {
            assert_eq!(
                layout(ToolbarButtons::IconOnly, usage).tab_height(),
                ONE_LINE_HEIGHT
            );
        }
        assert_eq!(
            layout(ToolbarButtons::TextBelow, ToolbarUsage::NextLine).tab_height(),
            TEXT_BELOW_HEIGHT + FIGURE_LINE_HEIGHT
        );
    }

    #[test]
    fn the_indicator_tells_where_privileged_data_comes_from() {
        assert_eq!(indicator_icon(true, None), (SHIELD_ICON, theme::GOOD));
        // Elevated, the UI reads it itself even if the service runs.
        assert_eq!(indicator_icon(true, Some(4)), (SHIELD_ICON, theme::GOOD));
        assert_eq!(
            indicator_icon(false, Some(4)),
            (KIND_SERVICE_ICON, theme::GOOD)
        );
        assert_eq!(indicator_icon(false, None), (SHIELD_ICON, theme::BAD));
    }

    #[test]
    fn buttons_show_the_name_the_style_asks_for() {
        let name = |buttons| layout(buttons, ToolbarUsage::SameLine).name("Network", "Net");
        assert_eq!(name(ToolbarButtons::Text), Some("Network"));
        assert_eq!(name(ToolbarButtons::TextBelow), Some("Network"));
        assert_eq!(name(ToolbarButtons::ShortText), Some("Net"));
        assert_eq!(name(ToolbarButtons::IconOnly), None);
    }
}
