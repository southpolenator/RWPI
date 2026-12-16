//! The Settings dialog: a modal panel over the window with one tab per group of
//! options. Changes apply and are saved immediately; Escape, a click outside or
//! "Close" dismisses it. The dialog shrinks with the window and its tab's content
//! scrolls, so every option stays reachable.

use gpui::{
    div, prelude::*, px, rgb, rgba, AnyElement, Context, Div, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, Stateful, Window,
};
use rwpi_data::collectors::elevation;
use rwpi_data::collectors::service_control::{self, Status};
use rwpi_data::model::attribution::Noticeable;
use rwpi_data::service::client::Refused;
use rwpi_data::service::history::{Background, BackgroundSpeed};
use rwpi_data::service::protocol;
use rwpi_data::service::source::{with_running_service, Origin};

use crate::{
    components::{
        choice,
        scrollbar::{scroll_y, ScrollState},
        widgets::{heading, muted},
    },
    provider::{DataProvider, Present, ServiceCheck},
    settings::{Choice, Settings},
    theme,
};

const MIB: u64 = 1 << 20;
/// Choices for the smallest uncertain part worth a mark, as a share of the value.
const PERCENT_CHOICES: [(f64, &str); 4] = [(1., "1%"), (5., "5%"), (10., "10%"), (25., "25%")];
/// Choices for the smallest uncertain part worth a mark, in bytes.
const BYTES_CHOICES: [(u64, &str); 4] = [
    (0, "any"),
    (MIB, "1 MiB"),
    (4 * MIB, "4 MiB"),
    (16 * MIB, "16 MiB"),
];
/// Backdrop dimming the window behind the dialog.
const BACKDROP: u32 = 0x0000_0099;
/// Size of the dialog when the window has room for it. Fixed, so switching tabs
/// does not resize it.
const WIDTH: f32 = 560.;
const HEIGHT: f32 = 480.;
/// Least space kept between the dialog and the window edges.
const MARGIN: f32 = 16.;

/// A group of options, shown as one tab.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Refresh,
    Scanning,
    Display,
    Service,
}

impl Tab {
    const ALL: [Tab; 4] = [Tab::Refresh, Tab::Scanning, Tab::Display, Tab::Service];

    fn label(self) -> &'static str {
        match self {
            Tab::Refresh => "Refresh",
            Tab::Scanning => "Scanning",
            Tab::Display => "Display",
            Tab::Service => "Service",
        }
    }
}

/// Emitted when the dialog should close; `RootView` owns it.
pub struct Dismissed;

pub struct SettingsDialog {
    focus: FocusHandle,
    tab: Tab,
    /// The RWPI service's state, read when the Service tab is shown and after
    /// each action.
    service: Option<Status>,
    /// How often the running service samples the charts in the background;
    /// `None` until read (or without a running service).
    background: Option<Background>,
    /// The running service refused this user: it serves administrators only.
    refused: bool,
    /// The service hands other users' command lines to clients that are not
    /// elevated (`service_control::COMMAND_LINES_UNELEVATED`).
    command_lines_unelevated: bool,
    /// A service action is running (its label).
    busy: Option<&'static str>,
    /// How the last service action ended.
    outcome: Option<String>,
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
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            tab: Tab::Refresh,
            service: None,
            background: None,
            refused: false,
            command_lines_unelevated: false,
            busy: None,
            outcome: None,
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
            if tab == Tab::Service {
                self.read_service();
                self.read_background(cx);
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
            .flex_none()
            .items_end()
            .gap_3()
            .px_5()
            .pt_2()
            .border_b_1()
            .border_color(rgb(theme::border()))
            .child(div().pb_1p5().text_lg().child("Settings"))
            .children(Tab::ALL.iter().enumerate().map(|(i, &tab)| {
                tab_button(("settings-tab", i), tab.label(), tab == self.tab)
                    .on_click(cx.listener(move |this, _, _, cx| this.show(tab, cx)))
            }))
    }

