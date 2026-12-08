//! The Settings dialog: a modal panel over the window. Changes apply and are saved
//! immediately; Escape, a click outside or "Close" dismisses it.

use gpui::{
    div, prelude::*, px, rgb, rgba, Context, Div, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, Stateful, Window,
};
use rwpi_core::attribution::Noticeable;

use crate::{
    components::widgets::{heading, muted, segment, segmented},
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

/// Emitted when the dialog should close; `RootView` owns it.
pub struct Dismissed;

pub struct SettingsDialog {
    focus: FocusHandle,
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

    fn uncertainty_section(&self, cx: &mut Context<Self>) -> Div {
        let marks = cx.global::<Settings>().uncertainty_marks;
        let on = marks.is_some();
        // Thresholds stay visible, and editable, while marks are off.
        let thresholds = marks.unwrap_or_default();

        let toggle = |value: bool, label: &'static str| {
            segment(("marks", usize::from(value)), label, on == value).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.update(cx, |s| {
                        s.uncertainty_marks =
                            value.then_some(s.uncertainty_marks.unwrap_or_default());
                    })
                },
            ))
        };
        let percent = PERCENT_CHOICES
            .iter()
            .enumerate()
            .map(|(i, &(percent, label))| {
                let selected = (thresholds.fraction * 100. - percent).abs() < 1e-6;
                segment(("percent", i), label, selected).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.update(cx, |s| {
                            let mut t = s.uncertainty_marks.unwrap_or_default();
                            t.fraction = percent / 100.;
                            s.uncertainty_marks = Some(t);
                        })
                    },
                ))
            });
        let bytes = BYTES_CHOICES
            .iter()
            .enumerate()
            .map(|(i, &(bytes, label))| {
                segment(("bytes", i), label, thresholds.min_bytes == bytes).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.update(cx, |s| {
                            let mut t = s.uncertainty_marks.unwrap_or_default();
                            t.min_bytes = bytes;
                            s.uncertainty_marks = Some(t);
                        })
                    },
                ))
            });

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
            .child(row(
                "Mark with *",
                segmented([toggle(true, "On"), toggle(false, "Off")]),
            ))
            .child(row("When off by at least", segmented(percent)).when(!on, |d| d.opacity(0.5)))
            .child(row("and at least", segmented(bytes)).when(!on, |d| d.opacity(0.5)))
    }
}

impl SettingsDialog {
    fn refresh_section(&self, cx: &mut Context<Self>) -> Div {
        let settings = cx.global::<Settings>().clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Applications: refresh"))
            .child(muted(
                "A scan reads every process's memory pages, which costs CPU time and \
                 battery. Memory use changes slowly; the Refresh button scans on demand.",
            ))
            .child(row(
                "Refresh every",
                self.choices(cx, "refresh", settings.refresh, |s, v| s.refresh = v),
            ))
            .child(row(
                "On battery",
                self.choices(cx, "battery", settings.on_battery, |s, v| s.on_battery = v),
            ))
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
    }

    /// One segment per value of `C`, the current one selected.
    fn choices<C: Choice>(
        &self,
        cx: &mut Context<Self>,
        id: &'static str,
        current: C,
        set: fn(&mut Settings, C),
    ) -> Div {
        segmented(C::ALL.iter().enumerate().map(|(i, &value)| {
            segment((id, i), value.label(), value == current)
                .on_click(cx.listener(move |this, _, _, cx| this.update(cx, |s| set(s, value))))
        }))
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let defaults = Noticeable::default();
        let dialog = div()
            .id("settings-dialog")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.emit(Dismissed);
                }
            }))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(Dismissed)))
            .w(px(520.))
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .rounded_lg()
            .bg(rgb(theme::PANEL))
            .border_1()
            .border_color(rgb(theme::BORDER))
            .shadow_lg()
            .child(div().text_lg().child("Settings"))
            .child(self.refresh_section(cx))
            .child(self.uncertainty_section(cx))
            .child(muted(format!(
                "Defaults: refresh every 15 s, manual only on battery, never recheck, \
                 size and contents, content breakdown on; marks on, {}% and {} MiB. Saved \
                 in %APPDATA%\\RWPI\\settings.txt.",
                defaults.fraction * 100.,
                defaults.min_bytes / MIB
            )))
            .child(
                div().flex().justify_end().child(
                    button("settings-close", "Close")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Dismissed))),
                ),
            );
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

fn row(label: &'static str, control: Div) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(div().w(px(150.)).text_sm().child(label))
        .child(control)
}

fn button(id: &'static str, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .px_4()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .bg(rgb(theme::SELECTED))
        .hover(|s| s.bg(rgb(theme::TRACK)))
        .child(label)
}
