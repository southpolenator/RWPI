//! The Settings dialog: a modal panel over the window with one tab per area
//! (Appearance, Refresh, Applications, Service, System), each a column of framed groups.
//! Changes apply and are saved immediately; a group's Reset (shown once it
//! differs from the defaults) and the footer's Reset all restore them. Escape, a
//! click outside or "Close" dismisses it. The dialog shrinks with the window and
//! its tab's content scrolls, so every option stays reachable.

use crate::i18n as tr;
use gpui::{
    div, prelude::*, px, rgb, rgba, svg, AnyElement, Context, Div, ElementId, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, KeyDownEvent, MouseButton, SharedString, Stateful, Window,
};
use gpui_component::{
    select::{SearchableVec, Select, SelectDelegate as _, SelectEvent, SelectItem, SelectState},
    Sizable as _,
};
use rwpi_data::collectors::elevation;
use rwpi_data::collectors::service_control::{self, Status};
use rwpi_data::collectors::task_manager::{self, Action as ManagerAction, Status as ManagerStatus};
use rwpi_data::service::client::Refused;
use rwpi_data::service::history::{Background, BackgroundSpeed};
use rwpi_data::service::protocol;
use rwpi_data::service::source::{with_running_service, Origin};

use crate::{
    assets::{CHEVRON_DOWN_ICON, CHEVRON_LEFT_ICON, CHEVRON_RIGHT_ICON},
    components::{
        choice,
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::muted,
    },
    provider::{DataProvider, Present, ServiceCheck},
    settings::{
        Choice, ContentBreakdown, FigureOutline, Settings, SharedMatching, Switch, ToolbarUsage,
        UpdateSpeed,
    },
    theme,
};

const MIB: u64 = 1 << 20;
/// Choices for the smallest uncertain part worth a mark, as a share of the value.
const PERCENT_CHOICES: [(f64, &str); 4] = [(1., "1%"), (5., "5%"), (10., "10%"), (25., "25%")];
/// Choices for the smallest uncertain part worth a mark, in bytes.
fn bytes_choices() -> [(u64, &'static str); 4] {
    [
        (0, tr::any()),
        (MIB, "1 MiB"),
        (4 * MIB, "4 MiB"),
        (16 * MIB, "16 MiB"),
    ]
}
/// Backdrop dimming the window behind the dialog.
const BACKDROP: u32 = 0x0000_0099;
/// Size of the dialog when the window has room for it. Fixed, so switching tabs
/// does not resize it.
const WIDTH: f32 = 600.;
const HEIGHT: f32 = 540.;
/// Least space kept between the dialog and the window edges.
const MARGIN: f32 = 16.;
/// Width of a row's label; the controls line up after it.
const LABEL_WIDTH: f32 = 150.;

/// A tab of the dialog.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Appearance,
    Refresh,
    Applications,
    Service,
    System,
}

impl Tab {
    const ALL: [Tab; 5] = [
        Tab::Appearance,
        Tab::Refresh,
        Tab::Applications,
        Tab::Service,
        Tab::System,
    ];

    fn label(self) -> &'static str {
        match self {
            Tab::Appearance => tr::appearance(),
            Tab::Refresh => tr::refresh(),
            Tab::Applications => tr::applications(),
            Tab::Service => tr::service(),
            Tab::System => tr::system(),
        }
    }
}

/// A group of the app's own settings, which its Reset restores to the defaults.
/// Every setting the dialog shows is in exactly one (`tests`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    Language,
    Theme,
    Toolbar,
    Usage,
    Speeds,
    AppsRefresh,
    History,
    Navigation,
    Table,
    Counting,
    Scan,
}

impl Group {
    const ALL: [Group; 11] = [
        Group::Language,
        Group::Theme,
        Group::Toolbar,
        Group::Usage,
        Group::Speeds,
        Group::AppsRefresh,
        Group::History,
        Group::Navigation,
        Group::Table,
        Group::Counting,
        Group::Scan,
    ];

    fn reset(self, s: &mut Settings) {
        let d = Settings::default();
        match self {
            Group::Language => s.language = d.language,
            Group::Theme => s.theme = d.theme,
            Group::Toolbar => {
                s.toolbar_position = d.toolbar_position;
                s.toolbar_buttons = d.toolbar_buttons;
            }
            Group::Usage => {
                s.toolbar_usage = d.toolbar_usage;
                s.meter_color = d.meter_color;
                s.figure_outline = d.figure_outline;
            }
            Group::Speeds => {
                for view in views() {
                    (view.set)(s, (view.get)(&d));
                }
            }
            Group::AppsRefresh => {
                s.refresh = d.refresh;
                s.on_battery = d.on_battery;
            }
            Group::History => s.history_window = d.history_window,
            Group::Navigation => s.processes_tab = d.processes_tab,
            Group::Table => {
                s.type_column = d.type_column;
                s.user_column = d.user_column;
                s.exited_ancestors = d.exited_ancestors;
                s.cache_misses = d.cache_misses;
                s.totals = d.totals;
                s.shading = d.shading;
                s.uncertainty_marks = d.uncertainty_marks;
            }
            Group::Counting => s.traces = d.traces,
            Group::Scan => {
                s.recheck = d.recheck;
                s.shared_matching = d.shared_matching;
                s.content_breakdown = d.content_breakdown;
            }
        }
    }

    /// Whether anything in the group differs from the defaults.
    fn changed(self, s: &Settings) -> bool {
        let mut reset = s.clone();
        self.reset(&mut reset);
        reset != *s
    }
}

/// A view with an update speed of its own.
struct ViewSpeed {
    id: &'static str,
    label: &'static str,
    /// What a reading costs, in the label's tooltip.
    tip: &'static str,
    shown: fn(Present) -> bool,
    get: fn(&Settings) -> UpdateSpeed,
    set: fn(&mut Settings, UpdateSpeed),
}

