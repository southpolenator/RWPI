//! Network view: throughput over time, each connected adapter's, and each
//! adapter's link and IP configuration.

use crate::i18n as tr;
use std::collections::HashMap;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, MouseMoveEvent, Pixels, Point,
    Stateful, Window,
};
use rwpi_data::model::app_cpu::format_share;
use rwpi_data::model::cpu::format_count;
use rwpi_data::model::memory::format_bytes;
use rwpi_data::model::network::{
    chart_scale, format_bits, format_throughput, AdapterSample, NetworkHistory, NetworkSample,
    NetworkUsePoint, Throughput,
};

use super::cpu::{
    detail, legend_entry, marker, separated, stat, tile_tooltip, tooltip_box, CHART_HEIGHT,
    CHART_PER_PX, DETAIL_WIDTH, HEADER_HEIGHT, TILE_CHART_HEIGHT, TILE_WIDTH,
};
use crate::{
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint, GRID_DIVISIONS},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, muted, panel, swatch},
    },
    provider::{worker::Demand, DataProvider, NetworkData, Schedule},
    settings::Settings,
    theme,
};

/// Width of the y-axis labels ("400 Mbps").
const Y_LABEL_WIDTH: f32 = 64.;

const RECEIVED_COLOR: u32 = theme::SERIES[0];
const SENT_COLOR: u32 = theme::SERIES[1];
const COLORS: [Option<u32>; 2] = [Some(RECEIVED_COLOR), Some(SENT_COLOR)];

pub struct NetworkView {
    data: Entity<NetworkData>,
    /// Full samples, while the view is shown; the charts' throughput is sampled
    /// anyway.
    samples: Option<Demand>,
    scroll: ScrollState,
    /// Where the throughput chart was painted, to map the mouse to a sample.
    chart_bounds: ChartBounds,
    /// Where each adapter's chart was painted, by LUID.
    tile_bounds: HashMap<u64, ChartBounds>,
    /// The chart under the mouse, and the mouse. The sample under it is looked up
    /// on every render: new samples shift the chart under a still mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

/// One of the view's charts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Chart {
    Total,
    /// An adapter's, by LUID.
    Adapter(u64),
}

impl NetworkView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).network.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Settings>(|view, cx| {
            if let Some(samples) = &view.samples {
                samples.set_schedule(Schedule::Every(
                    cx.global::<Settings>().network_update.interval(),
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

    /// Full samples only while the view is shown; on showing it, one at once, so
    /// the details are not left at the last sample from before it was hidden.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.samples.is_some() {
            return;
        }
        self.samples = active.then(|| {
            let every = Schedule::Every(cx.global::<Settings>().network_update.interval());
            self.data.read(cx).demand_samples(every)
        });
    }

    fn bounds(&self, chart: Chart) -> Option<&ChartBounds> {
        match chart {
            Chart::Total => Some(&self.chart_bounds),
            Chart::Adapter(luid) => self.tile_bounds.get(&luid),
        }
    }

    /// The hovered chart and the sample under the mouse; `None` off the charts or
    /// in a gap.
    fn hovered(&self, history: &NetworkHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover?;
        let age = self.bounds(chart)?.age_at(mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart, p.at))
    }

    /// The sample hovered in `chart`.
    fn hovered_point<'a>(
        &self,
        chart: Chart,
        history: &'a NetworkHistory,
    ) -> Option<&'a NetworkUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(
    element: Stateful<Div>,
    chart: Chart,
    cx: &mut Context<NetworkView>,
) -> Stateful<Div> {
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
            // Leaving one chart may be reported after entering the next.
            if !*hovered && view.hover.is_some_and(|(c, _)| c == chart) {
                view.hover = None;
                cx.notify();
            }
        }))
}

