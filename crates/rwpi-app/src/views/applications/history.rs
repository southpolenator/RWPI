//! Detail charts redraw independently of the process table.
use std::collections::VecDeque;
use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, Entity, Window};
use rwpi_data::model::disk::format_rate;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::format_bits;
use rwpi_data::model::process_history::{consecutive, Point, Rates, Usage};

use super::{actions::Target, ApplicationsView, Selection};
use crate::components::chart::{stacked_span, StackedPoint};
use crate::components::tooltip;
use crate::components::widgets::{heading, kv, muted, swatch};
use crate::provider::{process_history::ProcessData, DataProvider, Present};
use crate::{i18n as tr, settings::Settings, theme};

pub(super) struct Charts {
    selection: Selection,
    data: Entity<ProcessData>,
}

pub(super) fn follow(
    charts: &mut Option<Entity<Charts>>,
    target: Option<&Target>,
    cx: &mut Context<ApplicationsView>,
) {
    let Some(target) = target else {
        *charts = None;
        return;
    };
    let window = cx.global::<Settings>().history_window;
    let mut ids = target.ids.clone();
    ids.sort_unstable();
    ids.dedup();
    if let Some(current) = charts.as_ref().map(|c| c.read(cx)) {
        if current.selection == target.selection {
            let data = current.data.clone();
            if data.update(cx, |data, cx| data.follow(&ids, window, cx)) {
                return;
            }
        }
    }
    let data = cx.new(|cx| {
        ProcessData::new(
            ids,
            match &target.selection {
                Selection::App(key) => Some(key.clone()),
                Selection::Process(_) => None,
            },
            window,
            cx,
        )
    });
    *charts = Some(cx.new(|cx| {
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        Charts {
            selection: target.selection.clone(),
            data,
        }
    }));
}

/// A missing value splits its own chart. A skipped sampling interval also
/// splits the private-byte curve, even if both endpoints have valid gauges.
fn runs<const N: usize>(
    points: &VecDeque<Point>,
    values: impl Fn(Usage) -> Option<[u64; N]>,
) -> Vec<Vec<StackedPoint<N>>> {
    let Some(latest) = points.back() else {
        return Vec::new();
    };
    let mut result = Vec::new();
    let mut run = Vec::new();
    let mut previous: Option<&Point> = None;
    for p in points {
        let sample = p.usage.and_then(&values);
        let gap = previous.is_some_and(|before| {
            !consecutive(
                p.at.saturating_duration_since(before.at),
                before.interval,
                p.interval,
            )
        });
        if !run.is_empty() && (sample.is_none() || gap) {
            result.push(std::mem::take(&mut run));
        }
        if let Some(values) = sample {
            run.push(StackedPoint {
                age: latest.at.saturating_duration_since(p.at),
                values,
            });
        }
        previous = Some(p);
    }
    if !run.is_empty() {
        result.push(run);
    }
    result
}

fn plot<const N: usize>(
    runs: Vec<Vec<StackedPoint<N>>>,
    colors: [Option<u32>; N],
    span: Duration,
    format: impl Fn(u64) -> String,
) -> Div {
    let peak = runs
        .iter()
        .flatten()
        .map(|p| p.values.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            stacked_span(runs, colors, peak.max(1), span)
                .w_full()
                .h(px(66.)),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .justify_between()
                .child(muted(tr::minutes_ago(span.as_secs() / 60)))
                .when(peak > 0, |d| d.child(muted(tr::chart_scale(format(peak)))))
                .child(muted(tr::now())),
        )
}

