//! The window toolbar (area tabs, elevation status), the strip with the current
//! area's views next to it, and the hover pop-up showing another area's views.
//!
//! The toolbar sits on any window edge and its buttons and live figures are
//! drawn as Settings › Display › Toolbar says ([`Layout`]).

use crate::i18n as tr;
use gpui::{
    div, prelude::*, px, relative, rgb, svg, App, Bounds, Div, ElementId, Pixels, Stateful, Window,
};

use crate::{
    assets::{KIND_SERVICE_ICON, SHIELD_ICON},
    components::tooltip,
    settings::{
        FigureOutline, MeterColor, Settings, ToolbarButtons, ToolbarPosition, ToolbarUsage,
    },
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
    pub meter_color: MeterColor,
    pub outline: FigureOutline,
}

impl Layout {
    pub fn of(settings: &Settings) -> Self {
        Self {
            position: settings.toolbar_position,
            buttons: settings.toolbar_buttons,
            usage: settings.toolbar_usage,
            meter_color: settings.meter_color,
            outline: settings.figure_outline,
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

    /// Colour of a meter filled to `share`.
    fn meter_fill(self, share: f32) -> u32 {
        match self.meter_color {
            MeterColor::Accent => theme::tab_meter(),
            MeterColor::Usage => theme::meter_color(share),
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
        .bg(rgb(theme::chrome()))
        .border_color(rgb(theme::border()))
        .text_sm();
    match layout.position {
        ToolbarPosition::Top | ToolbarPosition::Bottom => bar
            .when(tr::rtl(), |d| d.flex_row_reverse())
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
        controls.when(tr::rtl(), |d| d.flex_row_reverse()).gap_3()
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
}

/// An area tab, drawn as `layout` says. The caller adds `on_click`.
pub fn area_tab(id: impl Into<ElementId>, layout: Layout, tab: AreaTab) -> Stateful<Div> {
    let AreaTab {
        icon,
        label,
        short_label,
        figure,
        selected,
    } = tab;
    let name = layout.name(label, short_label);
    let figure_in_tip = layout.usage == ToolbarUsage::Background;
    let tip = (name != Some(label) || (figure_in_tip && figure.is_some())).then(|| match &figure {
        Some(figure) if figure_in_tip => format!("{label}: {}", figure.text),
        _ => label.to_string(),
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
            theme::text()
        } else {
            theme::text_muted()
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
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .items_center()
            .gap_2()
            // Down a vertical toolbar, names line up on the leading edge.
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
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .gap_2()
        .map(|d| match layout.buttons {
            ToolbarButtons::Text | ToolbarButtons::ShortText => d.px_3(),
            ToolbarButtons::TextBelow | ToolbarButtons::IconOnly => d.px_2(),
        })
        .child(content.flex_1())
        .children(same_line.map(|figure| same_line_figure(figure, layout)));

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
                d.border_color(rgb(theme::accent()))
                    .bg(rgb(theme::background()))
                    .text_color(rgb(theme::text()))
            } else {
                d.border_color(gpui::transparent_black())
                    .text_color(rgb(theme::text_muted()))
                    .hover(|s| s.bg(rgb(theme::panel())))
            }
        })
        // The meter fills the tab from the bottom, behind its icon and name.
        .when(layout.usage == ToolbarUsage::Background, |d| {
            d.children(meter.map(|meter| {
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(relative(meter))
                    .bg(rgb(layout.meter_fill(meter)))
            }))
        })
        .child(main)
        .when(layout.usage == ToolbarUsage::NextLine, |d| {
            d.child(next_line_figure(next_line, layout))
        })
        .when_some(tip, |d, tip| d.tooltip(tooltip::text(tip)))
}

/// The figure after the name, spanning the tab's height, so its meter rises from
/// the tab's bottom; the text is centred over it. The text is `TEXT`, not muted,
/// to stay readable on a filled meter.
fn same_line_figure(figure: TabFigure, layout: Layout) -> Div {
    let meter = figure.meter.clamp(0., 1.);
    div()
        .relative()
        .flex_none()
        .flex()
        .items_center()
        .justify_end()
        // A little wider than the text, so the meter frames it.
        .w(px(TAB_FIGURE_WIDTH + 4.))
        .px_0p5()
        .bg(rgb(theme::tab_meter_track()))
        .text_color(rgb(theme::text()))
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(relative(meter))
                .bg(rgb(layout.meter_fill(meter))),
        )
        .child(figure_text(figure.text, layout.outline))
}

/// The figure on a line of its own under the name, over a meter filling from the
/// left. Tabs without a figure keep the line empty, so all tabs line up.
fn next_line_figure(figure: Option<TabFigure>, layout: Layout) -> Div {
    div()
        .flex_none()
        .h(px(FIGURE_LINE_HEIGHT))
        .px_1()
        .pb_0p5()
        .flex()
        .children(figure.map(|figure| {
            let meter = figure.meter.clamp(0., 1.);
            div()
                .relative()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .overflow_hidden()
                .text_xs()
                .bg(rgb(theme::tab_meter_track()))
                .text_color(rgb(theme::text()))
                .child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .bottom_0()
                        .w(relative(meter))
                        .bg(rgb(layout.meter_fill(meter))),
                )
                .child(figure_text(figure.text, layout.outline))
        }))
}

/// A figure over its meter, outlined if asked: GPUI has no text stroke, so the
/// outline is the text drawn in `theme::text_outline` one pixel off in each of
/// eight directions, behind it.
fn figure_text(text: String, outline: FigureOutline) -> Div {
    const OFFSETS: [(f32, f32); 8] = [
        (-1., -1.),
        (0., -1.),
        (1., -1.),
        (-1., 0.),
        (1., 0.),
        (-1., 1.),
        (0., 1.),
        (1., 1.),
    ];
    let copies = match outline {
        FigureOutline::On => &OFFSETS[..],
        FigureOutline::Off => &[],
    };
    div()
        .relative()
        .children(copies.iter().map(|&(x, y)| {
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .text_color(rgb(theme::text_outline()))
                .child(text.clone())
        }))
        .child(div().relative().child(text))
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
        .when(active, |d| d.bg(rgb(theme::panel())))
        .hover(|s| s.bg(rgb(theme::panel())))
        .tooltip(tooltip::text(tip))
        .child(
            svg()
                .path(icon)
                .size(px(ICON_SIZE))
                .text_color(rgb(if active {
                    theme::text()
                } else {
                    theme::text_muted()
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
        (true, _, _) => tr::running_as_administrator().into(),
        (false, Some(pid), _) => tr::service_admin_tip(pid).into(),
        (false, None, false) => tr::restart_admin_tip().into(),
        (false, None, true) => tr::awaiting_elevation().into(),
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(26.))
        .rounded_md()
        .when(service.is_none() && !elevated && !waiting, |d| {
            d.cursor_pointer().hover(|s| s.bg(rgb(theme::panel())))
        })
        .tooltip(tooltip::text(tip))
        .child(svg().path(icon).size(px(ICON_SIZE)).text_color(rgb(color)))
}

/// The administrator indicator's icon and colour.
fn indicator_icon(elevated: bool, service: Option<u32>) -> (&'static str, u32) {
    match (elevated, service) {
        (true, _) => (SHIELD_ICON, theme::good()),
        (false, Some(_)) => (KIND_SERVICE_ICON, theme::good()),
        (false, None) => (SHIELD_ICON, theme::bad()),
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
            meter_color: MeterColor::Usage,
            outline: FigureOutline::Off,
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
        assert_eq!(indicator_icon(true, None), (SHIELD_ICON, theme::good()));
        // Elevated, the UI reads it itself even if the service runs.
        assert_eq!(indicator_icon(true, Some(4)), (SHIELD_ICON, theme::good()));
        assert_eq!(
            indicator_icon(false, Some(4)),
            (KIND_SERVICE_ICON, theme::good())
        );
        assert_eq!(indicator_icon(false, None), (SHIELD_ICON, theme::bad()));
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
