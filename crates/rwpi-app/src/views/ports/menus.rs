use gpui::{
    div, prelude::*, px, rgb, size, AvailableSpace, ClipboardItem, Context, Div, Pixels,
    WeakEntity, Window,
};
use gpui_component::{
    button::Button,
    input::Input,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    Disableable as _, Icon, Sizable as _,
};
use rwpi_data::collectors::process_control::FileAction;

use super::{
    assets, theme, tr, Col, Field, Filter, ListColumn, Navigate, PortsView, Preset, Row, Selection,
    COLUMNS,
};
use crate::views::applications::file_item;

fn copy(label: &str, value: String) -> PopupMenuItem {
    PopupMenuItem::new(format!("{} · {label}", tr::copy())).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(value.clone()));
    })
}

pub(super) fn row_menu(
    mut menu: PopupMenu,
    row: &Row,
    view: &WeakEntity<PortsView>,
    cx: &gpui::App,
) -> PopupMenu {
    // Capture the entire identity at menu open. A refresh can replace this row.
    if let Some(owner) = &row.owner {
        for (label, target) in [
            (tr::go_to_application(), Selection::App(owner.key.clone())),
            (tr::go_to_process(), Selection::Process(owner.id)),
        ] {
            let view = view.clone();
            menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(Navigate::Owner(target.clone())));
            }));
        }
        menu = menu.separator();
    }
    menu = menu.item(copy(tr::local_endpoint(), row.local().to_string()));
    if let Some(remote) = row.remote() {
        menu = menu
            .item(copy(tr::remote_endpoint(), remote.to_string()))
            .item(copy(tr::remote_address(), super::address(remote)));
    }
    if row.key.socket.pid != 0 {
        menu = menu.item(copy("PID", row.key.socket.pid.to_string()));
    }
    if let Some(remote) = row.remote().filter(|r| !r.ip().is_unspecified()) {
        let busy = view
            .upgrade()
            .is_some_and(|v| v.read(cx).names.progress().is_some());
        let all = view.clone();
        let view = view.clone();
        menu = menu
            .separator()
            .item(
                PopupMenuItem::new(tr::resolve_hostname()).on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| this.resolve(remote, cx));
                }),
            )
            .item(
                PopupMenuItem::new(tr::resolve_all_remote_addresses())
                    .disabled(busy)
                    .on_click(move |_, _, cx| {
                        let _ = all.update(cx, |this, cx| this.resolve_all(cx));
                    }),
            );
        if let Some(url) = super::names::ipinfo(remote.ip()) {
            menu = menu.item(
                PopupMenuItem::new(format!("IPinfo · {} ↗", remote.ip()))
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
    }
    if let Some(owner) = &row.owner {
        menu = menu
            .separator()
            .item(file_item(FileAction::OpenLocation, owner.path.as_deref()))
            .item(file_item(FileAction::Properties, owner.path.as_deref()));
    }
    menu
}

// The picker scrolls its first checked item to the top when constrained.
fn scrollable(menu: PopupMenu, window: &gpui::Window) -> PopupMenu {
    menu.scrollable(true)
        .max_h(window.viewport_size().height - px(32.))
}

fn filter_menu(
    mut menu: PopupMenu,
    window: &gpui::Window,
    field: Field,
    filter: &Filter,
    view: &WeakEntity<PortsView>,
) -> PopupMenu {
    let choices = field.choices();
    if choices.len() > 10 {
        menu = scrollable(menu, window);
    }
    let group = filter.selected(field);
    for choice in std::iter::once(None).chain(choices.iter().copied().map(Some)) {
        let checked = choice.map_or_else(|| group.is_empty(), |c| group.contains(&c));
        let view = view.clone();
        menu = menu.item(
            PopupMenuItem::new(choice.map_or_else(tr::all, |v| v.label()))
                .checked(checked)
                .on_click(move |_, _, cx| {
                    let _ = view.update(cx, |this, cx| {
                        this.filter.toggle(field, choice);
                        this.apply_filter(cx);
                    });
                }),
        );
    }
    menu
}