    /// The shown tab's options, followed by their defaults.
    fn content(&self, cx: &mut Context<Self>) -> Div {
        let (section, defaults) = match self.tab {
            Tab::Refresh => (
                self.refresh_section(cx),
                "Defaults: System, CPU, Network, Disk, GPU, NPU, Bluetooth and Power normal (1 s); \
                 Applications every 15 s, manual only on battery."
                    .to_owned(),
            ),
            Tab::Scanning => (
                self.scanning_section(cx),
                "Defaults: never recheck, size and contents, content breakdown on, network \
                 and disk I/O counted always."
                    .to_owned(),
            ),
            Tab::Service => (
                self.service_section(cx),
                "Defaults: background refresh normal (5 s), low (15 s) on battery; other users' \
                 command lines for administrator RWPI only. Installing \
                 and removing the service ask for administrator rights once. The service \
                 program is copied to Program Files and starts with Windows."
                    .to_owned(),
            ),
            Tab::Display => {
                let marks = Noticeable::default();
                (
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(self.theme_section(cx))
                        .child(self.toolbar_section(cx))
                        .child(self.summary_section(cx))
                        .child(self.uncertainty_section(cx)),
                    format!(
                        "Defaults: theme as system; toolbar at the top, icon + short text, usage \
                         on the next line, meters by usage, no outline; Summary without totals, \
                         shaded; marks on, {}% and {} MiB.",
                        marks.fraction * 100.,
                        marks.min_bytes / MIB
                    ),
                )
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_4()
            .px_5()
            .py_4()
            .child(section)
            .child(muted(defaults))
    }

    /// Asks the running service, off the UI thread, for its background speeds.
    fn read_background(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async { with_running_service(|s| s.background()) })
                .await;
            let _ = this.update(cx, |this, cx| {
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

    /// Sets the service's background speeds, off the UI thread.
    fn set_background(&mut self, background: Background, cx: &mut Context<Self>) {
        self.background = Some(background);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let set = cx
                .background_spawn(
                    async move { with_running_service(|s| s.set_background(background)) },
                )
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Err(e) = set {
                    this.outcome = Some(format!("Background refresh: {e:#}"));
                }
                this.read_background(cx);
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

    /// The RWPI service: its state, where the data comes from, and what can be
    /// done with it.
    fn service_section(&self, cx: &mut Context<Self>) -> Div {
        let origin = DataProvider::global(cx).apps.read(cx).origin();
        let state = match self.service {
            None => "Unknown".to_string(),
            Some(Status::NotInstalled) => "Not installed".to_string(),
            Some(Status::Stopped) => "Installed, stopped".to_string(),
            Some(Status::Changing) => "Starting or stopping".to_string(),
            Some(Status::Running { pid }) => format!("Running (process {pid})"),
        };
        let used = match origin {
            Origin::Service { elevated: true, .. } => {
                "The service, with administrator rights".to_string()
            }
            Origin::Service { .. } => "The service, without administrator rights".to_string(),
            Origin::Local { elevated: true } => "This app (running as administrator)".to_string(),
            Origin::Local { elevated: false } => {
                "This app, without administrator rights: per-application data is limited"
                    .to_string()
            }
        };
        let mut actions: Vec<(&'static str, ServiceAction)> = Vec::new();
        match self.service {
            Some(Status::NotInstalled) => actions.push(("Install", ServiceAction::Install)),
            Some(Status::Stopped) => {
                actions.push(("Start", ServiceAction::Start));
                actions.push(("Update", ServiceAction::Install));
                actions.push(("Remove", ServiceAction::Uninstall));
            }
            Some(Status::Running { .. }) => {
                actions.push(("Stop", ServiceAction::Stop));
                actions.push(("Update", ServiceAction::Install));
                actions.push(("Remove", ServiceAction::Uninstall));
            }
            Some(Status::Changing) | None => {}
        }
        let installed = matches!(
            self.service,
            Some(Status::Stopped | Status::Running { .. } | Status::Changing)
        );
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
        let controls = match self.busy {
            Some(label) => div().text_sm().child(format!("{label}…")),
            None => {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(actions.into_iter().enumerate().map(|(i, (label, action))| {
                        button(("service-action", i), label).on_click(cx.listener(
                            move |this, _, _, cx| this.run_service_action(action, label, cx),
                        ))
                    }))
            }
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("RWPI service"))
            .child(muted(
                "Collects what needs administrator rights (memory of every process, network and \
                 disk use per process, short-lived processes), so this app runs without them.",
            ))
            .child(row("State", div().text_sm().child(state)))
            .child(row("Data from", div().text_sm().child(used)))
            .when(mismatch, |d| {
                d.child(muted(
                    "The service runs but this app does not use it: it may be from another \
                     build of RWPI. Update it.",
                ))
            })
            .when(self.refused, |d| {
                d.child(muted(
                    "The service serves administrators only, and this user is not one: this app \
                     collects its data itself.",
                ))
            })
            .when(other_build, |d| {
                d.child(muted(
                    "The service is from another build of RWPI: this app uses it, but without \
                     this build's changes. Update it.",
                ))
            })
            .child(row("Service", controls))
            .when_some(self.background, |d, background| {
                let mut speeds =
                    |id: &'static str,
                     current: BackgroundSpeed,
                     with: fn(Background, BackgroundSpeed) -> Background| {
                        choice::buttons(
                            id,
                            BackgroundSpeed::ALL
                                .into_iter()
                                .map(|speed| (speed, background_label(speed))),
                            current,
                            cx,
                            move |this: &mut Self, speed, cx| {
                                this.set_background(with(background, speed), cx)
                            },
                        )
                    };
                d.child(heading("Background refresh"))
                    .child(row(
                        "Plugged in",
                        speeds("background-plugged", background.plugged, |b, speed| {
                            Background {
                                plugged: speed,
                                ..b
                            }
                        }),
                    ))
                    .child(row(
                        "On battery",
                        speeds("background-battery", background.battery, |b, speed| {
                            Background {
                                battery: speed,
                                ..b
                            }
                        }),
                    ))
                    .child(muted(
                        "How often the service samples the charts, from Windows' start, \
                         whether RWPI is open or not; it keeps the last hour, which RWPI shows \
                         when it starts. A reading of every chart costs the service about \
                         4 ms of CPU. Off on both forgets the history.",
                    ))
            })
            .when(installed && self.busy.is_none(), |d| {
                d.child(heading("Command lines"))
                    .child(row(
                        "Other users'",
                        choice::buttons(
                            "command-lines",
                            [(false, "Administrator RWPI only"), (true, "Any RWPI")],
                            self.command_lines_unelevated,
                            cx,
                            |this: &mut Self, on, cx| {
                                if on != this.command_lines_unelevated {
                                    this.run_service_action(
                                        ServiceAction::CommandLines(on),
                                        "Command lines",
                                        cx,
                                    );
                                }
                            },
                        ),
                    ))
                    .child(muted(
                        "Command lines can hold passwords and tokens. The service gives other \
                         users' processes' command lines only to RWPI running as administrator, \
                         unless allowed for any RWPI here; any program you run could then read \
                         them through the service. Changing it asks for administrator rights. \
                         Your own processes' command lines are always read.",
                    ))
            })
            .when_some(self.outcome.clone(), |d, outcome| d.child(muted(outcome)))
    }

    /// Runs `action` off the UI thread (installing waits for the UAC prompt),
    /// then reads the service's state again and has the data use it.
    fn run_service_action(
        &mut self,
        action: ServiceAction,
        label: &'static str,
        cx: &mut Context<Self>,
    ) {
        self.busy = Some(match action {
            ServiceAction::Install => "Installing",
            ServiceAction::Uninstall => "Removing",
            ServiceAction::Start => "Starting",
            ServiceAction::Stop => "Stopping",
            ServiceAction::CommandLines(_) => "Changing",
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
                    Ok(Some(done)) => done.to_string(),
                    Ok(None) => format!("{label}: cancelled."),
                    Err(e) => format!("{label} failed: {e:#}"),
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

    fn refresh_section(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        let present = Present::of(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("System: update speed"))
            .child(row(
                "Update every",
                self.choices(cx, "system-update", settings.system_update, |s, v| {
                    s.system_update = v
                }),
            ))
            .child(muted(
                "Memory counters are cheap to read; the view samples only while it is \
                 shown. One pixel of its chart is half a second, the fastest speed.",
            ))
            .child(heading("CPU: update speed"))
            .child(row(
                "Update every",
                self.choices(cx, "cpu-update", settings.cpu_update, |s, v| {
                    s.cpu_update = v
                }),
            ))
            .child(muted(
                "Processor counters are cheap to read. The charts are sampled even \
                 while the view is hidden (about 0.2 ms each time), so they show the \
                 app's whole history; speeds and process counts only while it is shown.",
            ))
            .child(heading("Network: update speed"))
            .child(row(
                "Update every",
                self.choices(cx, "network-update", settings.network_update, |s, v| {
                    s.network_update = v
                }),
            ))
            .child(muted(
                "Adapter counters are cheap to read. The charts are sampled even while \
                 the view is hidden (well under a millisecond each time), so they show \
                 the app's whole history; IP configuration is read again only when \
                 Windows reports a change.",
            ))
            .child(heading("Disk: update speed"))
            .child(row(
                "Update every",
                self.choices(cx, "disk-update", settings.disk_update, |s, v| {
                    s.disk_update = v
                }),
            ))
            .child(muted(
                "Disk counters are cheap to read (about 0.2 ms each time) and are \
                 sampled even while the view is hidden, so the charts show the app's \
                 whole history; disk models and volumes are read once, free space with \
                 every update while the view is shown.",
            ))
            .when(present.gpu, |d| {
                d.child(heading("GPU: update speed"))
                    .child(row(
                        "Update every",
                        self.choices(cx, "gpu-update", settings.gpu_update, |s, v| {
                            s.gpu_update = v
                        }),
                    ))
                    .child(muted(
                        "GPU statistics are cheap to read (microseconds per engine) and \
                         are sampled even while the view is hidden, so the charts show \
                         the app's whole history.",
                    ))
            })
            .when(present.npu, |d| {
                d.child(heading("NPU: update speed"))
                    .child(row(
                        "Update every",
                        self.choices(cx, "npu-update", settings.npu_update, |s, v| {
                            s.npu_update = v
                        }),
                    ))
                    .child(muted(
                        "NPU statistics are cheap to read (microseconds each time) and are \
                         sampled even while the view is hidden, so the charts show the \
                         app's whole history.",
                    ))
            })
            .when(present.bluetooth, |d| {
                d.child(heading("Bluetooth: update speed"))
                    .child(row(
                        "Update every",
                        self.choices(cx, "bluetooth-update", settings.bluetooth_update, |s, v| {
                            s.bluetooth_update = v
                        }),
                    ))
                    .child(muted(
                        "Bluetooth counters and which devices are connected are cheap to \
                         read (about a millisecond each time) and are sampled even while the \
                         view is hidden, so the charts show the app's whole history.",
                    ))
            })
            .when(present.power, |d| {
                d.child(heading("Power: update speed"))
                    .child(row(
                        "Update every",
                        self.choices(cx, "power-update", settings.power_update, |s, v| {
                            s.power_update = v
                        }),
                    ))
                    .child(muted(
                        "Energy counters, the battery's state and thermal zones are cheap \
                         to read (well under a millisecond each time) and are sampled even \
                         while the view is hidden, so the charts show the app's whole \
                         history.",
                    ))
            })
            .child(heading("Applications: refresh"))
            .child(muted(
                "One refresh for the Applications views: the memory scan and the CPU \
                 sample, each only when the shown page needs it. A memory scan reads \
                 every process's memory pages, which costs CPU time and battery; CPU \
                 is the average since the previous refresh. The Refresh button \
                 refreshes on demand.",
            ))
            .child(row(
                "Refresh every",
                self.choices(cx, "refresh", settings.refresh, |s, v| s.refresh = v),
            ))
            .child(row(
                "On battery",
                self.choices(cx, "battery", settings.on_battery, |s, v| s.on_battery = v),
            ))
    }

    fn scanning_section(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Applications: scan detail"))
            .child(row(
                "Recheck all",
                self.choices(cx, "recheck", settings.recheck, |s, v| s.recheck = v),
            ))
            .child(muted(
                "Scans reuse what they found for processes that have not changed. \
                 \"Recheck all\" also reads those again; only a file renamed while a \
                 completely idle process maps it (as updaters do with DLLs) needs it.",
            ))
            .child(row(
                "Match shared memory",
                self.choices(cx, "matching", settings.shared_matching, |s, v| {
                    s.shared_matching = v
                }),
            ))
            .child(row(
                "Content breakdown",
                self.choices(cx, "breakdown", settings.content_breakdown, |s, v| {
                    s.content_breakdown = v
                }),
            ))
            .child(muted(
                "Faster options leave private, total and \"freed if closed\" figures \
                 exact. \"Size only\" matches shared memory without a file by view size \
                 and position, without reading it: more sharers are estimates (*), and \
                 unrelated memory of one size can count as shared. Without the content \
                 breakdown, private memory is not split into code, data and heap.",
            ))
            .child(heading(
                "Applications: network and disk I/O (administrator)",
            ))
            .child(row(
                "Count",
                self.choices(cx, "traces", settings.traces, |s, v| s.traces = v),
            ))
            .child(muted(
                "Network traffic and physical disk I/O per application come from \
                 kernel event traces, which only administrators can start. Windows \
                 keeps no running total of either, so \"Since clear\" includes only what \
                 the traces counted: always, or only while an Applications page shows \
                 them. Their cost grows with activity; see PROJECT.md for measurements.",
            ))
    }

    fn theme_section(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.global::<Settings>().theme;
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Theme"))
            .child(row(
                "Colors",
                self.choices(cx, "theme", theme, |s, v| s.theme = v),
            ))
            .child(muted(
                "\"As system\" follows Windows' app mode (Settings › Personalization › \
                 Colors) and switches with it.",
            ))
    }

    fn summary_section(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Applications › Summary"))
            .child(row(
                "Totals row",
                self.choices(cx, "summary-totals", settings.totals, |s, v| s.totals = v),
            ))
            .child(row(
                "Shading",
                self.choices(cx, "summary-shading", settings.shading, |s, v| {
                    s.shading = v
                }),
            ))
            .child(muted(
                "The totals row adds up what the listed applications use, at the top of \
                 the table. Shading colours each figure by its share of the column's \
                 largest, so heavy users stand out.",
            ))
    }

    fn toolbar_section(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Toolbar"))
            .child(row(
                "Position",
                self.choices(cx, "toolbar-position", settings.toolbar_position, |s, v| {
                    s.toolbar_position = v
                }),
            ))
            .child(row(
                "Buttons",
                self.choices(cx, "toolbar-buttons", settings.toolbar_buttons, |s, v| {
                    s.toolbar_buttons = v
                }),
            ))
            .child(row(
                "Usage",
                self.choices(cx, "toolbar-usage", settings.toolbar_usage, |s, v| {
                    s.toolbar_usage = v
                }),
            ))
            .child(row(
                "Meter color",
                self.choices(cx, "toolbar-meter-color", settings.meter_color, |s, v| {
                    s.meter_color = v
                }),
            ))
            .child(row(
                "Figure outline",
                self.choices(
                    cx,
                    "toolbar-figure-outline",
                    settings.figure_outline,
                    |s, v| s.figure_outline = v,
                ),
            ))
            .child(muted(
                "Usage is the live figure on the CPU, RAM, Network, Disk, GPU, NPU, \
                 Bluetooth and Power tabs. \"Background\" shows it only as a meter filling \
                 the tab, with the figure in the tab's tooltip. \"By usage\" colours a meter from \
                 green when idle through yellow and orange to red when full; the outline sets \
                 the figure apart from any meter colour. Short text and icons alone leave the \
                 full name in the tooltip.",
            ))
    }

    fn uncertainty_section(&self, cx: &mut Context<Self>) -> Div {
        let marks = cx.global::<Settings>().uncertainty_marks;
        let on = marks.is_some();
        // Thresholds stay visible, and editable, while marks are off.
        let thresholds = marks.unwrap_or_default();

        let marks_on = choice::buttons(
            "marks",
            [(true, "On"), (false, "Off")],
            on,
            cx,
            |this: &mut Self, value, cx| {
                this.update(cx, |s| {
                    s.uncertainty_marks = value.then_some(s.uncertainty_marks.unwrap_or_default());
                })
            },
        );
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
            BYTES_CHOICES.iter().map(|&(bytes, label)| (bytes, label)),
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

        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Applications: uncertain values"))
            .child(muted(
                "Windows does not say which processes share memory without a file, so \
                 its sharers are inferred. Values that could be off because of that can \
                 be marked with *. Almost every application has a little such memory, \
                 so only values it could change noticeably are marked.",
            ))
            .child(row("Mark with *", marks_on))
            .child(row("When off by at least", percent).when(!on, |d| d.opacity(0.5)))
            .child(row("and at least", bytes).when(!on, |d| d.opacity(0.5)))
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
                    .child(muted("Saved in %APPDATA%\\RWPI\\settings.txt.")),
            )
            .child(
                button("settings-close", "Close")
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

/// A label and its control; the control moves under the label when the dialog
/// is too narrow for both.
/// A background speed as the Service tab offers it.
fn background_label(speed: BackgroundSpeed) -> &'static str {
    match speed {
        BackgroundSpeed::High => "High (1 s)",
        BackgroundSpeed::Normal => "Normal (5 s)",
        BackgroundSpeed::Low => "Low (15 s)",
        BackgroundSpeed::Off => "Off",
    }
}

fn row(label: &'static str, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .gap_y_1()
        .child(div().w(px(150.)).text_sm().child(label))
        .child(control)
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

impl ServiceAction {
    /// Does it, blocking; `Ok(None)` when the user declined the UAC prompt.
    pub(crate) fn run(self) -> anyhow::Result<Option<&'static str>> {
        let elevated =
            |mut args: Vec<String>, done: &'static str| -> anyhow::Result<Option<&'static str>> {
                let program = std::env::current_exe()?
                    .parent()
                    .map(|dir| dir.join(service_control::PROGRAM))
                    .filter(|program| program.exists())
                    .ok_or_else(|| {
                        anyhow::anyhow!("{} is not next to this program", service_control::PROGRAM)
                    })?;
                // So that this window can come back to the front when it ends.
                args.extend(["--return-focus".into(), std::process::id().to_string()]);
                match elevation::run_elevated(&program, args)? {
                    None => Ok(None),
                    Some(0) => Ok(Some(done)),
                    Some(code) if code == u32::from(service_control::EXIT_OTHER_BUILD) => {
                        anyhow::bail!(
                            "{} next to this program is another build of RWPI; build both \
                             (cargo build --release -p rwpi-app -p rwpi-service)",
                            service_control::PROGRAM
                        )
                    }
                    Some(code) => anyhow::bail!(
                        "{} ended with exit code {code}; run it from an administrator terminal \
                     to see why",
                        service_control::PROGRAM
                    ),
                }
            };
        match self {
            ServiceAction::Install => elevated(
                vec!["install".into(), "--build".into(), protocol::BUILD.into()],
                "The service is installed and running.",
            ),
            ServiceAction::Uninstall => {
                elevated(vec!["uninstall".into()], "The service is removed.")
            }
            ServiceAction::Start => {
                service_control::start()?;
                Ok(Some("The service is running."))
            }
            // Only administrators may stop the service: through UAC.
            ServiceAction::Stop => elevated(vec!["stop".into()], "The service is stopped."),
            // Only administrators may write the service's settings: through UAC.
            ServiceAction::CommandLines(on) => elevated(
                vec!["command-lines".into(), if on { "on" } else { "off" }.into()],
                if on {
                    "Command lines go to RWPI without administrator rights too."
                } else {
                    "Command lines go to RWPI running as administrator only."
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
