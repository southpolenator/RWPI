//! The last inspection stays attached to its process instance across refreshes.
use std::collections::BTreeMap;
use std::sync::mpsc::Sender;

use gpui::{div, prelude::*, px, rgb, Context, Div};
use gpui_component::{button::Button, Sizable as _};
use rwpi_data::model::{
    app_cpu::{format_rate, format_share, thread_state},
    cpu::format_count,
    inspection::{Activity, Profile, Report},
    memory::format_bytes,
    process_map::ProcessId,
};
use rwpi_data::provider::inspection::{start, Update};

use super::ApplicationsView;
use crate::{
    components::{
        choice,
        widgets::{heading, kv, muted},
    },
    i18n as tr, theme,
};

#[derive(Default)]
pub(super) struct Inspector {
    id: Option<ProcessId>,
    seconds: Option<u64>,
    stop: Option<Sender<()>>,
    elapsed: u64,
    result: Option<anyhow::Result<Box<Report>>>,
    expanded: Option<Activity>,
}

impl Inspector {
    fn begin(&mut self, id: ProcessId, cx: &mut Context<ApplicationsView>) {
        if self.stop.is_some() {
            return;
        }
        self.id = Some(id);
        self.elapsed = 0;
        self.result = None;
        self.expanded = None;
        let host = crate::provider::DataProvider::global(cx).host.clone();
        let (stop, updates) = match start(host, id, self.seconds.unwrap_or(15)) {
            Ok(pair) => pair,
            Err(error) => {
                self.result = Some(Err(error));
                cx.notify();
                return;
            }
        };
        self.stop = Some(stop);
        cx.notify();
        cx.spawn(async move |this, cx| loop {
            let update = updates.recv().await.and_then(|mut batch| batch.pop());
            let done = !matches!(update, Some(Update::Progress(_)));
            let updated = this.update(cx, |view, cx| {
                let state = &mut view.inspection;
                match update {
                    Some(Update::Progress(seconds)) => state.elapsed = seconds,
                    Some(Update::Finished(result)) => state.result = Some(result),
                    None => state.result = Some(Err(anyhow::anyhow!("CPU worker stopped"))),
                }
                if done {
                    state.stop = None;
                }
                cx.notify();
            });
            if done || updated.is_err() {
                break;
            }
        })
        .detach();
    }