fn summary(filter: &Filter, field: Field) -> String {
    let value = match filter.selected(field) {
        [] => tr::all().to_string(),
        [value] => value.label().to_string(),
        values => values.len().to_string(),
    };
    format!("{} · {value}", field.label())
}

const MIN_SEARCH: Pixels = px(120.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fit {
    Wide,
    PresetMenu,
    ResolveIcon,
    Icons,
    ShortFilters,
    FiltersInMenu,
}

impl Fit {
    const OPTIONS: [Self; 5] = [
        Self::Wide,
        Self::PresetMenu,
        Self::ResolveIcon,
        Self::Icons,
        Self::ShortFilters,
    ];
}

// Cache intrinsic widths across refreshes and resize frames. A narrower
// window only needs to lay out variants it has not encountered yet.
#[derive(Clone, Copy, Default)]
pub(super) struct ToolbarWidths {
    rem: Pixels,
    scale: f32,
    progress: Option<(usize, usize)>,
    widths: [Option<Pixels>; Fit::OPTIONS.len()],
}

impl ToolbarWidths {
    fn choose(&mut self, available: Pixels, mut measure: impl FnMut(Fit) -> Pixels) -> Fit {
        for (fit, width) in Fit::OPTIONS.into_iter().zip(&mut self.widths) {
            if *width.get_or_insert_with(|| measure(fit)) <= available {
                return fit;
            }
        }
        Fit::FiltersInMenu
    }
}

fn short_summary(filter: &Filter, field: Field) -> String {
    match filter.selected(field) {
        [] => field.label().into(),
        [value] => value.label().into(),
        _ => summary(filter, field),
    }
}

impl PortsView {
    fn column_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let visible = self.table.read(cx).delegate().columns().to_vec();
        let view = cx.weak_entity();
        let automatic = self.names.automatic;
        Button::new("socket-columns")
            .small()
            .outline()
            .label(tr::columns())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, window, _| {
                let toggle = view.clone();
                let mut menu = scrollable(menu, window)
                    .item(
                        PopupMenuItem::new(tr::resolve_hostnames_automatically())
                            .checked(automatic)
                            .on_click(move |_, _, cx| {
                                let _ = toggle.update(cx, |this, cx| {
                                    this.names.automatic = !automatic;
                                    this.show_column(Col::Hostname, !automatic, cx);
                                    cx.notify();
                                });
                            }),
                    )
                    .separator();
                for col in COLUMNS {
                    let view = view.clone();
                    let checked = visible.contains(&col);
                    menu = menu.item(
                        PopupMenuItem::new(col.label())
                            .checked(checked)
                            .disabled(checked && visible.len() == 1)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    view.update(cx, |this, cx| this.show_column(col, !checked, cx));
                            }),
                    );
                }
                menu
            })
    }

    pub fn refresh_button(&self, cx: &mut Context<Self>) -> Div {
        super::table::refresh_stamp(
            Self::schedule(cx),
            false,
            self.controls_width < px(648.),
            self.updated_at,
        )
        .child(
            Button::new("ports-refresh")
                .outline()
                .small()
                .icon(Icon::empty().path(assets::REFRESH_ICON))
                .tooltip(tr::refresh_now())
                .on_click(cx.listener(|view, _, _, _| {
                    if let Some(demand) = &view.demand {
                        demand.refresh();
                    }
                })),
        )
    }

    fn resolution_control(&self, narrow: bool, has_remote: bool, cx: &Context<Self>) -> Div {
        let control = div().flex_none().flex().items_center().gap_2();
        if let Some((done, total)) = self.names.progress() {
            let progress = tr::resolving(done, total);
            return control
                .child(super::muted(if narrow {
                    format!("{done}/{total}")
                } else {
                    progress
                }))
                .child(
                    Button::new("cancel-resolution")
                        .small()
                        .outline()
                        .icon(Icon::empty().path(assets::CLOSE_ICON))
                        .when(!narrow, |b| b.label(tr::cancel()))
                        .tooltip(tr::cancel())
                        .on_click(cx.listener(|this, _, _, cx| this.cancel_resolution(cx))),
                );
        }
        control.child(
            Button::new("resolve-all")
                .small()
                .outline()
                .icon(Icon::empty().path(assets::ADDRESS_ICON))
                .when(!narrow, |b| b.label(tr::resolve_hostnames()))
                .tooltip(tr::resolve_all_remote_addresses())
                .disabled(!has_remote)
                .on_click(cx.listener(|this, _, _, cx| this.resolve_all(cx))),
        )
    }

    fn toolbar(&self, fit: Fit, search: Div, has_remote: bool, cx: &mut Context<Self>) -> Div {
        let view = cx.weak_entity();
        let filter = self.filter.clone();
        let nested = fit == Fit::FiltersInMenu;
        let current = filter.current_preset();
        let preset = if fit == Fit::Wide {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .text_color(rgb(theme::text_muted()))
                .child(tr::show())
                .child(crate::components::choice::buttons(
                    "socket-presets",
                    Preset::ALL.map(|p| (Some(p), p.label())),
                    current,
                    cx,
                    |view, preset, cx| {
                        if let Some(preset) = preset {
                            view.filter.preset(preset);
                            view.apply_filter(cx);
                        }
                    },
                ))
                .into_any_element()
        } else {
            Button::new("socket-presets")
                .small()
                .outline()
                .dropdown_caret(true)
                .label(tr::filter())
                .dropdown_menu(move |mut menu, window, cx| {
                    for preset in Preset::ALL {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(preset.label())
                                .checked(current == Some(preset))
                                .on_click(move |_, _, cx| {
                                    let _ = view.update(cx, |this, cx| {
                                        this.filter.preset(preset);
                                        this.apply_filter(cx);
                                    });
                                }),
                        );
                    }
                    if nested {
                        menu = menu.separator();
                        for field in Field::ALL {
                            let view = view.clone();
                            let filter = filter.clone();
                            menu = menu.submenu(
                                summary(&filter, field),
                                window,
                                cx,
                                move |menu, window, _| {
                                    filter_menu(menu, window, field, &filter, &view)
                                },
                            );
                        }
                    }
                    menu
                })
                .into_any_element()
        };
        let mut top = div()
            .flex()
            .items_center()
            .gap_2()
            .when(matches!(fit, Fit::Wide | Fit::PresetMenu), |d| d.gap_3())
            .when(fit == Fit::ShortFilters, |d| d.gap_1p5())
            .when(nested, |d| d.flex_wrap())
            .child(search)
            .child(preset);
        if !nested {
            for (field, id) in Field::ALL.into_iter().zip([
                "socket-protocol",
                "socket-ip",
                "socket-scope",
                "socket-state",
            ]) {
                let view = cx.weak_entity();
                let filter = self.filter.clone();
                top = top.child(
                    Button::new(id)
                        .small()
                        .outline()
                        .dropdown_caret(true)
                        .label(if fit == Fit::ShortFilters {
                            short_summary(&filter, field)
                        } else {
                            summary(&filter, field)
                        })
                        .when(fit == Fit::ShortFilters, |button| {
                            button.tooltip(summary(&filter, field))
                        })
                        .dropdown_menu(move |menu, window, _| {
                            filter_menu(menu, window, field, &filter, &view)
                        }),
                );
            }
        }
        let icons = matches!(fit, Fit::Icons | Fit::ShortFilters | Fit::FiltersInMenu);
        let mut actions = div()
            .flex()
            .flex_none()
            .ml_auto()
            .items_center()
            .gap_2()
            .child(self.resolution_control(
                !matches!(fit, Fit::Wide | Fit::PresetMenu),
                has_remote,
                cx,
            ));
        if self.compact {
            actions = actions.child(self.column_menu(cx)).child(
                Button::new("expand-ports")
                    .small()
                    .outline()
                    .label(format!("{} ↗", tr::ports()))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(owner) = &this.owner {
                            cx.emit(Navigate::Expand(owner.clone()));
                        }
                    })),
            );
        } else {
            actions = actions.child(self.picker.button(icons, cx));
        }
        top.child(actions)
    }

    pub(super) fn controls(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let has_remote = self.table.read(cx).delegate().listed().any(|row| {
            row.remote()
                .is_some_and(|r| !r.ip().to_canonical().is_unspecified())
        });
        let fit = if self.compact || self.controls_width == px(0.) {
            Fit::FiltersInMenu
        } else {
            // Measure the actual buttons, including translated labels, the
            // selected filters and any progress counter. Keep the live input
            // out of these trial layouts and give it the remaining space.
            let space = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
            let mut widths = self.toolbar_widths;
            let rem = window.rem_size();
            let scale = window.scale_factor();
            let progress = self.names.progress();
            if widths.rem != rem || widths.scale != scale || widths.progress != progress {
                widths = ToolbarWidths {
                    rem,
                    scale,
                    progress,
                    ..Default::default()
                };
            }
            let fit = widths.choose(self.controls_width, |fit| {
                window.with_id(("ports-measure", fit as usize), |window| {
                    self.toolbar(fit, div().flex_none().w(MIN_SEARCH), has_remote, cx)
                        .into_any_element()
                        .layout_as_root(space, window, cx)
                        .width
                })
            });
            self.toolbar_widths = widths;
            fit
        };
        let search = div()
            .when(self.compact, |d| d.w(px(116.)))
            .when(!self.compact, |d| {
                d.flex_1().min_w(MIN_SEARCH).max_w(px(260.))
            })
            .child(
                Input::new(&self.input).small().cleanable(true).prefix(
                    Icon::empty()
                        .path(assets::SEARCH_ICON)
                        .text_color(rgb(theme::text_muted())),
                ),
            );
        let top = div()
            .relative()
            .w_full()
            .child(super::table::measure(cx.weak_entity(), |v: &mut Self| {
                &mut v.controls_width
            }))
            .child(self.toolbar(fit, search, has_remote, cx));
        let mut controls = div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .py_2()
            .when(!self.compact, |d| d.px_4().py_3())
            .child(top);
        if let Some(owner) = self.owner.as_ref().filter(|_| !self.compact) {
            let label = match owner {
                Selection::App(key) => self
                    .table
                    .read(cx)
                    .delegate()
                    .all()
                    .first()
                    .map(|row| row.application())
                    .unwrap_or(key)
                    .to_owned(),
                Selection::Process(id) => format!("PID {}", id.pid),
            };
            controls = controls.child(
                div().flex().child(
                    Button::new("clear-port-owner")
                        .small()
                        .outline()
                        .label(format!("{label}  ×"))
                        .on_click(cx.listener(|this, _, _, cx| this.set_owner(None, cx))),
                ),
            );
        }
        controls
    }
}