fn views() -> [ViewSpeed; 8] {
    [
        ViewSpeed {
            id: "speed-ram",
            label: "RAM",
            tip: tr::ram_speed_tip(),
            shown: |_| true,
            get: |s| s.system_update,
            set: |s, v| s.system_update = v,
        },
        ViewSpeed {
            id: "speed-cpu",
            label: "CPU",
            tip: tr::cpu_speed_tip(),
            shown: |_| true,
            get: |s| s.cpu_update,
            set: |s, v| s.cpu_update = v,
        },
        ViewSpeed {
            id: "speed-network",
            label: tr::network(),
            tip: tr::network_speed_tip(),
            shown: |_| true,
            get: |s| s.network_update,
            set: |s, v| s.network_update = v,
        },
        ViewSpeed {
            id: "speed-disk",
            label: tr::disk(),
            tip: tr::disk_speed_tip(),
            shown: |_| true,
            get: |s| s.disk_update,
            set: |s, v| s.disk_update = v,
        },
        ViewSpeed {
            id: "speed-gpu",
            label: "GPU",
            tip: tr::gpu_speed_tip(),
            shown: |p| p.gpu,
            get: |s| s.gpu_update,
            set: |s, v| s.gpu_update = v,
        },
        ViewSpeed {
            id: "speed-npu",
            label: "NPU",
            tip: tr::npu_speed_tip(),
            shown: |p| p.npu,
            get: |s| s.npu_update,
            set: |s, v| s.npu_update = v,
        },
        ViewSpeed {
            id: "speed-bluetooth",
            label: "Bluetooth",
            tip: tr::bluetooth_speed_tip(),
            shown: |p| p.bluetooth,
            get: |s| s.bluetooth_update,
            set: |s, v| s.bluetooth_update = v,
        },
        ViewSpeed {
            id: "speed-power",
            label: tr::power(),
            tip: tr::power_speed_tip(),
            shown: |p| p.power,
            get: |s| s.power_update,
            set: |s, v| s.power_update = v,
        },
    ]
}

/// The speed every shown view updates at, or `None` when they differ.
fn common_speed(settings: &Settings, present: Present) -> Option<UpdateSpeed> {
    let mut speeds = views()
        .into_iter()
        .filter(|view| (view.shown)(present))
        .map(|view| (view.get)(settings));
    let first = speeds.next()?;
    speeds.all(|speed| speed == first).then_some(first)
}

/// Emitted when the dialog should close; `RootView` owns it.
pub struct Dismissed;

// The user can change language while an action is in progress.
type Label = fn() -> &'static str;

enum ActionOutcome {
    Done(Label),
    Cancelled(Label),
    Failed(Label, anyhow::Error),
}

impl ActionOutcome {
    fn message(&self) -> String {
        match self {
            Self::Done(done) => done().into(),
            Self::Cancelled(action) => tr::action_cancelled(action()),
            Self::Failed(action, error) => tr::action_failed(action(), error),
        }
    }
}

impl SelectItem for tr::Language {
    type Value = Self;

    fn title(&self) -> SharedString {
        self.name().into()
    }

    fn value(&self) -> &Self {
        self
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.trim().to_lowercase();
        [self.name(), self.english_name(), self.key()]
            .iter()
            .any(|s| s.to_lowercase().contains(&query))
    }
}

type LanguageList = SearchableVec<tr::Language>;

pub struct SettingsDialog {
    language: Entity<SelectState<LanguageList>>,
    focus: FocusHandle,
    tab: Tab,
    /// The per-view update speeds are shown (opened when they differ).
    per_view: bool,
    /// The memory scan's options are shown (opened when they are not the
    /// defaults).
    scan_options: bool,
    /// The RWPI service's state, read when the Refresh or Service tab is shown
    /// and after each action.
    service: Option<Status>,
    /// How often the running service samples the charts in the background;
    /// `None` until read (or without a running service).
    background: Option<Background>,
    /// A recording change is waiting for elevation or the service.
    background_busy: bool,
    /// Why the background speeds could not be set.
    background_error: Option<anyhow::Error>,
    /// The running service refused this user: it serves administrators only.
    refused: bool,
    /// The service hands other users' command lines to clients that are not
    /// elevated (`service_control::COMMAND_LINES_UNELEVATED`).
    command_lines_unelevated: bool,
    /// A service action is running (its label).
    busy: Option<Label>,
    /// How the last service action ended.
    outcome: Option<ActionOutcome>,
    manager: std::io::Result<ManagerStatus>,
    manager_busy: bool,
    manager_outcome: Option<ActionOutcome>,
    /// Scroll position of the shown tab's content.
    scroll: ScrollState,
}

impl EventEmitter<Dismissed> for SettingsDialog {}

