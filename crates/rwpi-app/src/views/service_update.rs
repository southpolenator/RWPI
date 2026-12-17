//! Asks, at startup, whether to update the installed RWPI service when it is
//! another build of RWPI: of another protocol version, which this app cannot
//! use, or built from other code (`OtherBuild`): one click, then the UAC prompt. A modal panel like the Settings dialog;
//! "Not now", Escape or a click outside dismisses it.

use crate::i18n as tr;
use gpui::{
    div, prelude::*, px, rgb, rgba, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    MouseButton, SharedString, Window,
};

use super::settings::{button, Dismissed, ServiceAction};
use crate::{
    components::widgets::{heading, muted},
    provider::{DataProvider, OtherBuild, ServiceCheck},
    theme,
};

/// Backdrop dimming the window behind the panel, as the Settings dialog's.
const BACKDROP: u32 = 0x0000_0099;
const WIDTH: f32 = 440.;

pub struct ServiceUpdatePrompt {
    focus: FocusHandle,
    /// The update is running (waiting for the UAC prompt or installing).
    busy: bool,
    /// How the last attempt ended, when it did not succeed.
    outcome: Option<SharedString>,
}

impl EventEmitter<Dismissed> for ServiceUpdatePrompt {}

impl Focusable for ServiceUpdatePrompt {
    fn focus_handle(&self, _cx: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ServiceUpdatePrompt {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            busy: false,
            outcome: None,
        }
    }

    /// Updates the service off the UI thread; closes when it is done and has the
    /// data use the service.
    fn update(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.outcome = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async { ServiceAction::Install.run() })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Some(_)) => {
                        DataProvider::reconnect_service(cx);
                        ServiceCheck::updated(cx);
                        cx.emit(Dismissed);
                    }
                    Ok(None) => this.outcome = Some(tr::cancelled().into()),
                    Err(e) => this.outcome = Some(tr::update_failed(&e).into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        // Leaving while the update runs would hide how it ended.
        if !self.busy {
            cx.emit(Dismissed);
        }
    }
}

impl Render for ServiceUpdatePrompt {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let explanation = match DataProvider::global(cx).service.read(cx).other_build {
            Some(OtherBuild::Code) => tr::service_build_mismatch(),
            _ => tr::service_version_mismatch(),
        };
        let width = WIDTH
            .min(f32::from(window.viewport_size().width) - 32.)
            .max(0.);
        let buttons = if self.busy {
            div().text_sm().child(tr::updating())
        } else {
            div()
                .flex()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .gap_2()
                .child(
                    button("service-update", tr::update())
                        .bg(rgb(theme::accent()))
                        .hover(|s| s.bg(rgb(theme::accent())).opacity(0.85))
                        .on_click(cx.listener(|this, _, _, cx| this.update(cx))),
                )
                .child(
                    button("service-update-later", tr::not_now())
                        .on_click(cx.listener(|this, _, _, cx| this.dismiss(cx))),
                )
        };
        let panel = div()
            .id("service-update")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => this.dismiss(cx),
                    // Update is the default.
                    "enter" if !this.busy => this.update(cx),
                    _ => {}
                }
            }))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.dismiss(cx)))
            .w(px(width))
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .rounded_lg()
            .bg(rgb(theme::panel()))
            .border_1()
            .border_color(rgb(theme::border()))
            .shadow_lg()
            .child(heading(tr::service_update_title()))
            .child(
                div()
                    .text_sm()
                    .when(tr::rtl(), |d| d.text_right())
                    .child(explanation),
            )
            .children(self.outcome.clone().map(muted))
            .child(
                div()
                    .flex()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .justify_end()
                    .child(buttons),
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
            .child(panel)
    }
}
