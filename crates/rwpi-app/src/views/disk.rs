//! Disk view: read and write throughput over time, each physical disk's active
//! time, and each disk's model, type and volumes.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, MouseMoveEvent, Pixels, Point,
    Stateful, Window,
};
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::disk::{
    chart_scale, format_rate, format_response, DiskHistory, DiskInfo, DiskSample, DiskUse,
    DiskUsePoint,
};
use rwpi_data::model::memory::format_bytes;

use super::cpu::{
    detail, legend_entry, marker, separated, stat, tile_tooltip, tooltip_box, CHART_HEIGHT,
    CHART_PER_PX, HEADER_HEIGHT, TILE_CHART_HEIGHT, TILE_WIDTH,
};
use crate::{
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint, GRID_DIVISIONS},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    provider::{worker::Demand, DataProvider, DiskData, Schedule},
    settings::Settings,
    theme,
};

/// Width of the y-axis labels ("512 KB/s").
const Y_LABEL_WIDTH: f32 = 64.;

const READ_COLOR: u32 = theme::SERIES[2];
const WRITE_COLOR: u32 = theme::SERIES[3];
const ACTIVE_COLOR: u32 = theme::SERIES[0];
const THROUGHPUT_COLORS: [Option<u32>; 2] = [Some(READ_COLOR), Some(WRITE_COLOR)];
/// Active time is drawn in hundredths of a percent.
const ACTIVE_SCALE: f32 = 100.;
const ACTIVE_MAX: u64 = 100 * ACTIVE_SCALE as u64;

pub struct DiskView {
    data: Entity<DiskData>,
    /// Full samples, while the view is shown; the charts' activity is sampled
    /// anyway.
    samples: Option<Demand>,
    scroll: ScrollState,
    chart_bounds: ChartBounds,
    /// Where each disk's chart was painted, by disk number.
    tile_bounds: HashMap<u32, ChartBounds>,
    /// The chart under the mouse, and the mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chart {
    Total,
    /// A disk's, by number.
    Disk(u32),
}

impl DiskView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).disk.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Settings>(|view, cx| {
            if let Some(samples) = &view.samples {
                samples.set_schedule(Schedule::Every(
                    cx.global::<Settings>().disk_update.interval(),
                ));
            }
        })
        .detach();
        Self {
            data,
            samples: None,
            scroll: ScrollState::default(),
            chart_bounds: ChartBounds::default(),
            tile_bounds: HashMap::new(),
            hover: None,
        }
    }

    /// Full samples only while the view is shown; on showing it, one at once.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.samples.is_some() {
            return;
        }
        self.samples = active.then(|| {
            let every = Schedule::Every(cx.global::<Settings>().disk_update.interval());
            self.data.read(cx).demand_samples(every)
        });
    }

    fn bounds(&self, chart: Chart) -> Option<&ChartBounds> {
        match chart {
            Chart::Total => Some(&self.chart_bounds),
            Chart::Disk(number) => self.tile_bounds.get(&number),
        }
    }

    fn hovered(&self, history: &DiskHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds(chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    fn hovered_point<'a>(
        &self,
        chart: Chart,
        history: &'a DiskHistory,
    ) -> Option<&'a DiskUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(element: Stateful<Div>, chart: Chart, cx: &mut Context<DiskView>) -> Stateful<Div> {
    element
        .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
            let history = view.data.read(cx).history();
            let before = view.hovered(&history);
            view.hover = Some((chart, event.position));
            if view.hovered(&history) != before {
                cx.notify();
            }
        }))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            if !*hovered && view.hover.is_some_and(|(c, _)| c == chart) {
                view.hover = None;
                cx.notify();
            }
        }))
}

fn from_right(p: &DiskUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<DiskHistory>,
    sample: Arc<DiskSample>,
    interval: Duration,
}