impl Focusable for SettingsDialog {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = cx.global::<Settings>();
        let per_view = common_speed(settings, Present::of(cx)).is_none();
        let scan_options = Group::Scan.changed(settings);
        let selected = settings.language;
        let language = cx.new(|cx| {
            let items = SearchableVec::new(tr::Language::choices().collect::<Vec<_>>());
            let index = items.position(&selected);
            SelectState::new(items, index, window, cx).searchable(true)
        });
        cx.subscribe(
            &language,
            |this, _, event: &SelectEvent<LanguageList>, cx| {
                if let SelectEvent::Confirm(Some(value)) = event {
                    this.update(cx, |s| s.language = *value);
                }
            },
        )
        .detach();
        // Reset and Reset all can change the selection outside the picker.
        cx.observe_global_in::<Settings>(window, |this, window, cx| {
            let selected = cx.global::<Settings>().language;
            if this.language.read(cx).selected_value() != Some(&selected) {
                this.language.update(cx, |state, cx| {
                    state.set_selected_value(&selected, window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
        Self {
            language,
            focus: cx.focus_handle(),
            tab: Tab::Appearance,
            per_view,
            scan_options,
            service: None,
            background: None,
            background_busy: false,
            background_error: None,
            refused: false,
            command_lines_unelevated: false,
            busy: None,
            outcome: None,
            manager: task_manager::status(),
            manager_busy: false,
            manager_outcome: None,
            scroll: ScrollState::default(),
        }
    }

    fn update(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        cx.update_global::<Settings, _>(|settings, _| {
            change(settings);
            if let Err(e) = settings.save() {
                tracing::warn!("cannot save settings: {e:#}");
            }
        });
        cx.notify();
    }

    fn show(&mut self, tab: Tab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            if matches!(tab, Tab::Refresh | Tab::Service) {
                self.read_service();
                self.read_background(cx);
            }
            if tab == Tab::System {
                self.read_manager();
            }
            // Each tab opens at its top.
            self.scroll = ScrollState::default();
            cx.notify();
        }
    }

    /// The title followed by the tabs, in one row to leave small windows more room
    /// for the options.
    fn header(&self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .flex_wrap()
            .flex_none()
            .items_end()
            .gap_3()
            .px_5()
            .pt_2()
            .border_b_1()
            .border_color(rgb(theme::border()))
            .child(div().pb_1p5().text_lg().child(tr::settings()))
            .children(Tab::ALL.iter().enumerate().map(|(i, &tab)| {
                tab_button(("settings-tab", i), tab.label(), tab == self.tab)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(tab, cx)))
            }))
    }

    /// The shown tab's groups.
    fn content(&self, cx: &mut Context<Self>) -> Div {
        let groups = match self.tab {
            Tab::Appearance => vec![
                self.language_group(cx),
                self.theme_group(cx),
                self.toolbar_group(cx),
                self.usage_group(cx),
            ],
            Tab::Refresh => vec![self.speeds_group(cx), self.background_group(cx)],
            Tab::Applications => vec![
                self.navigation_group(cx),
                self.apps_refresh_group(cx),
                group(
                    tr::history_title(),
                    None,
                    self.reset_link(Group::History, cx),
                    body().child(row(
                        tr::history_duration(),
                        Some(tr::history_tip()),
                        self.choices(
                            cx,
                            "process-history",
                            cx.global::<Settings>().history_window,
                            |s, v| s.history_window = v,
                        ),
                    )),
                ),
                self.table_group(cx),
                self.counting_group(cx),
                self.scan_group(cx),
            ],
            Tab::System => vec![self.task_manager_group(cx)],
            Tab::Service => {
                let mut groups = vec![self.service_group(cx)];
                if self.installed() && self.busy.is_none() {
                    groups.push(self.privacy_group(cx));
                }
                groups
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .px_5()
            .py_4()
            .children(groups)
    }

    /// Restores `group`'s defaults; shown only when something in it differs.
    fn reset_link(&self, group: Group, cx: &mut Context<Self>) -> Option<AnyElement> {
        group.changed(cx.global::<Settings>()).then(|| {
            link(("reset", group as usize), tr::reset())
                .on_click(cx.listener(move |this, _, _, cx| this.update(cx, |s| group.reset(s))))
                .into_any_element()
        })
    }

    fn language_group(&self, cx: &mut Context<Self>) -> Div {
        let menu = Select::new(&self.language)
            .small()
            .accessibility_label(tr::language())
            .placeholder(cx.global::<Settings>().language.name())
            .search_placeholder(tr::filter_by_name())
            .empty(|_, _| muted(tr::nothing_to_list()).p_3());
        group(
            tr::language(),
            None,
            self.reset_link(Group::Language, cx),
            body()
                .when(tr::rtl(), |d| d.items_end())
                .child(div().w(px(260.)).max_w_full().child(menu)),
        )
    }

    fn theme_group(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.global::<Settings>().theme;
        group(
            tr::theme(),
            None,
            self.reset_link(Group::Theme, cx),
            body().child(row(
                tr::colors(),
                Some(tr::theme_tip()),
                self.choices(cx, "theme", theme, |s, v| s.theme = v),
            )),
        )
    }

    fn toolbar_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        group(
            tr::toolbar(),
            None,
            self.reset_link(Group::Toolbar, cx),
            body()
                .child(row(
                    tr::position(),
                    None,
                    self.choices(cx, "toolbar-position", settings.toolbar_position, |s, v| {
                        s.toolbar_position = v
                    }),
                ))
                .child(row(
                    tr::buttons(),
                    Some(tr::toolbar_buttons_tip()),
                    self.choices(cx, "toolbar-buttons", settings.toolbar_buttons, |s, v| {
                        s.toolbar_buttons = v
                    }),
                )),
        )
    }

    fn usage_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        let off = settings.toolbar_usage == ToolbarUsage::Off;
        group(
            tr::live_usage_on_tabs(),
            None,
            self.reset_link(Group::Usage, cx),
            body()
                .child(row(
                    tr::show_usage(),
                    Some(tr::usage_tip()),
                    self.choices(cx, "toolbar-usage", settings.toolbar_usage, |s, v| {
                        s.toolbar_usage = v
                    }),
                ))
                .child(
                    row(
                        tr::meter_color(),
                        Some(tr::meter_tip()),
                        self.choices(cx, "toolbar-meter-color", settings.meter_color, |s, v| {
                            s.meter_color = v
                        }),
                    )
                    .when(off, dimmed),
                )
                .child(
                    row(
                        tr::outline_the_figure(),
                        Some(tr::outline_tip()),
                        choice::switch(
                            "toolbar-figure-outline",
                            settings.figure_outline == FigureOutline::On,
                            cx,
                            |this: &mut Self, on, cx| {
                                this.update(cx, |s| {
                                    s.figure_outline = if on {
                                        FigureOutline::On
                                    } else {
                                        FigureOutline::Off
                                    }
                                })
                            },
                        ),
                    )
                    .when(off, dimmed),
                ),
        )
    }

    fn speeds_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        let present = Present::of(cx);
        let common = common_speed(&settings, present);
        let all = div()
            .flex()
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .items_center()
            .gap_2()
            .child(choice::buttons(
                "update-speed",
                UpdateSpeed::ALL
                    .iter()
                    .map(|&speed| (Some(speed), speed.label())),
                common,
                cx,
                |this: &mut Self, speed, cx| {
                    if let Some(speed) = speed {
                        this.update(cx, |s| {
                            for view in views() {
                                (view.set)(s, speed);
                            }
                        })
                    }
                },
            ))
            .when(common.is_none(), |d| d.child(muted(tr::per_view_lower())));
        let expander = expander(
            "per-view",
            tr::per_view(),
            self.per_view,
            (common.is_none() && !self.per_view).then_some(tr::set_separately()),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.per_view = !this.per_view;
            cx.notify();
        }));
        let per_view = self.per_view.then(|| {
            body()
                .gap_2()
                .children(
                    views()
                        .iter()
                        .filter(|view| (view.shown)(present))
                        .map(|view| {
                            let set = view.set;
                            sub_row(
                                view.label,
                                Some(view.tip),
                                choice::buttons(
                                    view.id,
                                    UpdateSpeed::ALL.iter().map(|&speed| (speed, speed.label())),
                                    (view.get)(&settings),
                                    cx,
                                    move |this: &mut Self, speed, cx| {
                                        this.update(cx, |s| set(s, speed))
                                    },
                                ),
                            )
                        }),
                )
        });
        group(
            tr::while_rwpi_is_open(),
            None,
            self.reset_link(Group::Speeds, cx),
            body()
                .child(row(tr::update_speed(), Some(tr::update_speed_tip()), all))
                .child(expander)
                .children(per_view)
                .child(muted(tr::sampling_note())),
        )
    }

    fn background_group(&self, cx: &mut Context<Self>) -> Div {
        let reset =
            self.background
                .filter(|&b| b != Background::default())
                .map(|_| {
                    link("reset-background", tr::reset())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.set_background(Background::default(), cx)
                        }))
                        .into_any_element()
                });
        let content = match self.background {
            Some(background) => {
                let speeds =
                    |cx: &mut Context<Self>,
                     id: &'static str,
                     allow_off: bool,
                     current: BackgroundSpeed,
                     with: fn(Background, BackgroundSpeed) -> Background| {
                        choice::buttons(
                            id,
                            BackgroundSpeed::ALL
                                .into_iter()
                                .filter(|speed| allow_off || *speed != BackgroundSpeed::Off)
                                .map(|speed| (speed, background_label(speed))),
                            current,
                            cx,
                            move |this: &mut Self, speed, cx| {
                                this.set_background(with(background, speed), cx)
                            },
                        )
                    };
                body()
                    .child(row(
                        tr::plugged_in(),
                        None,
                        speeds(
                            cx,
                            "background-plugged",
                            true,
                            background.plugged,
                            |b, speed| Background {
                                plugged: speed,
                                ..b
                            },
                        ),
                    ))
                    .child(row(
                        tr::on_battery(),
                        None,
                        speeds(
                            cx,
                            "background-battery",
                            true,
                            background.battery,
                            |b, speed| Background {
                                battery: speed,
                                ..b
                            },
                        ),
                    ))
                    .child(muted(tr::background_note()))
                    .child(row(
                        tr::process_history(),
                        Some(tr::process_history_service_tip()),
                        choice::buttons(
                            "background-processes",
                            [(false, tr::off()), (true, tr::on())],
                            background.processes,
                            cx,
                            move |this: &mut Self, processes, cx| {
                                this.set_background(
                                    Background {
                                        processes,
                                        ..background
                                    },
                                    cx,
                                )
                            },
                        ),
                    ))
                    .when(background.processes, |d| {
                        d.child(row(
                            tr::history_duration(),
                            None,
                            choice::buttons(
                                "background-window",
                                crate::settings::HistoryWindow::ALL
                                    .iter()
                                    .map(|&w| (w, w.label())),
                                background.process_window,
                                cx,
                                move |this: &mut Self, process_window, cx| {
                                    this.set_background(
                                        Background {
                                            process_window,
                                            ..background
                                        },
                                        cx,
                                    )
                                },
                            ),
                        ))
                    })
                    .when(background.processes, |d| {
                        d.child(row(
                            tr::plugged_in(),
                            None,
                            speeds(
                                cx,
                                "history-plugged",
                                false,
                                background.process_plugged,
                                |b, speed| Background {
                                    process_plugged: speed,
                                    ..b
                                },
                            ),
                        ))
                        .child(row(
                            tr::on_battery(),
                            None,
                            speeds(
                                cx,
                                "history-battery",
                                true,
                                background.process_battery,
                                |b, speed| Background {
                                    process_battery: speed,
                                    ..b
                                },
                            ),
                        ))
                    })
            }
            None if self.refused => body().child(muted(tr::background_admin_only())),
            None => body().child(
                div()
                    .flex()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .items_center()
                    .gap_3()
                    .child(muted(tr::needs_the_rwpi_service_running()))
                    .child(
                        link("open-service", tr::service_settings())
                            .on_click(cx.listener(|this, _, _, cx| this.show(Tab::Service, cx))),
                    ),
            ),
        };
        group(
            tr::while_rwpi_is_closed(),
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(badge(tr::service_badge(), theme::good()))
                    .when(self.background.is_some(), |d| {
                        d.child(badge("UAC", theme::warning()))
                    }),
            ),
            reset,
            content
                .when(self.background_busy, |d| {
                    d.child(muted(format!("{}…", tr::changing())))
                })
                .when_some(self.background_error.as_ref(), |d, e| {
                    d.child(muted(tr::cannot_set(e)))
                }),
        )
    }

    fn apps_refresh_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        group(
            tr::refresh(),
            None,
            self.reset_link(Group::AppsRefresh, cx),
            body()
                .child(row(
                    tr::refresh_every(),
                    None,
                    self.choices(cx, "refresh", settings.refresh, |s, v| s.refresh = v),
                ))
                .child(row(
                    tr::on_battery(),
                    None,
                    self.choices(cx, "battery", settings.on_battery, |s, v| s.on_battery = v),
                ))
                .child(muted(tr::refresh_note())),
        )
    }

    fn navigation_group(&self, cx: &mut Context<Self>) -> Div {
        group(
            tr::navigation(),
            None,
            self.reset_link(Group::Navigation, cx),
            body().child(row(
                tr::processes(),
                None,
                choice::buttons(
                    "processes-tab",
                    [
                        (Switch::Off, tr::inside_applications()),
                        (Switch::On, tr::separate_toolbar_tab()),
                    ],
                    cx.global::<Settings>().processes_tab,
                    cx,
                    |this: &mut Self, placement, cx| {
                        this.update(cx, |s| s.processes_tab = placement)
                    },
                ),
            )),
        )
    }

    fn table_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        let marks = settings.uncertainty_marks;
        // Thresholds stay visible, and editable, while marks are off.
        let thresholds = marks.unwrap_or_default();
        let on_off = |on| if on { Switch::On } else { Switch::Off };

        // By index: the shares are floats, matched to the setting within rounding.
        let percent = choice::buttons(
            "percent",
            PERCENT_CHOICES
                .iter()
                .enumerate()
                .map(|(i, &(_, label))| (Some(i), label)),
            PERCENT_CHOICES
                .iter()
                .position(|&(percent, _)| (thresholds.fraction * 100. - percent).abs() < 1e-6),
            cx,
            |this: &mut Self, i, cx| {
                let Some(&(percent, _)) = i.and_then(|i| PERCENT_CHOICES.get(i)) else {
                    return;
                };
                this.update(cx, |s| {
                    let mut t = s.uncertainty_marks.unwrap_or_default();
                    t.fraction = percent / 100.;
                    s.uncertainty_marks = Some(t);
                })
            },
        );
        let bytes = choice::buttons(
            "bytes",
            bytes_choices().iter().map(|&(bytes, label)| (bytes, label)),
            thresholds.min_bytes,
            cx,
            |this: &mut Self, bytes, cx| {
                this.update(cx, |s| {
                    let mut t = s.uncertainty_marks.unwrap_or_default();
                    t.min_bytes = bytes;
                    s.uncertainty_marks = Some(t);
                })
            },
        );
        group(
            tr::table(),
            None,
            self.reset_link(Group::Table, cx),
            body()
                .child(row(
                    tr::type_column(),
                    Some(tr::type_column_tip()),
                    choice::switch(
                        "applications-type-column",
                        settings.type_column.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| {
                            this.update(cx, |s| s.type_column = on_off(on))
                        },
                    ),
                ))
                .child(row(
                    tr::exited_ancestors(),
                    Some(tr::show_exited_ancestors()),
                    choice::switch(
                        "applications-exited-ancestors",
                        settings.exited_ancestors.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| {
                            this.update(cx, |s| s.exited_ancestors = on_off(on))
                        },
                    ),
                ))
                .child(row(
                    tr::user_column(),
                    None,
                    choice::switch(
                        "applications-user-column",
                        settings.user_column.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| {
                            this.update(cx, |s| s.user_column = on_off(on))
                        },
                    ),
                ))
                .child(row(
                    tr::cache_misses(),
                    Some(tr::cache_misses_tip()),
                    choice::switch(
                        "applications-cache-misses",
                        settings.cache_misses.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| {
                            this.update(cx, |s| s.cache_misses = on_off(on))
                        },
                    ),
                ))
                .child(row(
                    tr::totals_row(),
                    Some(tr::totals_tip()),
                    choice::switch(
                        "summary-totals",
                        settings.totals.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| this.update(cx, |s| s.totals = on_off(on)),
                    ),
                ))
                .child(row(
                    tr::shading(),
                    Some(tr::shading_tip()),
                    choice::switch(
                        "summary-shading",
                        settings.shading.is_on(),
                        cx,
                        move |this: &mut Self, on, cx| this.update(cx, |s| s.shading = on_off(on)),
                    ),
                ))
                .child(row(
                    tr::mark_uncertain(),
                    Some(tr::uncertainty_tip()),
                    choice::switch("marks", marks.is_some(), cx, |this: &mut Self, on, cx| {
                        this.update(cx, |s| {
                            s.uncertainty_marks =
                                on.then_some(s.uncertainty_marks.unwrap_or_default());
                        })
                    }),
                ))
                .child(sub_row(tr::off_by_at_least(), None, percent).when(marks.is_none(), dimmed))
                .child(sub_row(tr::and_at_least(), None, bytes).when(marks.is_none(), dimmed)),
        )
    }

    fn counting_group(&self, cx: &mut Context<Self>) -> Div {
        let traces = cx.global::<Settings>().traces;
        let elevated = matches!(
            DataProvider::global(cx).apps.read(cx).origin(),
            Origin::Service { elevated: true, .. } | Origin::Local { elevated: true }
        );
        group(
            tr::network_and_disk_i_o(),
            (!elevated).then(|| badge(tr::admin_badge(), theme::warning())),
            self.reset_link(Group::Counting, cx),
            body()
                .child(row(
                    tr::count(),
                    Some(tr::counting_tip()),
                    self.choices(cx, "traces", traces, |s, v| s.traces = v),
                ))
                .child(muted(tr::counting_note())),
        )
    }

    fn scan_group(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        let expander = expander(
            "scan-options",
            if self.scan_options {
                tr::hide_options()
            } else {
                tr::show_options()
            },
            self.scan_options,
            Some(tr::faster_scans_note()),
        )
        .on_click(cx.listener(|this, _, _, cx| {
            this.scan_options = !this.scan_options;
            cx.notify();
        }));
        let options = self.scan_options.then(|| {
            body()
                .p_0()
                .child(row(
                    tr::recheck_all(),
                    Some(tr::recheck_tip()),
                    self.choices(cx, "recheck", settings.recheck, |s, v| s.recheck = v),
                ))
                .child(row(
                    tr::match_contents(),
                    Some(tr::matching_tip()),
                    choice::switch(
                        "matching",
                        settings.shared_matching == SharedMatching::Contents,
                        cx,
                        |this: &mut Self, on, cx| {
                            this.update(cx, |s| {
                                s.shared_matching = if on {
                                    SharedMatching::Contents
                                } else {
                                    SharedMatching::SizeOnly
                                }
                            })
                        },
                    ),
                ))
                .child(row(
                    tr::content_breakdown(),
                    Some(tr::breakdown_tip()),
                    choice::switch(
                        "breakdown",
                        settings.content_breakdown == ContentBreakdown::On,
                        cx,
                        |this: &mut Self, on, cx| {
                            this.update(cx, |s| {
                                s.content_breakdown = if on {
                                    ContentBreakdown::On
                                } else {
                                    ContentBreakdown::Off
                                }
                            })
                        },
                    ),
                ))
        });
        group(
            tr::memory_scan(),
            None,
            self.reset_link(Group::Scan, cx),
            body().child(expander).children(options),
        )
    }

    fn read_background(&mut self, cx: &mut Context<Self>) {
        if !self.background_busy {
            self.refresh_background(None, cx);
        }
    }

    fn set_background(&mut self, background: Background, cx: &mut Context<Self>) {
        if self.background_busy || self.background == Some(background) {
            return;
        }
        self.background_busy = true;
        self.background_error = None;
        self.refresh_background(Some(background), cx);
        cx.notify();
    }

    /// Keep writes serialized until the service reports its actual settings,
    /// including when the user declined the UAC prompt.
    fn refresh_background(&mut self, change: Option<Background>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (set, read) = cx
                .background_spawn(async move {
                    let set = change.map(write_background);
                    (set, with_running_service(|s| s.background()))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(result) = set {
                    this.background_busy = false;
                    this.background_error = result.err();
                } else if this.background_busy {
                    return;
                }
                this.refused = matches!(&read, Err(e) if e.downcast_ref::<Refused>().is_some());
                this.background = match read {
                    Ok(background) => background,
                    Err(e) => {
                        tracing::warn!("cannot read the service's settings: {e:#}");
                        None
                    }
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn task_manager_group(&self, cx: &mut Context<Self>) -> Div {
        let mut content = body();
        let mut controls = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .items_center()
            .when(tr::rtl(), |d| d.flex_row_reverse());
        match &self.manager {
            Ok(status) => {
                let state = match status {
                    ManagerStatus::Windows => tr::task_manager(),
                    ManagerStatus::Rwpi => "RWPI",
                    ManagerStatus::Other(_) => tr::other(),
                };
                content = content.child(row(tr::state(), None, div().text_sm().child(state)));
                if let ManagerStatus::Other(command) = status {
                    content = content.child(div().text_sm().child(command.clone()));
                } else {
                    content = content.child(muted(tr::task_manager_note()));
                }
                if !self.manager_busy {
                    let actions: [(ManagerAction, Label); 3] = [
                        (ManagerAction::Replace, tr::use_rwpi),
                        (ManagerAction::Restore, tr::restore_task_manager),
                        (ManagerAction::Update, tr::update),
                    ];
                    for (i, (action, label)) in actions.into_iter().enumerate() {
                        if action.allowed(status)
                            && (action != ManagerAction::Update || !task_manager::running_copy())
                        {
                            controls = controls.child(
                                button(("manager-action", i), label()).on_click(cx.listener(
                                    move |this, _, _, cx| this.change_manager(action, label, cx),
                                )),
                            );
                        }
                    }
                }
            }
            Err(e) => content = content.child(muted(format!("{} ({e})", tr::unknown()))),
        }
        if self.manager_busy {
            controls = controls.child(muted(format!("{}…", tr::changing())));
        } else {
            controls = controls.child(link("manager-refresh", tr::refresh_now()).on_click(
                cx.listener(|this, _, _, cx| {
                    this.read_manager();
                    cx.notify();
                }),
            ));
        }
        group(
            tr::task_manager(),
            Some(badge(tr::admin_badge(), theme::warning())),
            None,
            content
                .child(controls)
                .when_some(self.manager_outcome.as_ref(), |d, outcome| {
                    d.child(muted(outcome.message()))
                }),
        )
    }

    fn read_manager(&mut self) {
        self.manager = task_manager::status();
        self.manager_outcome = None;
    }

    fn change_manager(&mut self, action: ManagerAction, label: Label, cx: &mut Context<Self>) {
        self.manager_busy = true;
        self.manager_outcome = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { crate::task_manager::change(action) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.manager_busy = false;
                this.read_manager();
                this.manager_outcome = match result {
                    Ok(true) if action == ManagerAction::Update => {
                        Some(ActionOutcome::Done(tr::installed))
                    }
                    Ok(true) => None,
                    Ok(false) => Some(ActionOutcome::Cancelled(label)),
                    Err(e) => Some(ActionOutcome::Failed(label, e)),
                };
                cx.notify();
            });
        })
        .detach();
    }

    fn read_service(&mut self) {
        self.command_lines_unelevated = service_control::command_lines_unelevated();
        self.service = match service_control::status() {
            Ok(status) => Some(status),
            Err(e) => {
                tracing::warn!("cannot read the RWPI service's state: {e:#}");
                None
            }
        };
    }

    fn installed(&self) -> bool {
        matches!(
            self.service,
            Some(Status::Stopped | Status::Running { .. } | Status::Changing)
        )
    }

    /// The RWPI service: its state, where the data comes from, and what can be
    /// done with it.
    fn service_group(&self, cx: &mut Context<Self>) -> Div {
        let origin = DataProvider::global(cx).apps.read(cx).origin();
        let state = match self.service {
            None => tr::unknown().to_string(),
            Some(Status::NotInstalled) => tr::not_installed().to_string(),
            Some(Status::Stopped) => tr::installed_stopped().to_string(),
            Some(Status::Changing) => tr::starting_or_stopping().to_string(),
            Some(Status::Running { pid }) => tr::running_process_pid(pid),
        };
        let used = match origin {
            Origin::Service { elevated: true, .. } => tr::service_admin().to_string(),
            Origin::Service { .. } => tr::service_limited().to_string(),
            Origin::Local { elevated: true } => tr::app_admin().to_string(),
            Origin::Local { elevated: false } => tr::app_limited().to_string(),
        };
        let mut actions: Vec<(Label, ServiceAction)> = Vec::new();
        match self.service {
            Some(Status::NotInstalled) => actions.push((tr::install, ServiceAction::Install)),
            Some(Status::Stopped) => {
                actions.push((tr::start, ServiceAction::Start));
                actions.push((tr::update, ServiceAction::Install));
                actions.push((tr::remove, ServiceAction::Uninstall));
            }
            Some(Status::Running { .. }) => {
                actions.push((tr::stop, ServiceAction::Stop));
                actions.push((tr::update, ServiceAction::Install));
                actions.push((tr::remove, ServiceAction::Uninstall));
            }
            Some(Status::Changing) | None => {}
        }
        // Running but not used: most likely another build of RWPI installed it.
        let mismatch = matches!(self.service, Some(Status::Running { .. }))
            && matches!(origin, Origin::Local { .. })
            && !self.refused;
        let other_build = matches!(
            origin,
            Origin::Service {
                other_build: true,
                ..
            }
        );
        let controls =
            match self.busy {
                Some(label) => div().text_sm().child(format!("{}…", label())),
                None => div()
                    .flex()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .flex_wrap()
                    .gap_2()
                    .children(actions.into_iter().enumerate().map(|(i, (label, action))| {
                        button(("service-action", i), label()).on_click(cx.listener(
                            move |this, _, _, cx| this.run_service_action(action, label, cx),
                        ))
                    })),
            };
        group(
            tr::rwpi_service(),
            None,
            None,
            body()
                .child(muted(tr::service_description()))
                .child(row(tr::state(), None, div().text_sm().child(state)))
                .child(row(tr::data_from(), None, div().text_sm().child(used)))
                .when(mismatch, |d| d.child(muted(tr::service_unused())))
                .when(self.refused, |d| d.child(muted(tr::service_admin_only())))
                .when(other_build, |d| d.child(muted(tr::service_other_build())))
                .child(row(tr::service(), None, controls))
                .when_some(self.outcome.as_ref(), |d, outcome| {
                    d.child(muted(outcome.message()))
                }),
        )
    }

    fn privacy_group(&self, cx: &mut Context<Self>) -> Div {
        group(
            tr::privacy(),
            None,
            None,
            body().child(row(
                tr::command_lines(),
                Some(tr::command_line_tip()),
                div()
                    .flex()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .items_center()
                    .gap_2()
                    .child(choice::buttons(
                        "command-lines",
                        [
                            (false, tr::administrator_rwpi_only()),
                            (true, tr::any_rwpi()),
                        ],
                        self.command_lines_unelevated,
                        cx,
                        |this: &mut Self, on, cx| {
                            if on != this.command_lines_unelevated {
                                this.run_service_action(
                                    ServiceAction::CommandLines(on),
                                    tr::command_lines,
                                    cx,
                                );
                            }
                        },
                    ))
                    .child(badge("UAC", theme::warning())),
            )),
        )
    }

    /// Runs `action` off the UI thread (installing waits for the UAC prompt),
    /// then reads the service's state again and has the data use it.
    fn run_service_action(&mut self, action: ServiceAction, label: Label, cx: &mut Context<Self>) {
        self.busy = Some(match action {
            ServiceAction::Install => tr::installing,
            ServiceAction::Uninstall => tr::removing,
            ServiceAction::Start => tr::starting,
            ServiceAction::Stop => tr::stopping,
            ServiceAction::CommandLines(_) => tr::changing,
        });
        self.outcome = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { action.run() }).await;
            let _ = this.update(cx, |this, cx| {
                this.busy = None;
                if matches!((action, &result), (ServiceAction::Install, Ok(Some(_)))) {
                    ServiceCheck::updated(cx);
                }
                this.outcome = Some(match result {
                    Ok(Some(done)) => ActionOutcome::Done(done),
                    Ok(None) => ActionOutcome::Cancelled(label),
                    Err(e) => ActionOutcome::Failed(label, e),
                });
                this.read_service();
                this.read_background(cx);
                // The data moves to or from the service at the next pass,
                // asked for now.
                DataProvider::reconnect_service(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Restores every group's defaults, the service's background speeds too.
    fn reset_all(&mut self, cx: &mut Context<Self>) {
        self.update(cx, |s| Group::ALL.iter().for_each(|g| g.reset(s)));
        if self.background.is_some_and(|b| b != Background::default()) {
            self.set_background(Background::default(), cx);
        }
    }

    /// One button per value of `C`, the current one selected.
    fn choices<C: Choice>(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        current: C,
        set: fn(&mut Settings, C),
    ) -> AnyElement {
        choice::buttons(
            id,
            C::ALL.iter().map(|&value| (value, value.label())),
            current,
            cx,
            move |this: &mut Self, value, cx| this.update(cx, |s| set(s, value)),
        )
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = WIDTH.min(f32::from(viewport.width) - 2. * MARGIN).max(0.);
        let height = HEIGHT.min(f32::from(viewport.height) - 2. * MARGIN).max(0.);

        let footer = div()
            .flex_none()
            .flex()
            .when(tr::rtl(), |d| d.flex_row_reverse())
            .items_center()
            .gap_3()
            .px_5()
            .py_2()
            .border_t_1()
            .border_color(rgb(theme::border()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .when(self.tab != Tab::System, |d| {
                        d.child(muted(tr::settings_saved()))
                    }),
            )
            .child(
                link("settings-reset-all", tr::reset_all())
                    .on_click(cx.listener(|this, _, _, cx| this.reset_all(cx))),
            )
            .child(
                button("settings-close", tr::close())
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismissed))),
            );
        let dialog = div()
            .id("settings-dialog")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(Dismissed);
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(Dismissed)))
            .w(px(width))
            .h(px(height))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded_lg()
            .bg(rgb(theme::panel()))
            .border_1()
            .border_color(rgb(theme::border()))
            .shadow_lg()
            .child(self.header(cx))
            .child(
                scroll_y("settings-content", &self.scroll, self.content(cx))
                    .flex_1()
                    .w_full(),
            )
            .child(footer);
        // The backdrop takes all mouse input, so the window behind stays inert.
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(BACKDROP))
            .flex()
            .items_center()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(dialog)
    }
}