/// How far `p` is drawn from the right edge of a chart ending at `latest`.
fn from_right(p: &NetworkUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

impl crate::views::MinSize for NetworkView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for NetworkView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = data.sample().map(|sample| Frame {
            history: data.history(),
            sample,
            interval: data.interval(),
        });
        let content = match &frame {
            Some(frame) if frame.sample.adapters.is_empty() => div()
                .text_color(rgb(theme::text_muted()))
                .child(tr::no_network_adapter_is_connected())
                .into_any_element(),
            Some(frame) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(throughput_panel(self, frame, cx))
                .child(adapters_panel(self, frame, cx))
                .child(details_panel(&frame.sample))
                .into_any_element(),
            None => div()
                .text_color(rgb(theme::text_muted()))
                .child(tr::collecting_network_data())
                .into_any_element(),
        };
        scroll_y(
            "network-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<NetworkHistory>,
    sample: Arc<NetworkSample>,
    /// Sampling interval of the charts.
    interval: Duration,
}

/// Bands of the throughput charts, bottom up: label, colour and bytes per second.
fn bands(t: Throughput) -> [(&'static str, u32, f64); 2] {
    [
        (tr::received(), RECEIVED_COLOR, t.received),
        (tr::sent(), SENT_COLOR, t.sent),
    ]
}

/// Chart values of a throughput, bottom up, in bits per second.
fn chart_values(t: Throughput) -> [u64; 2] {
    bands(t).map(|(_, _, bytes)| (bytes * 8.).round() as u64)
}

/// The legend entries of a chart point: received and sent as in the chart; with
/// `total`, their sum first.
fn point_entries(t: Throughput, total: bool) -> Vec<Div> {
    let mut entries = Vec::new();
    if total {
        entries.push(legend_entry(
            tr::total(),
            None,
            format_throughput(t.total()),
        ));
    }
    // Top band first, as in the chart.
    for (label, color, bytes) in bands(t).into_iter().rev() {
        entries.push(legend_entry(
            label,
            Some(swatch(color)),
            format_throughput(bytes),
        ));
    }
    entries
}

/// Stacked points of the history's runs, ending no more than `span` before the
/// newest sample (`None`: all of them), with `throughput` picking the values; a
/// point without a value (the adapter was not connected) breaks the run.
fn chart_runs(
    history: &NetworkHistory,
    span: Option<Duration>,
    throughput: impl Fn(&NetworkUsePoint) -> Option<Throughput>,
) -> Vec<Vec<StackedPoint<2>>> {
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
            match throughput(p) {
                Some(t) => points.push(StackedPoint {
                    age,
                    values: chart_values(t),
                }),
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

/// The top of a chart showing `runs` up to `width` pixels from its right edge:
/// a round number of bits per second above the highest stack in view.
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

/// The total throughput over the last minutes, received and sent stacked, with
/// the current figures. Hovering shows the values of the nearest sample.
fn throughput_panel(view: &NetworkView, frame: &Frame, cx: &mut Context<NetworkView>) -> Div {
    let usage = &frame.sample.usage;
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat(
            tr::received(),
            format_throughput(usage.total.received),
        ))
        .child(stat(tr::sent(), format_throughput(usage.total.sent)))
        .children(
            usage
                .utilization
                .map(|u| stat(tr::busiest_link(), format_share(u))),
        )
        .child(stat(
            tr::adapters(),
            frame.sample.adapters.len().to_string(),
        ));
    let points = frame.history.points();
    let Some(latest) = points.last() else {
        return panel().child(heading(tr::throughput())).child(stats);
    };

    let runs = chart_runs(&frame.history, None, |p| Some(p.usage.total));
    let max = scale(&runs, view.chart_bounds.width());
    // One label per grid line, centred on it.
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
                .child(format_bits(max as f64 * fraction))
        }));

    let hovered = view.hovered_point(Chart::Total, &frame.history);
    let chart = div()
        .id("network-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, Chart::Total, cx)
        .child(stacked_area(runs, COLORS, max, CHART_PER_PX, view.chart_bounds.clone()).size_full())
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, latest.at);
            let tooltip = tooltip_box(p.at, None, point_entries(p.usage.total, true))
                .absolute()
                .top_1();
            // On the left, unless the chart is known to have more room on the right.
            let tooltip = match view.chart_bounds.width().map(f32::from) {
                Some(width) if from_right > width / 2. => {
                    tooltip.left(px(width - from_right)).ml_2()
                }
                _ => tooltip.right(px(from_right)).mr_2(),
            };
            chart.child(marker(from_right)).child(tooltip)
        });

    panel()
        // The legend repeats figures shown below, so in a narrow window it is
        // dropped rather than wrapped (see the CPU view).
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_6()
                .h(px(HEADER_HEIGHT))
                .line_height(px(HEADER_HEIGHT))
                .overflow_hidden()
                .child(div().flex_1().child(heading(tr::throughput())))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(point_entries(latest.usage.total, false)),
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
        .child(muted(total_note(&frame.sample)))
}