fn pair(
    points: &VecDeque<Point>,
    span: Duration,
    labels: [&'static str; 2],
    colors: [u32; 2],
    values: impl Fn(Usage) -> Option<[u64; 2]>,
    format: impl Fn(u64) -> String,
) -> Div {
    let last = points.back().and_then(|p| p.usage).and_then(&values);
    let legend = (0..2).map(|i| {
        let value = last.map_or_else(|| "–".to_owned(), |v| format(v[i]));
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(swatch(colors[i]))
            .child(muted(format!("{} {value}", labels[i])))
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(tr::rtl(), |d| d.flex_row_reverse())
                .children(legend),
        )
        .child(plot(runs(points, values), colors.map(Some), span, format))
}

fn percent(
    points: &VecDeque<Point>,
    span: Duration,
    label: &'static str,
    value: impl Fn(Rates) -> Option<f64>,
) -> Div {
    let last = points.back().and_then(|p| p.usage?.rates).and_then(&value);
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(kv(
            label,
            last.map_or_else(|| "–".to_owned(), |v| format!("{v:.2}%")),
        ))
        .child(plot(
            runs(points, |p| Some([(value(p.rates?)? * 100.).round() as u64])),
            [Some(theme::accent())],
            span,
            |v| format!("{:.2}%", v as f64 / 100.),
        ))
}

impl Render for Charts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let points = &data.points;
        let span = data.window.span();
        let last = points.back().and_then(|p| p.usage);
        let rates = last.and_then(|u| u.rates);
        let disk = rates.and_then(|r| r.disk);
        let estimated = points
            .iter()
            .any(|p| p.usage.and_then(|u| u.rates).is_some_and(|r| r.estimated));
        let missing = || "–".to_owned();
        let present = Present::of(cx);
        let recorder = DataProvider::global(cx).processes.read(cx);
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .child(
                heading(tr::history_title())
                    .id("history-tip")
                    .child(if estimated { " ≈" } else { " ⓘ" })
                    .tooltip(tooltip::text(tr::history_tip())),
            )
            .child(percent(points, span, "CPU", |r| r.cpu))
            .child(kv(
                tr::private_commit(),
                last.map_or_else(missing, |p| format_bytes(p.private)),
            ))
            .child(plot(
                runs(points, |p| Some([p.private])),
                [Some(theme::good())],
                span,
                format_bytes,
            ))
            .child(
                heading(tr::physical_disk_read_and_write())
                    .id("history-disk-tip")
                    .tooltip(tooltip::text(tr::disk_tip())),
            )
            .when(disk.is_none(), |d| {
                d.child(muted(if !recorder.elevated() {
                    tr::disk_needs_admin()
                } else if rates.is_none() {
                    tr::collecting_disk_data()
                } else {
                    tr::disk_i_o_not_counted()
                }))
            })
            .child(pair(
                points,
                span,
                [tr::read(), tr::write()],
                [theme::accent(), theme::warning()],
                |p| Some(p.rates?.disk?.map(|v| v.round() as u64)),
                |v| format_rate(v as f64),
            ))
            .child(
                heading(tr::network())
                    .id("history-network-tip")
                    .tooltip(tooltip::text(tr::network_tip())),
            )
            .when(rates.and_then(|r| r.network).is_none(), |d| {
                d.child(muted(if !recorder.elevated() {
                    tr::traffic_needs_administrator_rights()
                } else if rates.is_none() {
                    tr::collecting_network_data()
                } else {
                    tr::traffic_not_measured()
                }))
            })
            .child(pair(
                points,
                span,
                [tr::received(), tr::sent()],
                [theme::SERIES[0], theme::SERIES[1]],
                |p| Some(p.rates?.network?.map(|v| (v * 8.).round() as u64)),
                |v| format_bits(v as f64),
            ))
            .when(present.gpu, |d| {
                d.child(
                    percent(points, span, "GPU", |r| r.gpu)
                        .id("history-gpu-tip")
                        .tooltip(tooltip::text(tr::gpu_tip())),
                )
                .child(
                    heading(tr::gpu_memory())
                        .child(" ⓘ")
                        .id("history-gpu-memory-tip")
                        .tooltip(tooltip::text(tr::gpu_memory_tip())),
                )
                .child(pair(
                    points,
                    span,
                    [tr::dedicated(), tr::shared()],
                    [theme::SERIES[3], theme::SERIES[2]],
                    |p| p.gpu_memory,
                    format_bytes,
                ))
            })
            .when(present.npu, |d| {
                d.child(
                    percent(points, span, "NPU", |r| r.npu)
                        .id("history-npu-tip")
                        .tooltip(tooltip::text(tr::npu_tip())),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn gaps_and_missing_rates_do_not_connect_adjacent_runs() {
        let start = Instant::now();
        let points = [0, 1, 3, 4, 5, 6, 7]
            .into_iter()
            .map(|s| Point {
                at: start + Duration::from_secs(s),
                interval: Duration::from_secs(1),
                usage: (s != 5).then_some(Usage {
                    private: 100,
                    gpu_memory: Some([12, 34]),
                    rates: (s != 0).then_some(Rates {
                        cpu: Some(0.),
                        disk: (s != 3).then_some([0., 0.]),
                        network: (s != 4).then_some([0., 0.]),
                        gpu: Some(10.),
                        npu: None,
                        estimated: false,
                    }),
                }),
            })
            .collect();
        let memory = runs(&points, |u| Some([u.private]));
        assert_eq!(memory.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2]);
        assert_eq!(memory[0][0].age, Duration::from_secs(7));
        let cpu = runs(&points, |u| Some([u.rates?.cpu? as u64]));
        assert_eq!(cpu.iter().map(Vec::len).collect::<Vec<_>>(), [1, 2, 2]);
        let disk = runs(&points, |u| Some(u.rates?.disk?.map(|v| v as u64)));
        assert_eq!(disk.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1, 2]);
        assert_eq!(runs(&points, |u| u.gpu_memory).len(), 3);
        assert_eq!(runs(&points, |u| Some([u.rates?.gpu? as u64])).len(), 3);
        assert!(runs(&points, |u| Some([u.rates?.npu? as u64])).is_empty());
        assert_eq!(
            runs(&points, |u| Some(u.rates?.network?.map(|v| v as u64)))[1].len(),
            1
        );
    }
}