impl crate::views::MinSize for DiskView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for DiskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = data.sample().map(|sample| Frame {
            history: data.history(),
            sample,
            interval: data.interval(),
        });
        let content = match &frame {
            Some(frame) if frame.sample.disks.is_empty() => div()
                .text_color(rgb(theme::text_muted()))
                .child("No physical disk reports activity.")
                .into_any_element(),
            Some(frame) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(throughput_panel(self, frame, cx))
                .child(disks_panel(self, frame, cx))
                .child(details_panel(&frame.sample))
                .into_any_element(),
            None => div()
                .text_color(rgb(theme::text_muted()))
                .child("Collecting disk data…")
                .into_any_element(),
        };
        scroll_y(
            "disk-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// Read and write bytes per second of all disks at a point.
fn total(p: &DiskUsePoint) -> (f64, f64) {
    p.usage.total()
}

/// Legend entries: read and write as stacked (write on top); with `sum`, their
/// sum first.
fn throughput_entries(read: f64, write: f64, sum: bool) -> Vec<Div> {
    let mut entries = Vec::new();
    if sum {
        entries.push(legend_entry("Total", None, format_rate(read + write)));
    }
    entries.push(legend_entry(
        "Write",
        Some(swatch(WRITE_COLOR)),
        format_rate(write),
    ));
    entries.push(legend_entry(
        "Read",
        Some(swatch(READ_COLOR)),
        format_rate(read),
    ));
    entries
}

/// Stacked points of the history's runs, ending no more than `span` before the
/// newest sample (`None`: all), with `values` picking them; a point without
/// values (the disk was not there) breaks the run.
fn runs<const N: usize>(
    history: &DiskHistory,
    span: Option<Duration>,
    values: impl Fn(&DiskUsePoint) -> Option<[u64; N]>,
) -> Vec<Vec<StackedPoint<N>>> {
    let Some(latest) = history.points().last().map(|p| p.at) else {
        return Vec::new();
    };
    let mut runs = Vec::new();
    for run in history.runs() {
        let mut points = Vec::new();
        for p in run {
            let age = latest.saturating_duration_since(p.at);
            if span.is_some_and(|span| age > span) {
                continue;
            }
            match values(p) {
                Some(values) => points.push(StackedPoint { age, values }),
                None if !points.is_empty() => runs.push(std::mem::take(&mut points)),
                None => {}
            }
        }
        if !points.is_empty() {
            runs.push(points);
        }
    }
    runs
}

/// The top of a throughput chart showing `runs` up to `width` pixels from its
/// right edge.
fn scale(runs: &[Vec<StackedPoint<2>>], width: Option<Pixels>) -> u64 {
    let shown = width.map(|w| CHART_PER_PX.mul_f32(f32::from(w)));
    let highest = runs
        .iter()
        .flatten()
        .filter(|p| shown.is_none_or(|shown| p.age <= shown))
        .map(|p| p.values.iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    chart_scale(highest as f64)
}

/// Read and write throughput of all disks over the last minutes, stacked, with
/// the current figures. Hovering shows the values of the nearest sample.
fn throughput_panel(view: &DiskView, frame: &Frame, cx: &mut Context<DiskView>) -> Div {
    let usage = &frame.sample.usage;
    let (read, write) = usage.total();
    let busiest = frame
        .sample
        .disks
        .iter()
        .max_by(|a, b| a.1.active.total_cmp(&b.1.active));
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .children(busiest.map(|(info, d)| {
            let name = info
                .as_ref()
                .map_or_else(|| format!("Disk {}", d.number), |i| i.name());
            stat("Busiest disk", format!("{:.0}% · {name}", d.active))
        }))
        .child(stat("Read", format_rate(read)))
        .child(stat("Write", format_rate(write)))
        .child(stat("Disks", frame.sample.disks.len().to_string()));
    let Some(latest) = frame.history.points().last() else {
        return panel().child(heading("Throughput")).child(stats);
    };

    let chart_runs = runs(&frame.history, None, |p| {
        let (r, w) = total(p);
        Some([r.round() as u64, w.round() as u64])
    });
    let max = scale(&chart_runs, view.chart_bounds.width());
    let label_height = 16.;
    let y_labels = div()
        .flex_none()
        .relative()
        .w(px(Y_LABEL_WIDTH))
        .h(px(CHART_HEIGHT))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .children((0..=GRID_DIVISIONS).map(|i| {
            let fraction = i as f64 / f64::from(GRID_DIVISIONS);
            div()
                .absolute()
                .right_0()
                .top(px(CHART_HEIGHT * (1. - fraction as f32) - label_height / 2.))
                .line_height(px(label_height))
                .whitespace_nowrap()
                .child(format_rate(max as f64 * fraction))
        }));
    let hovered = view.hovered_point(Chart::Total, &frame.history);
    let chart = div()
        .id("disk-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, Chart::Total, cx)
        .child(
            stacked_area(
                chart_runs,
                THROUGHPUT_COLORS,
                max,
                CHART_PER_PX,
                view.chart_bounds.clone(),
            )
            .size_full(),
        )
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, latest.at);
            let (r, w) = total(p);
            let tooltip = tooltip_box(p.at, None, throughput_entries(r, w, true))
                .absolute()
                .top_1();
            let tooltip = match view.chart_bounds.width().map(f32::from) {
                Some(width) if from_right > width / 2. => {
                    tooltip.left(px(width - from_right)).ml_2()
                }
                _ => tooltip.right(px(from_right)).mr_2(),
            };
            chart.child(marker(from_right)).child(tooltip)
        });
    let (r, w) = total(latest);
    panel()
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_6()
                .h(px(HEADER_HEIGHT))
                .line_height(px(HEADER_HEIGHT))
                .overflow_hidden()
                .child(div().flex_1().child(heading("Throughput")))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(throughput_entries(r, w, false)),
                ),
        )
        .child(stats)
        .child(
            div().flex().gap_2().child(y_labels).child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(chart)
                    .child(time_axis(CHART_PER_PX).w_full().h(px(16.))),
            ),
        )
}

