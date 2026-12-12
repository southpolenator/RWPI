//! Bluetooth view: traffic over time, each connected device's, each device's
//! links, and the radio.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, rgb, Context, Div, Entity, FontWeight, MouseMoveEvent, Pixels, Point,
    Stateful, Window,
};
use rwpi_data::model::bluetooth::{
    bluetooth_version, classic_by_address, connection_version, device_kind, format_address,
    format_timing, manufacturer, transports, BluetoothHistory, BluetoothUsage, BluetoothUsePoint,
    ClassicDevice, DeviceUse, RadioInfo, RadioUse,
};
use rwpi_data::model::network::{chart_scale, format_bits, format_throughput, Throughput};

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
    provider::{BluetoothData, DataProvider},
    theme,
};

/// Width of the y-axis labels ("400 Kbps").
const Y_LABEL_WIDTH: f32 = 64.;

const RECEIVED_COLOR: u32 = theme::SERIES[0];
const SENT_COLOR: u32 = theme::SERIES[1];
const COLORS: [Option<u32>; 2] = [Some(RECEIVED_COLOR), Some(SENT_COLOR)];

/// Everything the view shows is in the charts' samples, which are taken as long
/// as the app runs, so the view holds no demand of its own.
pub struct BluetoothView {
    data: Entity<BluetoothData>,
    scroll: ScrollState,
    /// Where the traffic chart was painted, to map the mouse to a sample.
    chart_bounds: ChartBounds,
    /// Where each device's chart was painted, by device.
    tile_bounds: HashMap<Arc<str>, ChartBounds>,
    /// The chart under the mouse, and the mouse. The sample under it is looked up
    /// on every render: new samples shift the chart under a still mouse.
    hover: Option<(Chart, Point<Pixels>)>,
}

/// One of the view's charts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Chart {
    Total,
    /// A device's, by [`DeviceUse::id`].
    Device(Arc<str>),
}

impl BluetoothView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).bluetooth.clone();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        Self {
            data,
            scroll: ScrollState::default(),
            chart_bounds: ChartBounds::default(),
            tile_bounds: HashMap::new(),
            hover: None,
        }
    }

    fn bounds(&self, chart: &Chart) -> Option<&ChartBounds> {
        match chart {
            Chart::Total => Some(&self.chart_bounds),
            Chart::Device(id) => self.tile_bounds.get(id),
        }
    }

    /// The hovered chart and the sample under the mouse; `None` off the charts or
    /// in a gap.
    fn hovered(&self, history: &BluetoothHistory) -> Option<(Chart, Instant)> {
        let (chart, mouse) = self.hover.as_ref()?;
        let age = self.bounds(chart)?.age_at(*mouse, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| (chart.clone(), p.at))
    }

    /// The sample hovered in `chart`.
    fn hovered_point<'a>(
        &self,
        chart: &Chart,
        history: &'a BluetoothHistory,
    ) -> Option<&'a BluetoothUsePoint> {
        let (hovered, at) = self.hovered(history)?;
        (hovered == *chart)
            .then(|| history.points().iter().find(|p| p.at == at))
            .flatten()
    }
}

/// Tracks the mouse over `chart`'s element, re-rendering only when a different
/// sample comes under it.
fn track_hover(
    element: Stateful<Div>,
    chart: Chart,
    cx: &mut Context<BluetoothView>,
) -> Stateful<Div> {
    let left = chart.clone();
    element
        .on_mouse_move(cx.listener(move |view, event: &MouseMoveEvent, _, cx| {
            let history = view.data.read(cx).history();
            let before = view.hovered(&history);
            view.hover = Some((chart.clone(), event.position));
            if view.hovered(&history) != before {
                cx.notify();
            }
        }))
        .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
            // Leaving one chart may be reported after entering the next.
            if !*hovered && view.hover.as_ref().is_some_and(|(c, _)| *c == left) {
                view.hover = None;
                cx.notify();
            }
        }))
}

/// How far `p` is drawn from the right edge of a chart ending at `latest`.
fn from_right(p: &BluetoothUsePoint, latest: Instant) -> f32 {
    latest.saturating_duration_since(p.at).as_secs_f32() / CHART_PER_PX.as_secs_f32()
}

/// The provider's data a render shows.
struct Frame {
    history: Rc<BluetoothHistory>,
    radios: Arc<Vec<RadioInfo>>,
    classic: Arc<Vec<ClassicDevice>>,
    /// Sampling interval of the charts.
    interval: Duration,
}