#[cfg(test)]
mod tests {
    use super::super::filters::Value;
    use super::*;

    #[test]
    fn resizing_uses_the_widest_fitting_variant_and_reuses_measurements() {
        let mut widths = ToolbarWidths::default();
        let mut measured = Vec::new();
        let mut choose = |available| {
            widths.choose(px(available), |fit| {
                measured.push(fit);
                match fit {
                    Fit::Wide => px(1200.),
                    Fit::PresetMenu => px(910.),
                    Fit::ResolveIcon => px(830.),
                    Fit::Icons => px(760.),
                    Fit::ShortFilters => px(590.),
                    Fit::FiltersInMenu => unreachable!(),
                }
            })
        };
        assert_eq!(choose(1200.), Fit::Wide);
        assert_eq!(choose(830.), Fit::ResolveIcon);
        assert_eq!(choose(829.), Fit::Icons);
        assert_eq!(choose(600.), Fit::ShortFilters);
        assert_eq!(choose(589.), Fit::FiltersInMenu);
        assert_eq!(choose(910.), Fit::PresetMenu);
        assert_eq!(choose(1201.), Fit::Wide);
        assert_eq!(measured, Fit::OPTIONS);
    }

    #[test]
    fn short_filters_identify_unrestricted_fields_and_selected_values() {
        let mut filter = Filter::new(Preset::Listening);
        assert_eq!(short_summary(&filter, Field::Protocol), tr::protocol());
        assert_eq!(
            short_summary(&filter, Field::State),
            tr::tcp_state(super::super::TcpState::Listen)
        );
        filter.toggle(Field::Scope, Some(Value::Loopback));
        filter.toggle(Field::Scope, Some(Value::Wildcard));
        assert_eq!(
            short_summary(&filter, Field::Scope),
            format!("{} · 2", tr::scope())
        );
    }
}