/// One tile per disk with its active time over the last minutes (0–100 %), as
/// Task Manager charts each disk. Hovering shows that disk's figures then.
fn disks_panel(view: &mut DiskView, frame: &Frame, cx: &mut Context<DiskView>) -> Div {
    let disks = &frame.sample.disks;
    view.tile_bounds
        .retain(|n, _| disks.iter().any(|(_, d)| d.number == *n));
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + frame.interval;
    let latest = frame.history.points().last().map(|p| p.at);
    let tiles: Vec<Div> = disks
        .iter()
        .map(|(info, d)| {
            let number = d.number;
            let name = info
                .as_ref()
                .map_or_else(|| format!("Disk {number}"), DiskInfo::name);
            let bounds = view.tile_bounds.entry(number).or_default().clone();
            let chart_runs = runs(&frame.history, Some(span), |p| {
                let d = p.usage.disk(number)?;
                Some([(d.active * ACTIVE_SCALE).round() as u64])
            });
            let hovered = view
                .hovered_point(Chart::Disk(number), &frame.history)
                .zip(latest);
            let chart = div()
                .id(("disk-tile-chart", number as usize))
                .relative()
                .w_full()
                .h(px(TILE_CHART_HEIGHT))
                .child(
                    stacked_area(
                        chart_runs,
                        [Some(ACTIVE_COLOR)],
                        ACTIVE_MAX,
                        CHART_PER_PX,
                        bounds.clone(),
                    )
                    .size_full(),
                );
            let chart = track_hover(chart, Chart::Disk(number), cx).when_some(
                hovered,
                |chart, (point, latest)| {
                    let from_right = from_right(point, latest);
                    let d = point.usage.disk(number).copied().unwrap_or_default();
                    let mut entries = vec![legend_entry(
                        "Active",
                        Some(swatch(ACTIVE_COLOR)),
                        format!("{:.0}%", d.active),
                    )];
                    entries.extend(throughput_entries(d.read, d.write, false));
                    chart.child(marker(from_right)).children(tile_tooltip(
                        tooltip_box(point.at, Some(name.clone()), entries),
                        &bounds,
                        from_right,
                    ))
                },
            );
            disk_tile(info.as_ref(), d, &name, chart)
        })
        .collect();
    panel()
        .child(heading("Disks (active time)"))
        .child(div().flex().flex_wrap().gap_2().children(tiles))
}