    pub(super) fn panel(
        &self,
        id: ProcessId,
        exited: bool,
        cx: &mut Context<ApplicationsView>,
    ) -> Option<Div> {
        let selected = self.id == Some(id);
        if exited && !selected {
            return None;
        }
        let seconds = self.seconds.unwrap_or(15);
        let mut panel = div().flex().flex_col().gap_2().flex_none();
        let controls = div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap_2()
            .when(tr::rtl(), |d| d.flex_row_reverse());
        if let Some(stop) = self.stop.clone() {
            let pid = self.id?.pid;
            return Some(
                panel.child(
                    controls
                        .child(
                            Button::new("stop-inspection")
                                .small()
                                .outline()
                                .label(tr::stop())
                                .on_click(cx.listener(move |_, _, _, _| {
                                    let _ = stop.send(());
                                })),
                        )
                        .child(muted(format!(
                            "{} · PID {pid} · {} / {seconds} s",
                            tr::inspect_kernel(),
                            self.elapsed
                        ))),
                ),
            );
        }
        if !exited {
            panel = panel.child(
                controls
                    .child(
                        Button::new("inspect-kernel")
                            .small()
                            .outline()
                            .label(tr::inspect_kernel())
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.inspection.begin(id, cx)),
                            ),
                    )
                    .child(choice::buttons(
                        "inspect-length",
                        [(15, "15 s"), (30, "30 s"), (60, "60 s")],
                        seconds,
                        cx,
                        |view, length, cx| {
                            view.inspection.seconds = Some(length);
                            cx.notify();
                        },
                    )),
            );
        }
        if selected {
            match self.result.as_ref() {
                Some(Ok(report)) => panel = panel.child(self.report(report, cx)),
                Some(Err(e)) => {
                    panel = panel.child(muted(tr::action_failed(tr::inspect_kernel(), e)))
                }
                None => {}
            }
        }
        Some(panel)
    }

    fn report(&self, r: &Report, cx: &mut Context<ApplicationsView>) -> Div {
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .border_l_2()
            .border_color(rgb(theme::accent()))
            .pl_2();
        if r.exited {
            body = body.child(muted(tr::exited()))
        }
        if r.seconds == 0. {
            return body;
        }
        let rate = |count: u64| format_rate(count as f64 / r.seconds);
        let cpu = |ticks: u64| format!("{:.2} ms/s", ticks as f64 / 10000. / r.seconds);
        body = body
            .child(heading(format!("{} · {:.1} s", tr::cpu_time(), r.seconds)))
            .child(kv(tr::kernel(), cpu(r.kernel)))
            .child(kv(tr::user_mode(), cpu(r.user)))
            .child(kv(tr::context_switches_s(), rate(r.switches)))
            .child(kv(
                tr::page_faults_s(),
                tr::hard(rate(r.faults.into()), rate(r.hard_faults.into())),
            ));
        if let Some(profile) = &r.profile {
            body = body.child(self.stacks(profile, cx));
        } else if !r.exited {
            body = body.child(muted(tr::profile_access()));
        }
        body = body
            .child(heading(tr::i_o_operations_s()))
            .child(muted(tr::io_breakdown(
                rate(r.reads),
                rate(r.writes),
                rate(r.other),
            )));
        for (label, ops, bytes) in [
            (tr::read(), r.reads, r.read_bytes),
            (tr::write(), r.writes, r.write_bytes),
        ] {
            if let Some(mean) = bytes.checked_div(ops) {
                body = body
                    .child(kv(
                        label,
                        format!("{}/s", format_bytes((bytes as f64 / r.seconds) as u64)),
                    ))
                    .child(muted(format!(
                        "{} · {} × {}",
                        tr::average(),
                        format_count(ops),
                        format_bytes(mean)
                    )));
            }
        }
        if small_io(r) {
            body = body.child(muted(tr::check_batch()));
        }
        if !r.threads.is_empty() {
            body = body.child(heading(format!(
                "{} · {}",
                tr::busiest_threads(),
                tr::kernel()
            )));
            for &(tid, ticks) in &r.threads {
                body = body.child(kv("TID", format!("{tid} · {}", cpu(ticks))));
            }
        }
        body
    }

    fn stacks(&self, p: &Profile, cx: &mut Context<ApplicationsView>) -> Div {
        let total = p.omitted + p.stacks.iter().map(|(_, n)| n).sum::<u64>();
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .pt_1()
            .child(heading(format!(
                "{} · {}",
                tr::kernel_samples(),
                format_count(total)
            )));
        if p.incomplete {
            body = body.child(muted(tr::partial_profile()));
        }
        let mut groups = BTreeMap::new();
        for (path, n) in &p.stacks {
            let entry = groups
                .entry(Activity::classify(path))
                .or_insert((0u64, Vec::new()));
            entry.0 += n;
            entry.1.push((path, n));
        }
        let mut groups: Vec<_> = groups.into_iter().collect();
        groups.sort_by_key(|(_, (n, _))| std::cmp::Reverse(*n));
        for (kind, (count, paths)) in groups {
            let open = self.expanded == Some(kind);
            let share = count as f64 / total as f64;
            let row = div()
                .id(("profile-category", kind as usize))
                .cursor_pointer()
                .text_color(rgb(theme::accent()))
                .hover(|s| s.underline())
                .child(kv(
                    label(kind),
                    format!(
                        "{} · {} {}",
                        format_count(count),
                        format_share(share),
                        if open { "▾" } else { "▸" }
                    ),
                ))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.inspection.expanded = (!open).then_some(kind);
                    cx.notify();
                }));
            body = body.child(row).child(
                div()
                    .h(px(3.))
                    .w(gpui::relative(share as f32))
                    .bg(rgb(theme::SERIES[1])),
            );
            if open {
                for (path, n) in paths {
                    let frames = path
                        .iter()
                        .rev()
                        .map(String::as_str)
                        .collect::<Vec<_>>()
                        .join(" → ");
                    body = body.child(muted(format!("{n} × {frames}")));
                }
            }
            if count >= 5 && share >= 0.1 {
                let hint = match kind {
                    Activity::Graphics => Some(tr::check_gpu()),
                    Activity::Sync => Some(tr::check_sync()),
                    Activity::Memory => Some(tr::check_memory()),
                    _ => None,
                };
                if let Some(text) = hint {
                    body = body.child(muted(text));
                }
            }
        }
        if p.omitted > 0 {
            body = body.child(kv(tr::other(), format_count(p.omitted)));
        }
        let ms = |ticks: u64| format!("{:.1} ms", ticks as f64 / 10000.);
        body = body
            .child(heading(tr::threads()))
            .child(kv(tr::cpu_ready(), ms(p.ready)))
            .child(kv(tr::cpu_migrations(), format_count(p.migrations)))
            .child(kv(tr::cpu_wakers(), format_count(p.wakeups)));
        for &(tid, count) in &p.wakers {
            body = body.child(muted(format!("TID {tid} → {} ×", format_count(count))));
        }
        for &(reason, ticks) in &p.waits {
            body = body.child(muted(format!(
                "{} · {}",
                thread_state(5, reason.into()),
                ms(ticks)
            )));
        }
        body
    }
}

fn label(kind: Activity) -> &'static str {
    match kind {
        Activity::Pipe => tr::cpu_pipe(),
        Activity::Graphics => "GPU",
        Activity::Network => tr::network(),
        Activity::Files => tr::file_activity(),
        Activity::Memory => tr::memory(),
        Activity::Sync => tr::cpu_sync(),
        Activity::Io => "I/O",
        Activity::Other => tr::other(),
    }
}

fn small_io(r: &Report) -> bool {
    [(r.reads, r.read_bytes), (r.writes, r.write_bytes)]
        .into_iter()
        .any(|(ops, bytes)| {
            ops as f64 >= 100. * r.seconds
                && bytes
                    .checked_div(ops)
                    .is_some_and(|avg| (1..=32768).contains(&avg))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_suggest_batching_for_frequent_small_transfers() {
        let mut r = Report {
            seconds: 2.,
            writes: 200,
            write_bytes: 200 * 32768,
            ..Default::default()
        };
        assert!(small_io(&r));
        r.write_bytes *= 2;
        assert!(!small_io(&r));
        r.seconds = 10.;
        r.write_bytes = 200;
        assert!(!small_io(&r));
    }
}