/// What the total adds up, which differs when virtual adapters are connected.
fn total_note(sample: &NetworkSample) -> String {
    let physical = sample.adapters.iter().any(|a| a.info.hardware);
    let virtual_ = sample.adapters.iter().any(|a| !a.info.hardware);
    match (physical, virtual_) {
        (true, true) => tr::physical_total_note().into(),
        _ => tr::connected_total_note().into(),
    }
}

/// One small chart per connected adapter, each on its own scale. Hovering a chart
/// shows that adapter's values at the nearest sample.
fn adapters_panel(view: &mut NetworkView, frame: &Frame, cx: &mut Context<NetworkView>) -> Div {
    let adapters = &frame.sample.adapters;
    view.tile_bounds
        .retain(|luid, _| adapters.iter().any(|a| a.info.luid == *luid));
    // Enough history to fill a tile's chart, which is narrower than the tile.
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + frame.interval;
    let latest = frame.history.points().last().map(|p| p.at);
    let tiles: Vec<Div> = adapters
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let luid = a.info.luid;
            let bounds = view.tile_bounds.entry(luid).or_default().clone();
            let runs = chart_runs(&frame.history, Some(span), |p| p.adapter(luid));
            let max = scale(&runs, bounds.width());
            let hovered = view
                .hovered_point(Chart::Adapter(luid), &frame.history)
                .zip(latest);
            let chart = div()
                .id(("network-tile-chart", i))
                .relative()
                .w_full()
                .h(px(TILE_CHART_HEIGHT))
                .child(stacked_area(runs, COLORS, max, CHART_PER_PX, bounds.clone()).size_full());
            let chart = track_hover(chart, Chart::Adapter(luid), cx).when_some(
                hovered,
                |chart, (point, latest)| {
                    let from_right = from_right(point, latest);
                    let throughput = point.adapter(luid).unwrap_or_default();
                    let entries = point_entries(throughput, true);
                    chart.child(marker(from_right)).children(tile_tooltip(
                        tooltip_box(point.at, Some(a.info.name.clone()), entries),
                        &bounds,
                        from_right,
                    ))
                },
            );
            adapter_tile(i, a, max, chart)
        })
        .collect();
    panel()
        .child(heading(tr::adapters()))
        .child(div().flex().flex_wrap().gap_2().children(tiles))
}

/// "100 Mbps", or "866 / 433 Mbps" when receive and transmit speeds differ.
fn link_speed(a: &AdapterSample) -> Option<String> {
    let (receive, transmit) = (a.info.receive_link, a.info.transmit_link);
    match (receive, transmit) {
        (0, 0) => None,
        (r, t) if r == t || t == 0 => Some(format_bits(r as f64)),
        (0, t) => Some(format_bits(t as f64)),
        (r, t) => {
            let (r, t) = (format_bits(r as f64), format_bits(t as f64));
            // "173 / 156 Mbps" when both have the same unit.
            Some(match (r.split_once(' '), t.split_once(' ')) {
                (Some((r, unit)), Some((t, same))) if unit == same => format!("{r} / {t} {unit}"),
                _ => format!("{r} / {t}"),
            })
        }
    }
}

/// An adapter's tile: name and current total, `chart` (topped at `max` bits per
/// second), kind and link speed.
fn adapter_tile(index: usize, a: &AdapterSample, max: u64, chart: Stateful<Div>) -> Div {
    let kind = a.info.kind.map(tr::adapter_kind);
    let tag = if a.info.hardware {
        kind.map(str::to_owned)
    } else {
        Some(match kind {
            Some(kind) if a.info.kind != Some(rwpi_data::model::network::AdapterKind::Other) => {
                tr::virtual_kind(kind)
            }
            _ => tr::virtual_only().to_owned(),
        })
    };
    let details = [
        Some(a.info.description.clone()),
        link_speed(a).map(|s| tr::link_speed_value(&s)),
        Some(tr::received_sent(
            format_throughput(a.throughput.received),
            format_throughput(a.throughput.sent),
        )),
        Some(tr::chart_scale(format_bits(max as f64))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");
    let badge = tag.map(|tag| {
        div()
            .px_1()
            .rounded_sm()
            .bg(rgb(theme::track()))
            .text_color(rgb(theme::text()))
            .child(tag)
    });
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
                .id(("network-tile-head", index))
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
                        .child(a.info.name.clone()),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .child(format_throughput(a.throughput.total())),
                ),
        )
        .child(chart)
        .child(
            div()
                .id(("network-tile-foot", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details))
                .children(badge)
                .child(div().flex_1())
                .children(link_speed(a).map(|speed| {
                    div()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(speed)
                })),
        )
}