fn disk_tile(info: Option<&DiskInfo>, d: &DiskUse, name: &str, chart: Stateful<Div>) -> Div {
    let tag = info.and_then(|i| i.kind).map(|k| k.label());
    let details = [
        info.map(|i| i.model.clone()).filter(|m| !m.is_empty()),
        Some(format!(
            "Read {}, write {}",
            format_rate(d.read),
            format_rate(d.write)
        )),
        Some(format!("Response time {}", format_response(d.response))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");
    let index = d.number as usize;
    div()
        .w(px(TILE_WIDTH))
        .flex()
        .flex_col()
        .gap_1()
        .p_2()
        .rounded_md()
        .bg(rgb(theme::chrome()))
        .border_1()
        .border_color(rgb(theme::border()))
        .child(
            div()
                .id(("disk-tile-head", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details.clone()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(name.to_string()),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{:.0}%", d.active)),
                ),
        )
        .child(chart)
        .child(
            div()
                .id(("disk-tile-foot", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details))
                .children(tag.map(|tag| {
                    div()
                        .px_1()
                        .rounded_sm()
                        .bg(rgb(theme::track()))
                        .text_color(rgb(theme::text()))
                        .child(tag)
                }))
                .child(div().flex_1())
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(format_rate(d.read + d.write)),
                ),
        )
}

/// A volume's space as a bar with its figures.
fn volume_row(v: &rwpi_data::model::disk::Volume) -> Div {
    let used = if v.size > 0 {
        v.used() as f32 / v.size as f32
    } else {
        0.
    };
    let label = if v.label.is_empty() {
        v.path.clone()
    } else {
        format!("{} {}", v.path, v.label)
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .w(px(340.))
        .text_sm()
        .child(
            div()
                .flex()
                .justify_between()
                .gap_4()
                .child(label)
                .child(muted(format!(
                    "{} free of {} · {}",
                    format_bytes(v.free),
                    format_bytes(v.size),
                    v.file_system
                ))),
        )
        .child(
            div()
                .w_full()
                .h(px(6.))
                .rounded_sm()
                .bg(rgb(theme::track()))
                .child(
                    div()
                        .h_full()
                        .rounded_sm()
                        .w(gpui::relative(used.clamp(0., 1.)))
                        .bg(rgb(ACTIVE_COLOR)),
                ),
        )
}

/// Each disk: model, type, size, current figures and volumes.
fn details_panel(sample: &DiskSample) -> Div {
    panel()
        .child(heading(if sample.disks.len() > 1 {
            "Disk details"
        } else {
            "Disk"
        }))
        .children(sample.disks.iter().enumerate().map(|(i, (info, d))| {
            let title = match info {
                Some(info) if !info.model.is_empty() => format!("{} · {}", info.name(), info.model),
                Some(info) => info.name(),
                None => format!("Disk {}", d.number),
            };
            let mut items = Vec::new();
            if let Some(info) = info {
                let kind = info.kind.map_or("Unknown", |k| k.label());
                items.push(detail(
                    "Type",
                    match &info.bus {
                        Some(bus) => format!("{kind} ({bus})"),
                        None => kind.to_string(),
                    },
                ));
                if info.size > 0 {
                    items.push(detail("Capacity", format_bytes(info.size)));
                }
                if info.removable {
                    items.push(detail("Removable", "Yes"));
                }
            }
            items.push(detail("Active time", format!("{:.0}%", d.active)));
            items.push(detail("Read", format_rate(d.read)));
            items.push(detail("Write", format_rate(d.write)));
            items.push(detail(
                "Operations / s",
                format!(
                    "{} reads, {} writes",
                    format_count(d.reads.round() as u64),
                    format_count(d.writes.round() as u64)
                ),
            ));
            items.push(detail("Average response time", format_response(d.response)));
            items.push(detail("Queue length", format!("{:.1}", d.queue)));
            let volumes = info.as_ref().map(|i| i.volumes.as_slice()).unwrap_or(&[]);
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(div().text_sm().child(title))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(items),
                )
                .when(!volumes.is_empty(), |d| {
                    d.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_x_10()
                            .gap_y_3()
                            .children(volumes.iter().map(volume_row)),
                    )
                })
        }))
        .child(muted(
            "Active time is the share of time the disk was busy with reads or writes, \
             as Task Manager shows it; response time is the average time an operation \
             took.",
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_covers_the_highest_stack_in_view() {
        let point = |age_s: u64, values: [u64; 2]| StackedPoint {
            age: Duration::from_secs(age_s),
            values,
        };
        let runs = vec![vec![
            point(100, [9 << 20, 0]),
            point(1, [100 << 10, 50 << 10]),
        ]];
        // 100 px is 50 s: only the recent point counts.
        assert_eq!(scale(&runs, Some(px(100.))), 256 << 10);
        assert_eq!(scale(&runs, None), 16 << 20);
    }
}
