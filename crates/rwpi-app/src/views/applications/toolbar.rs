//! Measure each one-line layout once per language and display scale.
//! Use the widest selection so choosing a different menu item never changes
//! the layout or enlarges the window.

use super::*;
use crate::components::scrollbar::scroll_both;
use gpui::{size, AvailableSpace};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fit {
    Wide,
    ShowMenu,
    Compact,
    Narrow,
}

impl Fit {
    const ALL: [Self; 4] = [Self::Wide, Self::ShowMenu, Self::Compact, Self::Narrow];

    fn gap(self) -> Pixels {
        if self == Self::Narrow {
            px(8.)
        } else {
            px(12.)
        }
    }

    fn search(self) -> Pixels {
        if self == Self::Narrow {
            px(96.)
        } else {
            px(120.)
        }
    }

    fn options(self) -> Self {
        if self == Self::ShowMenu {
            Self::Wide
        } else {
            self
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Widths {
    common: Pixels,
    summary: Pixels,
    memory: Pixels,
    clear: Pixels,
}

impl Widths {
    fn required(self, page: Page, period: Period) -> Pixels {
        let extra = match page {
            Page::Summary => self.summary,
            Page::Memory => self.memory,
            _ => px(0.),
        };
        self.common
            + extra
            + if period == Period::SinceClear {
                self.clear
            } else {
                px(0.)
            }
    }
}

#[derive(Default)]
pub(super) struct ControlWidths {
    rem: Pixels,
    scale: f32,
    layouts: [Widths; Fit::ALL.len()],
}

impl ControlWidths {
    pub(super) fn fit(&self, available: Pixels, page: Page, period: Period) -> Fit {
        Fit::ALL
            .into_iter()
            .find(|&fit| self.layouts[fit as usize].required(page, period) <= available)
            .unwrap_or(Fit::Narrow)
    }

    pub(super) fn page_minimum(&self) -> Pixels {
        let narrow = self.layouts[Fit::Narrow as usize];
        // Page p_4, header px_4 and the frame's two one-pixel borders.
        narrow.common + narrow.memory.max(narrow.summary) + narrow.clear + self.rem * 4. + px(2.)
    }
}

fn kinds() -> [(Option<AppKind>, &'static str); 5] {
    [
        (None, tr::all()),
        (Some(AppKind::Application), tr::applications_short()),
        (Some(AppKind::Service), tr::services()),
        (Some(AppKind::Windows), "Windows"),
        (Some(AppKind::Kernel), tr::kernel()),
    ]
}

fn show(filter: Option<AppKind>, fit: Fit, cx: &mut Context<ApplicationsView>) -> Div {
    choice(
        "show",
        tr::show(),
        &kinds(),
        filter,
        fit,
        cx,
        |this, kind, cx| {
            this.list.filter = kind;
            cx.notify();
        },
    )
}

impl ApplicationsView {
    fn tree_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        choice::labeled_switch(
            "process-tree",
            tr::process_tree(),
            self.preferences.tree,
            cx,
            |this, tree, cx| {
                this.preferences.update(|p| p.set_tree(tree));
                this.focus_table = true;
                this.reveal_cursor = true;
                cx.notify();
            },
        )
    }

    pub(crate) fn measure_controls(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rem = window.rem_size();
        let scale = window.scale_factor();
        if self.control_widths.rem == rem && self.control_widths.scale == scale {
            return;
        }
        let space = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        let mut index = 0;
        let mut measure = |mut element: AnyElement, cx: &mut Context<Self>| {
            index += 1;
            window.with_id(("app-control-measure", index as usize), |window| {
                element.layout_as_root(space, window, cx).width.ceil()
            })
        };
        let tree = measure(self.tree_switch(cx), cx);
        let period = measure(
            period::controls(Period::LastRefresh, cx).into_any_element(),
            cx,
        );
        let clear = measure(
            period::controls(Period::SinceClear, cx).into_any_element(),
            cx,
        ) - period;
        let layouts = Fit::ALL.map(|fit| {
            let mut show_width = px(0.);
            for (kind, _) in kinds() {
                show_width = show_width.max(measure(show(kind, fit, cx).into_any_element(), cx));
                if fit == Fit::Wide {
                    break;
                }
            }
            let columns = measure(self.columns_button(fit, cx).into_any_element(), cx);
            let mut summary = px(0.);
            let mut shared = px(0.);
            let mut bars = px(0.);
            for (values, mode, breakdown) in [
                (Values::Exact, SharedMode::Fair, Breakdown::Sharing),
                (Values::Percent, SharedMode::Full, Breakdown::Content),
            ] {
                let value = summary::controls(values, fit.options(), cx);
                let [mode, breakdown] = memory::controls(mode, breakdown, fit.options(), cx);
                summary = summary.max(measure(value.into_any_element(), cx));
                shared = shared.max(measure(mode.into_any_element(), cx));
                bars = bars.max(measure(breakdown.into_any_element(), cx));
                if fit.options() == Fit::Wide {
                    break;
                }
            }
            let gap = fit.gap();
            Widths {
                common: fit.search() + show_width + tree + period + columns + gap * 4.,
                summary: summary + gap,
                memory: shared + bars + gap * 2.,
                clear,
            }
        });
        self.control_widths = ControlWidths {
            rem,
            scale,
            layouts,
        };
    }

    pub(super) fn controls(&self, fit: Fit, cx: &mut Context<Self>) -> Div {
        let search = div().flex_1().min_w(fit.search()).max_w(px(260.)).child(
            Input::new(&self.list.input).small().cleanable(true).prefix(
                Icon::empty()
                    .path(SEARCH_ICON)
                    .text_color(rgb(theme::text_muted())),
            ),
        );
        let options = div()
            .flex_none()
            .ml_auto()
            .flex()
            .items_center()
            .gap(fit.gap())
            .when(self.page == Page::Summary, |d| {
                d.child(summary::controls(self.values, fit.options(), cx))
            })
            .when(self.page == Page::Memory, |d| {
                d.children(memory::controls(
                    self.mode,
                    self.breakdown,
                    fit.options(),
                    cx,
                ))
            })
            .child(period::controls(self.period, cx))
            .child(self.columns_button(fit, cx));
        let required = self.control_widths.layouts[fit as usize].required(self.page, self.period);
        let row = div()
            .flex()
            .items_center()
            .gap(fit.gap())
            .min_w(required)
            .child(search)
            .child(show(self.list.filter, fit, cx))
            .child(self.tree_switch(cx))
            .child(options);
        let container = div()
            .relative()
            .w_full()
            .child(measure(cx.weak_entity(), |v| &mut v.controls_width));
        // The OS caps the minimum at the work area on small displays.
        if self.controls_width < required && self.controls_width > px(0.) {
            container.child(scroll_both("app-controls", &self.controls_scroll, row).h(px(36.)))
        } else {
            container.child(row)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shorten_before_overflow_and_reserve_clear_on_every_page() {
        let widths = ControlWidths {
            rem: px(16.),
            scale: 1.,
            layouts: [900., 700., 600., 500.].map(|common| Widths {
                common: px(common),
                summary: px(100.),
                memory: px(200.),
                clear: px(60.),
            }),
        };
        let memory = |width| widths.fit(px(width), Page::Memory, Period::LastRefresh);
        assert_eq!(memory(1100.), Fit::Wide);
        assert_eq!(memory(1099.), Fit::ShowMenu);
        assert_eq!(memory(899.), Fit::Compact);
        assert_eq!(memory(799.), Fit::Narrow);
        assert_eq!(memory(0.), Fit::Narrow);
        assert_eq!(
            widths.fit(px(1100.), Page::Memory, Period::SinceClear),
            Fit::ShowMenu
        );
        assert_eq!(
            widths.fit(px(900.), Page::Cpu, Period::LastRefresh),
            Fit::Wide
        );
        assert_eq!(widths.page_minimum(), px(826.));
        for page in Page::ALL {
            for period in [Period::LastRefresh, Period::SinceClear] {
                let available = widths.page_minimum() - px(66.);
                let fit = widths.fit(available, page, period);
                assert!(widths.layouts[fit as usize].required(page, period) <= available);
            }
        }
    }
}