/// Addresses, one per line (IPv6 addresses are long), beside their label, sized
/// as a [`detail`]; `None` when there are none.
fn addresses_detail(label: &'static str, addresses: &[IpAddr]) -> Option<Div> {
    (!addresses.is_empty()).then(|| {
        div()
            .w(px(DETAIL_WIDTH))
            .flex()
            .justify_between()
            .gap_4()
            .text_sm()
            .child(div().text_color(rgb(theme::text_muted())).child(label))
            .child(
                div()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .items_end()
                    .children(addresses.iter().map(|a| div().child(a.to_string()))),
            )
    })
}

/// Each connected adapter: link, counters since it started, IP configuration.
fn details_panel(sample: &NetworkSample) -> Div {
    panel()
        .child(heading(if sample.adapters.len() > 1 {
            tr::adapter_details()
        } else {
            tr::adapter()
        }))
        .children(sample.adapters.iter().enumerate().map(|(i, a)| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(
                    div()
                        .text_sm()
                        .child(format!("{} · {}", a.info.name, a.info.description)),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(adapter_details(a)),
                )
        }))
}

/// The details of one adapter.
fn adapter_details(a: &AdapterSample) -> Vec<Div> {
    let c = &a.counters;
    let mut items = vec![detail(
        tr::device_type(),
        match (a.info.kind, a.info.hardware) {
            (Some(kind), true) => tr::adapter_kind(kind).to_owned(),
            (Some(kind), false) => tr::virtual_adapter(tr::adapter_kind(kind)),
            (None, _) => tr::unknown().to_owned(),
        },
    )];
    items.extend(link_speed(a).map(|s| detail(tr::link_speed(), s)));
    items.push(detail(
        tr::received_since_started(),
        format_bytes(c.received),
    ));
    items.push(detail(tr::sent_since_started(), format_bytes(c.sent)));
    items.push(detail(
        tr::packets_received_sent(),
        format!(
            "{} / {}",
            format_count(c.packets_received),
            format_count(c.packets_sent)
        ),
    ));
    items.push(detail(
        tr::errors_received_sent(),
        format!(
            "{} / {}",
            format_count(c.receive_errors),
            format_count(c.send_errors)
        ),
    ));
    items.push(detail(
        tr::discarded_received_sent(),
        format!(
            "{} / {}",
            format_count(c.receive_discards),
            format_count(c.send_discards)
        ),
    ));
    items.extend(
        a.info
            .mac
            .clone()
            .map(|mac| detail(tr::physical_address(), mac)),
    );
    items.push(detail("MTU", tr::bytes(a.info.mtu)));
    match &a.addresses {
        Some(addresses) => {
            items.extend(addresses_detail("IPv4", &addresses.ipv4));
            items.extend(addresses_detail("IPv6", &addresses.ipv6));
            items.extend(addresses_detail(tr::gateways(), &addresses.gateways));
            items.extend(addresses_detail(tr::dns_servers(), &addresses.dns_servers));
            items.extend(
                addresses
                    .dns_suffix
                    .clone()
                    .map(|s| detail(tr::dns_suffix(), s)),
            );
            items.push(detail(
                "DHCP",
                if addresses.dhcp {
                    tr::enabled()
                } else {
                    tr::disabled()
                },
            ));
        }
        None => items.push(detail(tr::ip_configuration(), tr::not_known())),
    }
    items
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
            point(100, [9_000_000, 0]),
            point(1, [150_000, 100_000]),
        ]];
        // 100 px is 50 s: only the recent point counts.
        assert_eq!(scale(&runs, Some(px(100.))), 400_000);
        assert_eq!(scale(&runs, None), 10_000_000);
        assert_eq!(scale(&[], None), 100_000);
    }
}