/// A background speed as the Refresh tab offers it.
fn background_label(speed: BackgroundSpeed) -> &'static str {
    match speed {
        BackgroundSpeed::High => tr::background_high(),
        BackgroundSpeed::Normal => tr::background_normal(),
        BackgroundSpeed::Low => tr::background_low(),
        BackgroundSpeed::Off => tr::off(),
    }
}

/// A framed group: a header strip with the title, an optional badge (what it
/// needs) and an optional Reset link, over its rows.
fn group(title: &'static str, badge: Option<Div>, reset: Option<AnyElement>, content: Div) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .rounded_lg()
        .border_1()
        .border_color(rgb(theme::border()))
        .overflow_hidden()
        .child(
            div()
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .items_center()
                .gap_2()
                .px_3p5()
                .py_1p5()
                .bg(rgb(theme::chrome()))
                .border_b_1()
                .border_color(rgb(theme::border()))
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(theme::text_muted()))
                        .child(title.to_uppercase()),
                )
                .children(badge)
                .child(div().flex_1())
                .children(reset),
        )
        .child(content)
}

/// A group's rows.
fn body() -> Div {
    div().flex().flex_col().gap_2().px_3p5().py_2p5()
}

/// A label, with its explanation in an ⓘ tooltip, and its control; the control
/// moves under the label when the dialog is too narrow for both.
fn row(label: &'static str, tip: Option<&'static str>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .child(
            div()
                .w(px(LABEL_WIDTH))
                .flex_none()
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .items_center()
                .gap_1p5()
                .text_sm()
                .child(
                    div()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .overflow_hidden()
                        .child(label),
                )
                .when_some(tip, |d, tip| d.child(info(label, tip))),
        )
        .child(control)
}