impl Frame {
    fn usage(&self) -> Option<&BluetoothUsage> {
        self.history.points().last().map(|p| &p.usage)
    }
}

impl crate::views::MinSize for BluetoothView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for BluetoothView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = self.data.read(cx);
        let frame = Frame {
            history: data.history(),
            radios: data.radios(),
            classic: data.classic(),
            interval: data.interval(),
        };
        let content = match frame.usage().cloned() {
            Some(usage) => div()
                .flex()
                .flex_col()
                .gap_4()
                .child(traffic_panel(self, &frame, &usage, cx))
                .child(devices_panel(self, &frame, &usage, cx))
                .children((!usage.devices.is_empty()).then(|| details_panel(&frame, &usage)))
                .child(radio_panel(&frame, &usage))
                .into_any_element(),
            None => div()
                .text_color(rgb(theme::text_muted()))
                .child("Collecting Bluetooth data…")
                .into_any_element(),
        };
        scroll_y(
            "bluetooth-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

/// Bands of the traffic charts, bottom up: label, colour and bytes per second.
fn bands(t: Throughput) -> [(&'static str, u32, f64); 2] {
    [
        ("Received", RECEIVED_COLOR, t.received),
        ("Sent", SENT_COLOR, t.sent),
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
        entries.push(legend_entry("Total", None, format_throughput(t.total())));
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
/// point without a value (the device was not connected) breaks the run.
fn chart_runs(
    history: &BluetoothHistory,
    span: Option<Duration>,
    throughput: impl Fn(&BluetoothUsePoint) -> Option<Throughput>,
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

/// All Bluetooth traffic over the last minutes, received and sent stacked, with
/// the current figures. Hovering shows the values of the nearest sample.
fn traffic_panel(
    view: &BluetoothView,
    frame: &Frame,
    usage: &BluetoothUsage,
    cx: &mut Context<BluetoothView>,
) -> Div {
    let total = usage.total();
    let stats = div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_3()
        .child(stat("Received", format_throughput(total.received)))
        .child(stat("Sent", format_throughput(total.sent)))
        .child(stat("Connected devices", usage.devices.len().to_string()));
    let Some(latest) = frame.history.points().last() else {
        return panel().child(heading("Traffic")).child(stats);
    };

    let runs = chart_runs(&frame.history, None, |p| Some(p.usage.total()));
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

    let hovered = view.hovered_point(&Chart::Total, &frame.history);
    let chart = div()
        .id("bluetooth-chart")
        .relative()
        .w_full()
        .h(px(CHART_HEIGHT));
    let chart = track_hover(chart, Chart::Total, cx)
        .child(stacked_area(runs, COLORS, max, CHART_PER_PX, view.chart_bounds.clone()).size_full())
        .when_some(hovered, |chart, p| {
            let from_right = from_right(p, latest.at);
            let tooltip = tooltip_box(p.at, None, point_entries(p.usage.total(), true))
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
                .child(div().flex_1().child(heading("Traffic")))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(point_entries(latest.usage.total(), false)),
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
        .child(muted(
            "Data over Classic and LE links and voice (SCO), as the radio counts it. \
             Windows counts Bluetooth traffic per device, not per application: audio \
             reaches a device through the audio engine (audiodg.exe), input comes \
             from it through drivers.",
        ))
}

/// What the system's device list says a device is ("Headphones"), for Classic
/// devices.
fn kind(device: &DeviceUse, classic: Option<&ClassicDevice>) -> Option<&'static str> {
    classic.and_then(|c| device_kind(c.class)).or_else(|| {
        // An LE-only device is not in the list; its connection says only that.
        (device.le.is_some() && classic.is_none()).then_some("LE device")
    })
}

/// One small chart per connected device, each on its own scale. Hovering a chart
/// shows that device's values at the nearest sample.
fn devices_panel(
    view: &mut BluetoothView,
    frame: &Frame,
    usage: &BluetoothUsage,
    cx: &mut Context<BluetoothView>,
) -> Div {
    let devices = &usage.devices;
    if devices.is_empty() {
        return panel()
            .child(heading("Devices"))
            .child(muted("No Bluetooth device is connected."));
    }
    view.tile_bounds
        .retain(|id, _| devices.iter().any(|d| d.id == *id));
    let classic = classic_by_address(&frame.classic);
    // Enough history to fill a tile's chart, which is narrower than the tile.
    let span = CHART_PER_PX.mul_f32(TILE_WIDTH) + frame.interval;
    let latest = frame.history.points().last().map(|p| p.at);
    let tiles: Vec<Div> = devices
        .iter()
        .enumerate()
        .map(|(i, d)| {
            let chart_id = Chart::Device(d.id.clone());
            let bounds = view.tile_bounds.entry(d.id.clone()).or_default().clone();
            let runs = chart_runs(&frame.history, Some(span), |p| {
                p.usage.device(&d.id).map(|d| d.traffic.total())
            });
            let max = scale(&runs, bounds.width());
            let hovered = view.hovered_point(&chart_id, &frame.history).zip(latest);
            let chart = div()
                .id(("bluetooth-tile-chart", i))
                .relative()
                .w_full()
                .h(px(TILE_CHART_HEIGHT))
                .child(stacked_area(runs, COLORS, max, CHART_PER_PX, bounds.clone()).size_full());
            let chart =
                track_hover(chart, chart_id, cx).when_some(hovered, |chart, (point, latest)| {
                    let from_right = from_right(point, latest);
                    let throughput = point
                        .usage
                        .device(&d.id)
                        .map(|d| d.traffic.total())
                        .unwrap_or_default();
                    let entries = point_entries(throughput, true);
                    chart.child(marker(from_right)).children(tile_tooltip(
                        tooltip_box(point.at, Some(d.name.to_string()), entries),
                        &bounds,
                        from_right,
                    ))
                });
            let info = d.address.and_then(|a| classic.get(&a).copied());
            device_tile(i, d, info, max, chart)
        })
        .collect();
    panel()
        .child(heading("Devices"))
        .child(div().flex().flex_wrap().gap_2().children(tiles))
}

/// A device's tile: name and current total, `chart` (topped at `max` bits per
/// second), how it is connected and what it is.
fn device_tile(
    index: usize,
    d: &DeviceUse,
    classic: Option<&ClassicDevice>,
    max: u64,
    chart: Stateful<Div>,
) -> Div {
    let total = d.traffic.total();
    let kind = kind(d, classic);
    let details = [
        kind.map(str::to_owned),
        d.address.map(format_address),
        Some(format!(
            "Received {}, sent {}",
            format_throughput(total.received),
            format_throughput(total.sent)
        )),
        Some(format!("Chart scale {}", format_bits(max as f64))),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join("\n");
    let badge = div()
        .px_1()
        .rounded_sm()
        .bg(rgb(theme::track()))
        .text_color(rgb(theme::text()))
        .child(transports(d));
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
                .id(("bluetooth-tile-head", index))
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
                        .child(d.name.to_string()),
                )
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .whitespace_nowrap()
                        .child(format_throughput(total.total())),
                ),
        )
        .child(chart)
        .child(
            div()
                .id(("bluetooth-tile-foot", index))
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .tooltip(tooltip::text(details))
                .child(badge)
                .child(div().flex_1())
                .children(kind.map(|kind| {
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(kind)
                })),
        )
}

/// "12.4 Kbps / 840 Kbps": received and sent.
fn both_ways(t: Throughput) -> String {
    format!(
        "{} / {}",
        format_throughput(t.received),
        format_throughput(t.sent)
    )
}

/// Each connected device: what it is, its links and their traffic.
fn details_panel(frame: &Frame, usage: &BluetoothUsage) -> Div {
    let classic = classic_by_address(&frame.classic);
    // Which radio a device is connected to is known only when there is one.
    let radio_version = match frame.radios.as_slice() {
        [radio] => radio.lmp_version,
        _ => None,
    };
    panel()
        .child(heading(if usage.devices.len() > 1 {
            "Device details"
        } else {
            "Device"
        }))
        .children(usage.devices.iter().enumerate().map(|(i, d)| {
            let info = d.address.and_then(|a| classic.get(&a).copied());
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(div().text_sm().child(match kind(d, info) {
                    Some(kind) => format!("{} · {kind}", d.name),
                    None => d.name.to_string(),
                }))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(device_details(d, info, radio_version)),
                )
        }))
}

/// The details of one device; `radio_version` is the LMP version of the radio
/// it is connected to, if known.
fn device_details(
    d: &DeviceUse,
    classic: Option<&ClassicDevice>,
    radio_version: Option<u8>,
) -> Vec<Div> {
    let t = &d.traffic;
    let mut items = vec![detail("Connection", transports(d))];
    if let Some(remote) = d.radio {
        items.push(detail(
            "Bluetooth version",
            connection_version(remote.lmp_version, radio_version),
        ));
        items.push(detail(
            "Device chip",
            manufacturer(remote.manufacturer_id).map_or_else(
                || format!("Company {}", remote.manufacturer_id),
                str::to_owned,
            ),
        ));
    }
    items.extend(d.address.map(|a| detail("Address", format_address(a))));
    // Only the kinds of link the device is connected over, or has traffic on.
    let connected = d.classic;
    if connected || t.classic.total() > 0. {
        items.push(detail("Classic received / sent", both_ways(t.classic)));
    }
    if d.le.is_some() || t.le.total() > 0. {
        items.push(detail("LE received / sent", both_ways(t.le)));
    }
    if connected || t.sco.total() > 0. {
        items.push(detail("Voice (SCO) received / sent", both_ways(t.sco)));
    }
    if let Some(le) = d.le {
        items.push(detail("LE connection interval", format_timing(le.interval)));
        items.push(detail(
            "LE peripheral latency",
            format!(
                "{} events (idle: every {})",
                le.peripheral_latency,
                format_timing(le.effective_interval())
            ),
        ));
        items.push(detail(
            "LE supervision timeout",
            format_timing(le.supervision_timeout),
        ));
        if le.subrate_factor > 1 {
            items.push(detail("LE subrate factor", le.subrate_factor.to_string()));
        }
    }
    if d.audio_streams > 0 {
        items.push(detail("LE Audio streams", d.audio_streams.to_string()));
    }
    if let Some(c) = classic {
        items.push(detail("Paired", if c.paired { "Yes" } else { "No" }));
    }
    items
}

/// Each radio: its connections and how much of the time it listens.
fn radio_panel(frame: &Frame, usage: &BluetoothUsage) -> Div {
    // The API and the counters name radios differently; with one of each they
    // are the same radio.
    let info = match (frame.radios.as_slice(), usage.radios.as_slice()) {
        ([info], [_]) => Some(info),
        _ => None,
    };
    panel()
        .child(heading(if usage.radios.len() > 1 {
            "Radios"
        } else {
            "Radio"
        }))
        .children(usage.radios.iter().enumerate().map(|(i, r)| {
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(i > 0, separated)
                .child(div().text_sm().child(r.name.to_string()))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x_10()
                        .gap_y_2()
                        .children(radio_details(r, info)),
                )
        }))
        .when(usage.radios.is_empty(), |d| {
            d.child(muted(
                "Windows reports no Bluetooth radio counters; the radio may be off.",
            ))
        })
}

/// The details of one radio.
fn radio_details(r: &RadioUse, info: Option<&RadioInfo>) -> Vec<Div> {
    let mut items = Vec::new();
    if let Some(info) = info {
        items.push(detail(
            "Manufacturer",
            info.manufacturer
                .map(str::to_owned)
                .unwrap_or_else(|| format!("Company {}", info.manufacturer_id)),
        ));
        if let Some(version) = info.lmp_version {
            items.push(detail("Bluetooth version", bluetooth_version(version)));
        }
        items.push(detail("Address", format_address(info.address)));
        items.push(detail(
            "Firmware (LMP subversion)",
            info.lmp_subversion.to_string(),
        ));
    }
    items.push(detail(
        "Connections: Classic / LE / voice",
        format!(
            "{} / {} / {}",
            r.classic_connections, r.le_connections, r.sco_connections
        ),
    ));
    if r.audio_streams > 0 {
        items.push(detail("LE Audio streams", r.audio_streams.to_string()));
    }
    items.push(detail(
        "A2DP audio offloaded",
        if r.a2dp_offload > 0 {
            format!("{} streams", r.a2dp_offload)
        } else {
            "No".to_owned()
        },
    ));
    items.push(detail(
        "Listening for connections",
        format!("{:.0}%", r.page_scan),
    ));
    items.push(detail(
        "Discoverable (inquiry scan)",
        format!("{:.0}%", r.inquiry_scan),
    ));
    items.push(detail(
        "Scanning for LE devices",
        format!("{:.0}%", r.le_scan),
    ));
    if r.le_scan_coded > 0. {
        items.push(detail(
            "Scanning, LE Coded PHY",
            format!("{:.0}%", r.le_scan_coded),
        ));
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use rwpi_data::model::bluetooth::LeConnection;

    #[test]
    fn names_what_a_device_is() {
        let keyboard = DeviceUse {
            le: Some(LeConnection::default()),
            ..DeviceUse::default()
        };
        assert_eq!(kind(&keyboard, None), Some("LE device"));
        let headphones = ClassicDevice {
            class: 0x24_0418,
            ..ClassicDevice::default()
        };
        assert_eq!(kind(&keyboard, Some(&headphones)), Some("Headphones"));
        assert_eq!(kind(&DeviceUse::default(), None), None);
    }
}
