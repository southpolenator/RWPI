//! Detail charts redraw independently of the process table.
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use gpui::{div, prelude::*, px, Context, Div, Entity, MouseMoveEvent, Pixels, Window};
use rwpi_data::model::disk::format_rate;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::format_bits;
use rwpi_data::model::process_history::{consecutive, Point, Rates, Usage};

use super::{actions::Target, ApplicationsView, Selection};
use crate::components::chart::{span_per_px, stacked_span, ChartBounds, StackedPoint};
use crate::components::tooltip;
use crate::components::widgets::{heading, kv, muted, swatch};
use crate::provider::{process_history::ProcessData, DataProvider, Present};
use crate::views::cpu::{chart_tooltip, legend_entry, marker};
use crate::{i18n as tr, settings::Settings, theme};

pub(super) struct Charts {
    selection: Selection,
    data: Entity<ProcessData>,
    bounds: HashMap<&'static str, ChartBounds>,
    hover: Option<(&'static str, gpui::Point<Pixels>)>,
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
            bounds: HashMap::new(),
            hover: None,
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

/// Ages decrease from left to right. Only the segments drawn for this metric
/// can be hovered, even when other metrics have readings in a gap.
fn nearest<const N: usize>(
    runs: &[Vec<StackedPoint<N>>],
    age: Duration,
) -> Option<&StackedPoint<N>> {
    let index = runs.partition_point(|run| run.last().is_some_and(|p| p.age > age));
    let run = runs.get(index)?;
    if run.len() < 2 || age > run[0].age {
        return None;
    }
    let right = run.partition_point(|p| p.age > age);
    let left = right.saturating_sub(1);
    run[left..=right].iter().min_by_key(|p| p.age.abs_diff(age))
}

impl Charts {
    fn plot<const N: usize>(
        &mut self,
        cx: &Context<Self>,
        id: &'static str,
        labels: [&'static str; N],
        colors: [u32; N],
        values: impl Fn(Usage) -> Option<[u64; N]>,
        format: impl Fn(u64) -> String,
    ) -> Div {
        let data = self.data.read(cx);
        let span = data.window.span();
        let runs: Rc<[_]> = runs(&data.points, values).into();
        let peak = runs
            .iter()
            .flatten()
            .map(|p| p.values.iter().sum::<u64>())
            .max()
            .unwrap_or(0);
        let bounds = self.bounds.entry(id).or_default().clone();
        let painted = bounds.clone();
        let samples = runs.clone();
        let hit = move |mouse| {
            let per_px = span_per_px(span, painted.width()?);
            let p = nearest(&samples, painted.age_at(mouse, per_px)?)?;
            let offset = p.age.as_secs_f32() / per_px.as_secs_f32();
            Some((p.age, offset, p.values))
        };
        let hovered = self
            .hover
            .filter(|(active, _)| *active == id)
            .and_then(|(_, mouse)| hit(mouse))
            .and_then(|(age, offset, sample)| {
                Some((data.points.back()?.at.checked_sub(age)?, offset, sample))
            });
        let chart = div()
            .id(id)
            .relative()
            .w_full()
            .h(px(66.))
            .child(
                stacked_span(runs, colors.map(Some), peak.max(1), span, bounds.clone()).size_full(),
            )
            .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
                let before = view.hover.replace((id, event.position));
                if before
                    .is_none_or(|(active, mouse)| active != id || hit(mouse) != hit(event.position))
                {
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                if !*hovered && view.hover.is_some_and(|(active, _)| active == id) {
                    view.hover = None;
                    cx.notify();
                }
            }));
        let chart = chart.when_some(hovered, |chart, (at, from_right, sample)| {
            let entries =
                (0..N).map(|i| legend_entry(labels[i], Some(swatch(colors[i])), format(sample[i])));
            chart
                .child(marker(from_right))
                .children(chart_tooltip(at, entries, from_right, &bounds))
        });
        div().flex().flex_col().gap_1().child(chart).child(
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
        &mut self,
        cx: &Context<Self>,
        id: &'static str,
        labels: [&'static str; 2],
        colors: [u32; 2],
        values: impl Fn(Usage) -> Option<[u64; 2]>,
        format: impl Fn(u64) -> String,
    ) -> Div {
        let last = self
            .data
            .read(cx)
            .points
            .back()
            .and_then(|p| p.usage)
            .and_then(&values);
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
            .child(self.plot(cx, id, labels, colors, values, format))
    }

    fn percent(
        &mut self,
        cx: &Context<Self>,
        label: &'static str,
        tip: Option<&'static str>,
        value: impl Fn(Rates) -> Option<f64>,
    ) -> Div {
        let last = self
            .data
            .read(cx)
            .points
            .back()
            .and_then(|p| p.usage?.rates)
            .and_then(&value);
        let header = kv(
            label,
            last.map_or_else(|| "–".to_owned(), |v| format!("{v:.2}%")),
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                header
                    .id((label, 0usize))
                    .when_some(tip, |d, tip| d.tooltip(tooltip::text(tip))),
            )
            .child(self.plot(
                cx,
                label,
                [label],
                [theme::accent()],
                |p| Some([(value(p.rates?)? * 100.).round() as u64]),
                |v| format!("{:.2}%", v as f64 / 100.),
            ))
    }
}

impl Render for Charts {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let points = &data.points;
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
            .child(self.percent(cx, "CPU", None, |r| r.cpu))
            .child(kv(
                tr::private_commit(),
                last.map_or_else(missing, |p| format_bytes(p.private)),
            ))
            .child(self.plot(
                cx,
                "history-private",
                [tr::private_commit()],
                [theme::good()],
                |p| Some([p.private]),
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
            .child(self.pair(
                cx,
                "history-disk",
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
            .child(self.pair(
                cx,
                "history-network",
                [tr::received(), tr::sent()],
                [theme::SERIES[0], theme::SERIES[1]],
                |p| Some(p.rates?.network?.map(|v| (v * 8.).round() as u64)),
                |v| format_bits(v as f64),
            ))
            .when(present.gpu, |d| {
                d.child(self.percent(cx, "GPU", Some(tr::gpu_tip()), |r| r.gpu))
                    .child(
                        heading(tr::gpu_memory())
                            .child(" ⓘ")
                            .id("history-gpu-memory-tip")
                            .tooltip(tooltip::text(tr::gpu_memory_tip())),
                    )
                    .child(self.pair(
                        cx,
                        "history-gpu-memory",
                        [tr::dedicated(), tr::shared()],
                        [theme::SERIES[3], theme::SERIES[2]],
                        |p| p.gpu_memory,
                        format_bytes,
                    ))
            })
            .when(present.npu, |d| {
                d.child(self.percent(cx, "NPU", Some(tr::npu_tip()), |r| r.npu))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn hover_finds_the_nearest_reading_without_crossing_gaps() {
        let start = Instant::now();
        let seconds = Duration::from_secs;
        let points = [(0, 15), (15, 15), (40, 1), (41, 1)]
            .into_iter()
            .map(|(s, interval)| Point {
                at: start + seconds(s),
                interval: seconds(interval),
                usage: Some(Usage {
                    private: s,
                    gpu_memory: None,
                    rates: None,
                }),
            })
            .collect();
        let memory = runs(&points, |p| Some([p.private]));
        let hovered = |age| nearest(&memory, age).map(|p| p.values[0]);
        assert_eq!(hovered(seconds(0)), Some(41));
        assert_eq!(hovered(Duration::from_millis(600)), Some(40));
        assert_eq!(hovered(seconds(10)), None);
        assert_eq!(hovered(seconds(32)), Some(15));
        assert_eq!(hovered(seconds(41)), Some(0));
        assert_eq!(hovered(seconds(42)), None);
        assert!(nearest(&runs(&points, |p| p.gpu_memory), seconds(0)).is_none());
    }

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
        assert_eq!(nearest(&disk, Duration::ZERO).unwrap().values, [0, 0]);
        let age = Duration::from_millis(3250);
        assert!(nearest(&memory, age).is_some());
        assert!(nearest(&disk, age).is_none());
        assert_eq!(runs(&points, |u| u.gpu_memory).len(), 3);
        assert_eq!(runs(&points, |u| Some([u.rates?.gpu? as u64])).len(), 3);
        assert!(runs(&points, |u| Some([u.rates?.npu? as u64])).is_empty());
        assert_eq!(
            runs(&points, |u| Some(u.rates?.network?.map(|v| v as u64)))[1].len(),
            1
        );
    }
}