/// A row that refines the one above it: indented, its label muted.
fn sub_row(label: &'static str, tip: Option<&'static str>, control: impl IntoElement) -> Div {
    div()
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .child(
            div()
                .w(px(LABEL_WIDTH))
                .flex_none()
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .items_center()
                .gap_1p5()
                .map(|d| if tr::rtl() { d.pr_4() } else { d.pl_4() })
                .text_sm()
                .text_color(rgb(theme::text_muted()))
                .child(
                    div()
                        .min_w(px(0.))
                        .whitespace_normal()
                        .overflow_hidden()
                        .child(label),
                )
                .when_some(tip, |d, tip| d.child(info(label, tip))),
        )
        .child(control)
}

/// A row that does nothing in the current state (its parent option is off).
fn dimmed(row: Div) -> Div {
    row.opacity(0.5)
}

/// An "i" in a circle whose tooltip explains the setting.
fn info(label: &'static str, tip: &'static str) -> Stateful<Div> {
    div()
        .id(ElementId::Name(SharedString::from(format!("info-{label}"))))
        .size(px(14.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_1()
        .border_color(rgb(theme::text_muted()))
        .text_color(rgb(theme::text_muted()))
        .text_size(px(9.))
        .child("i")
        .tooltip(tooltip::text(tip))
}

/// A small outlined label in a group's header: what the group needs.
fn badge(text: &'static str, color: u32) -> Div {
    div()
        .px_1p5()
        .rounded_full()
        .border_1()
        .border_color(rgb(color))
        .text_color(rgb(color))
        .text_xs()
        .child(text)
}

/// A chevron and a label that show or hide the options under it.
fn expander(
    id: &'static str,
    label: &'static str,
    open: bool,
    hint: Option<&'static str>,
) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .when(tr::rtl(), |d| d.flex_row_reverse())
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .text_xs()
        .text_color(rgb(theme::accent()))
        .child(
            svg()
                .path(if open {
                    CHEVRON_DOWN_ICON
                } else if tr::rtl() {
                    CHEVRON_LEFT_ICON
                } else {
                    CHEVRON_RIGHT_ICON
                })
                .size(px(12.))
                .text_color(rgb(theme::accent())),
        )
        .child(label)
        .when_some(hint, |d, hint| {
            d.child(
                div()
                    .text_color(rgb(theme::text_muted()))
                    .child(format!("· {hint}")),
            )
        })
}

/// Text that acts when clicked.
fn link(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .text_xs()
        .font_weight(FontWeight::NORMAL)
        .text_color(rgb(theme::accent()))
        .cursor_pointer()
        .hover(|s| s.opacity(0.8))
        .child(label)
}

fn tab_button(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    selected: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_2()
        .text_sm()
        .cursor_pointer()
        .border_b_2()
        .map(|d| {
            if selected {
                d.border_color(rgb(theme::accent()))
                    .text_color(rgb(theme::text()))
            } else {
                d.border_color(gpui::transparent_black())
                    .text_color(rgb(theme::text_muted()))
                    .hover(|s| s.text_color(rgb(theme::text())))
            }
        })
        .child(label)
}

/// What can be done with the RWPI service.
#[derive(Clone, Copy)]
pub(crate) enum ServiceAction {
    Install,
    Uninstall,
    Start,
    Stop,
    /// Lets clients that are not elevated have other users' command lines,
    /// or not.
    CommandLines(bool),
}

fn write_background(background: Background) -> anyhow::Result<()> {
    if elevation::is_elevated() {
        return with_running_service(|s| s.set_background(background))?
            .ok_or_else(|| anyhow::anyhow!(tr::needs_the_rwpi_service_running()));
    }
    // The elevated helper only talks to a service Windows can identify.
    // Developers using a console service can run the UI elevated directly.
    match service_control::status()? {
        Status::Running { .. } => {}
        Status::NotInstalled => anyhow::bail!(tr::restart_as_administrator()),
        _ => anyhow::bail!(tr::needs_the_rwpi_service_running()),
    }
    let mut args = vec!["background".into()];
    args.extend(background.command_args());
    run_elevated_service(args)?;
    Ok(())
}

/// Runs a service command through UAC. A declined prompt returns false.
fn run_elevated_service(mut args: Vec<String>) -> anyhow::Result<bool> {
    let program = std::env::current_exe()?
        .parent()
        .map(|dir| dir.join(service_control::PROGRAM))
        .filter(|program| program.exists())
        .ok_or_else(|| anyhow::anyhow!(tr::service_missing(service_control::PROGRAM)))?;
    // So that this window can come back to the front when it ends.
    args.extend(["--return-focus".into(), std::process::id().to_string()]);
    match elevation::run_elevated(&program, args)? {
        None => Ok(false),
        Some(0) => Ok(true),
        Some(code) if code == u32::from(service_control::EXIT_OTHER_BUILD) => {
            anyhow::bail!(tr::service_incompatible(service_control::PROGRAM))
        }
        Some(code) => anyhow::bail!(tr::service_exit(code, service_control::PROGRAM)),
    }
}

impl ServiceAction {
    /// Does it, blocking; `Ok(None)` when the user declined the UAC prompt.
    pub(crate) fn run(self) -> anyhow::Result<Option<Label>> {
        let elevated = |args, done: Label| Ok(run_elevated_service(args)?.then_some(done));
        match self {
            ServiceAction::Install => elevated(
                vec!["install".into(), "--build".into(), protocol::BUILD.into()],
                tr::service_installed,
            ),
            ServiceAction::Uninstall => elevated(vec!["uninstall".into()], tr::service_removed),
            ServiceAction::Start => {
                service_control::start()?;
                Ok(Some(tr::the_service_is_running))
            }
            // Only administrators may stop the service: through UAC.
            ServiceAction::Stop => elevated(vec!["stop".into()], tr::the_service_is_stopped),
            // Only administrators may write the service's settings: through UAC.
            ServiceAction::CommandLines(on) => elevated(
                vec!["command-lines".into(), if on { "on" } else { "off" }.into()],
                if on {
                    tr::command_lines_all
                } else {
                    tr::command_lines_admin
                },
            ),
        }
    }
}

pub(crate) fn button(id: impl Into<gpui::ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_4()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .bg(rgb(theme::selected()))
        .hover(|s| s.bg(rgb(theme::track())))
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{
        MeterColor, OnBattery, Recheck, RefreshInterval, ThemeChoice, ToolbarButtons,
        ToolbarPosition, Traces,
    };
    use rwpi_data::model::attribution::Noticeable;

    #[test]
    fn language_search_matches_names_and_codes() {
        let matches = |query: &str| {
            tr::Language::choices()
                .filter(|language| language.matches(query))
                .map(tr::Language::key)
                .collect::<Vec<_>>()
        };
        assert_eq!(matches(" Deutsch "), ["de-DE"]);
        assert_eq!(matches("GERMAN"), ["de-DE"]);
        assert_eq!(matches("срп"), ["sr-Cyrl-RS"]);
        assert_eq!(matches("sr-latn"), ["sr-Latn-RS"]);
        assert_eq!(matches("中文"), ["zh-Hans-CN", "zh-Hant-TW"]);
        assert_eq!(matches("Chinese"), ["zh-Hans-CN", "zh-Hant-TW"]);
        assert_eq!(matches("Follow Windows"), ["system"]);
        assert!(matches("xyzzy").is_empty());
        assert_eq!(matches("").len(), tr::Language::choices().count());
    }

    /// Only settings shown in the dialog differ from their defaults.
    fn changed() -> Settings {
        Settings {
            uncertainty_marks: Some(Noticeable {
                fraction: 0.25,
                min_bytes: 4 << 20,
            }),
            refresh: RefreshInterval::Manual,
            history_window: crate::settings::HistoryWindow::Hour,
            on_battery: OnBattery::AsPluggedIn,
            recheck: Recheck::TenMinutes,
            shared_matching: SharedMatching::SizeOnly,
            content_breakdown: ContentBreakdown::Off,
            traces: Traces::WhileShown,
            system_update: UpdateSpeed::High,
            cpu_update: UpdateSpeed::Low,
            network_update: UpdateSpeed::High,
            disk_update: UpdateSpeed::Low,
            file_period: crate::settings::FilePeriod::Minute,
            file_group_by_path: Switch::Off,
            gpu_update: UpdateSpeed::Low,
            npu_update: UpdateSpeed::High,
            bluetooth_update: UpdateSpeed::Low,
            power_update: UpdateSpeed::High,
            toolbar_position: ToolbarPosition::Right,
            toolbar_buttons: ToolbarButtons::TextBelow,
            toolbar_usage: ToolbarUsage::Background,
            meter_color: MeterColor::Accent,
            figure_outline: FigureOutline::On,
            theme: ThemeChoice::Light,
            language: tr::Language::parse("en-US"),
            processes_tab: Switch::On,
            type_column: Switch::Off,
            user_column: Switch::Off,
            exited_ancestors: Switch::On,
            cache_misses: Switch::On,
            totals: Switch::Off,
            shading: Switch::Off,
            detail_share: None,
        }
    }

    #[test]
    fn every_setting_is_in_a_group_that_resets_it() {
        let mut s = changed();
        for group in Group::ALL {
            assert!(group.changed(&s), "{group:?}");
            group.reset(&mut s);
            assert!(!group.changed(&s), "{group:?}");
        }
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn a_reset_restores_only_its_own_group() {
        for group in Group::ALL {
            let mut s = changed();
            group.reset(&mut s);
            for other in Group::ALL.into_iter().filter(|&g| g != group) {
                assert!(other.changed(&s), "{group:?} reset {other:?}");
            }
        }
    }

    #[test]
    fn one_speed_for_all_views_only_when_the_shown_ones_agree() {
        let all = Present {
            gpu: true,
            npu: true,
            bluetooth: true,
            power: true,
        };
        let none = Present {
            gpu: false,
            npu: false,
            bluetooth: false,
            power: false,
        };
        let mut s = Settings::default();
        assert_eq!(common_speed(&s, all), Some(UpdateSpeed::Normal));
        s.npu_update = UpdateSpeed::High;
        assert_eq!(common_speed(&s, all), None);
        // A view the machine lacks is not shown, so it does not count.
        assert_eq!(common_speed(&s, none), Some(UpdateSpeed::Normal));
    }
}
