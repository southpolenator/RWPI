//! System memory view: where physical RAM goes, grouped into in use, cache and free.

use crate::i18n as tr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, point, prelude::*, px, relative, rems, rgb, svg, App, Canvas, ClickEvent, Context,
    Div, Entity, EventEmitter, Font, FontWeight, MouseMoveEvent, Pixels, Point, Stateful,
    TextAlign, TextRun, WeakEntity, Window,
};
use rwpi_data::collectors::power::{self, ClockTime};
use rwpi_data::model::kernel::{USE_DRIVER_LOCKED, USE_KERNEL_STACK, USE_PAGE_TABLE};
use rwpi_data::model::memory::{
    format_bytes, KernelExtras, MemoryBreakdown, MemoryCounters, MemoryHistory, MemorySnapshot,
    MemoryUsePoint,
};
use rwpi_data::provider::kernel::Reading;

use crate::{
    assets::{CHEVRON_DOWN_ICON, CHEVRON_RIGHT_ICON},
    components::{
        chart::{stacked_area, time_axis, ChartBounds, StackedPoint, GRID_DIVISIONS},
        scrollbar::{scroll_y, ScrollState},
        tooltip,
        widgets::{heading, kv, muted, panel, swatch},
    },
    provider::{worker::Demand, DataProvider, KernelData, MemoryData, Schedule},
    settings::{Settings, UpdateSpeed},
    theme,
};

/// Programs listed under "Processes (private)" before the rest are summarized.
const TOP_APPS: usize = 8;
/// Width of one part in a category's box (an application, a pool, …).
const DETAIL_ITEM_WIDTH: f32 = 300.;
/// Time per pixel of the usage chart: the fastest update speed, so the scale stays
/// the same whatever speed is set.
const CHART_PER_PX: Duration = UpdateSpeed::FASTEST;
const HISTORY_HEIGHT: f32 = 120.;
/// Height of the chart's header line: title, and the legend if it fits beside it.
const HEADER_HEIGHT: f32 = 20.;
/// Width of the chart's y-axis labels ("32.0 GB").
const Y_LABEL_WIDTH: f32 = 56.;
/// Padding either side of a label inside a bar segment.
const SEGMENT_LABEL_PADDING: f32 = 6.;
/// How far a segment's colour is lightened for the secondary parts of its label.
const LABEL_TINT: f32 = 0.6;

/// Asks `RootView` to show RAM › Drivers.
pub struct OpenDrivers;

impl EventEmitter<OpenDrivers> for MemoryView {}

/// Asks `RootView` to show RAM › Pools.
pub struct OpenPools;

impl EventEmitter<OpenPools> for MemoryView {}

pub struct MemoryView {
    data: Entity<MemoryData>,
    /// The page database's exact figures for Shared & other, read only when
    /// asked (shared with RAM › Pools and Drivers).
    kernel: Entity<KernelData>,
    /// Full snapshots, while the view is shown; the chart's counters are sampled
    /// anyway.
    snapshots: Option<Demand>,
    scroll: ScrollState,
    /// Whether the physical memory panel shows its legend.
    legend_expanded: bool,
    /// The category picked in the bar or legend, whose box is shown.
    selected: Option<Kind>,
    /// Where the memory use chart was painted, to map the mouse to a sample.
    chart_bounds: ChartBounds,
    /// The mouse, while over the chart. The sample under it is looked up on every
    /// render: new samples shift the chart under a still mouse.
    chart_mouse: Option<Point<Pixels>>,
}

impl MemoryView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let data = DataProvider::global(cx).memory.clone();
        let kernel = DataProvider::global(cx).kernel.clone();
        cx.observe(&kernel, |_, _, cx| cx.notify()).detach();
        cx.observe(&data, |_, _, cx| cx.notify()).detach();
        cx.observe_global::<Settings>(|view, cx| {
            if let Some(snapshots) = &view.snapshots {
                snapshots.set_schedule(Schedule::Every(
                    cx.global::<Settings>().system_update.interval(),
                ));
            }
        })
        .detach();
        // Hidden until `RootView::show` shows it.
        Self {
            data,
            kernel,
            snapshots: None,
            scroll: ScrollState::default(),
            legend_expanded: false,
            selected: None,
            chart_bounds: ChartBounds::default(),
            chart_mouse: None,
        }
    }

    /// Full snapshots only while the view is shown; on showing it, one at once, so
    /// the bar is not left at the last snapshot from before it was hidden.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active == self.snapshots.is_some() {
            return;
        }
        self.snapshots = active.then(|| {
            let every = Schedule::Every(cx.global::<Settings>().system_update.interval());
            self.data.read(cx).demand_snapshots(every)
        });
    }

    /// The chart sample nearest to `position`; `None` off the chart or in a gap.
    fn sample_at(&self, history: &MemoryHistory, position: Point<Pixels>) -> Option<Instant> {
        let age = self.chart_bounds.age_at(position, CHART_PER_PX)?;
        let target = history.points().last()?.at.checked_sub(age)?;
        history.nearest(target).map(|p| p.at)
    }
}

/// Which category a slice of RAM is; picking one in the bar or legend shows its box.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Processes,
    Shared,
    Graphics,
    Kernel,
    SystemCache,
    Compression,
    Modified,
    Standby,
    Free,
}

/// A slice of physical memory as shown in the bar, the legend and its box.
struct Category {
    label: &'static str,
    /// Shown in the bar's tooltip.
    description: String,
    color: u32,
    bytes: u64,
    kind: Kind,
}

/// Categories that belong together: in use, cache, free.
struct Group {
    label: &'static str,
    /// Shown next to the group in the bracket above the bar.
    description: &'static str,
    categories: Vec<Category>,
}

impl Group {
    fn bytes(&self) -> u64 {
        self.categories.iter().map(|c| c.bytes).sum()
    }
}

/// The categories, grouped; the compression store only where memory compression
/// is on, GPU & NPU memory only where Windows reports it (hardware adapters).
fn groups(b: &MemoryBreakdown, c: &MemoryCounters) -> [Group; 3] {
    let mut groups = all_groups(b, c);
    groups[0].categories.retain(|cat| match cat.kind {
        Kind::Compression => c.compression_enabled,
        Kind::Graphics => c.graphics.is_some(),
        _ => true,
    });
    groups
}

fn all_groups(b: &MemoryBreakdown, c: &MemoryCounters) -> [Group; 3] {
    let s = theme::SERIES;
    let store_holds = match c.compression_in_ram() {
        Some(in_ram) => tr::holds(format_bytes(in_ram.data)),
        None => tr::compressed_pages_in_ram().into(),
    };
    [
        Group {
            label: tr::in_use(),
            description: tr::held_by_programs_and_windows(),
            categories: vec![
                Category {
                    label: tr::processes_private(),
                    description: tr::pages_only_one_process_uses().into(),
                    color: s[0],
                    bytes: b.process_private,
                    kind: Kind::Processes,
                },
                Category {
                    label: tr::shared_other(),
                    description: tr::shared_caption().into(),
                    color: s[1],
                    bytes: b.shared_and_other,
                    kind: Kind::Shared,
                },
                Category {
                    label: "GPU & NPU",
                    description: tr::device_memory_caption().into(),
                    color: theme::GRAPHICS_MEMORY,
                    bytes: b.graphics,
                    kind: Kind::Graphics,
                },
                Category {
                    label: tr::kernel_drivers(),
                    description: tr::pools_drivers_kernel_processes().into(),
                    color: s[2],
                    bytes: b.kernel,
                    kind: Kind::Kernel,
                },
                Category {
                    label: tr::system_file_cache(),
                    description: tr::file_cache_caption().into(),
                    color: s[6],
                    bytes: b.system_cache,
                    kind: Kind::SystemCache,
                },
                Category {
                    label: tr::compression_store(),
                    description: store_holds,
                    color: s[3],
                    bytes: b.compression_store,
                    kind: Kind::Compression,
                },
            ],
        },
        Group {
            label: tr::cache(),
            description: tr::cache_caption(),
            categories: vec![
                Category {
                    label: tr::modified(),
                    description: tr::modified_caption().into(),
                    color: s[4],
                    bytes: b.modified,
                    kind: Kind::Modified,
                },
                Category {
                    label: tr::standby(),
                    description: tr::reusable_at_once().into(),
                    color: s[5],
                    bytes: b.standby,
                    kind: Kind::Standby,
                },
            ],
        },
        Group {
            label: tr::free(),
            description: "",
            categories: vec![Category {
                label: tr::free_zeroed(),
                description: tr::unused_pages().into(),
                color: theme::track(),
                bytes: b.free,
                kind: Kind::Free,
            }],
        },
    ]
}

impl crate::views::MinSize for MemoryView {
    // Placeholder until the view gets a layout for small windows.
    fn min_size(&self, _cx: &gpui::App) -> gpui::Size<gpui::Pixels> {
        gpui::size(gpui::px(100.), gpui::px(100.))
    }
}

impl Render for MemoryView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.data.read(cx).snapshot();
        let content = match &snapshot {
            Some(snapshot) => {
                let toggle = legend_toggle(self.legend_expanded, cx);
                let history = history_panel(self, cx);
                let kernel = self.kernel.read(cx);
                let exact = Exact {
                    latest: kernel.latest().map(|r| (r.value.clone(), r.read_at)),
                    reading: kernel.requested(),
                    elevated: DataProvider::global(cx).apps.read(cx).elevated(),
                };
                let picker = Picker {
                    view: cx.entity().downgrade(),
                    selected: self.selected,
                    exact,
                };
                render_snapshot(snapshot, history, toggle, self.legend_expanded, &picker)
                    .into_any_element()
            }
            None => div()
                .text_color(rgb(theme::text_muted()))
                .child(tr::collecting_memory_data())
                .into_any_element(),
        };
        scroll_y(
            "memory-view",
            &self.scroll,
            div().p_5().flex().flex_col().gap_4().child(content),
        )
        .size_full()
    }
}

fn render_snapshot(
    snap: &MemorySnapshot,
    history_panel: Div,
    legend_toggle: Stateful<Div>,
    legend_expanded: bool,
    picker: &Picker,
) -> Div {
    let c = &snap.counters;
    let b = snap.breakdown();
    let groups = groups(&b, c);
    let total = c.total.max(1);
    let selected = picker.selected.and_then(|kind| {
        groups
            .iter()
            .flat_map(|g| &g.categories)
            .find(|cat| cat.kind == kind)
    });

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(physical_panel(
            c,
            &groups,
            total,
            legend_toggle,
            legend_expanded,
            picker,
        ))
        .children(selected.map(|cat| category_box(snap, cat, total, picker)))
        .child(history_panel)
        .child(commit_panel(snap))
}

/// Picks a category from the bar or legend: clicking one shows its box, clicking it
/// again (or another) hides it. Also what the boxes link to.
struct Picker {
    view: WeakEntity<MemoryView>,
    selected: Option<Kind>,
    exact: Exact,
}

/// The page database's figures for Shared & other's box.
struct Exact {
    /// The latest reading (made here or for RAM › Pools and Drivers), and
    /// when it was made.
    latest: Option<(Arc<Reading>, ClockTime)>,
    /// One was asked for and has not arrived yet.
    reading: bool,
    /// One can be made: the privileged calls run elevated (here or in the
    /// RWPI service).
    elevated: bool,
}

impl Picker {
    /// The link that reads the page database once.
    fn read_exact(&self) -> Stateful<Div> {
        let view = self.view.clone();
        let label = if self.exact.latest.is_some() {
            tr::read_again()
        } else {
            tr::read_exact_figures()
        };
        div()
            .id("memory-read-exact")
            .text_sm()
            .text_color(rgb(theme::accent()))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.kernel.update(cx, |kernel, cx| kernel.request(cx));
                });
            })
            .child(label)
    }

    /// The link to RAM › Pools, which lists the kernel's pools by tag.
    fn open_pools(&self) -> Stateful<Div> {
        let view = self.view.clone();
        div()
            .id("memory-open-pools")
            .text_sm()
            .text_color(rgb(theme::accent()))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(OpenPools));
            })
            .child(tr::open_pools())
    }

    /// The link to RAM › Drivers, which lists the loaded drivers.
    fn open_drivers(&self) -> Stateful<Div> {
        let view = self.view.clone();
        div()
            .id("memory-open-drivers")
            .text_sm()
            .text_color(rgb(theme::accent()))
            .cursor_pointer()
            .hover(|s| s.underline())
            .on_click(move |_, _, cx| {
                let _ = view.update(cx, |_, cx| cx.emit(OpenDrivers));
            })
            .child(tr::open_drivers())
    }

    fn is_selected(&self, kind: Kind) -> bool {
        self.selected == Some(kind)
    }

    fn on_click(&self, kind: Kind) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let view = self.view.clone();
        move |_, _, cx| {
            // The view only goes away with the window.
            let _ = view.update(cx, |view, cx| {
                view.selected = (view.selected != Some(kind)).then_some(kind);
                cx.notify();
            });
        }
    }
}

/// Bands of the memory use chart, bottom up: label, fill (`None`: left empty, the
/// chart outlines the top of the stack) and value.
fn chart_bands(p: &MemoryUsePoint) -> [(&'static str, Option<u32>, u64); 4] {
    [
        (
            tr::hardware_reserved(),
            Some(theme::chrome()),
            p.hardware_reserved,
        ),
        (tr::in_use(), Some(theme::SERIES[0]), p.in_use),
        (tr::cache(), Some(theme::track()), p.cache),
        (tr::free(), None, p.free),
    ]
}

/// Order the bands are listed in (legend, tooltip): in use first, as in the bar.
const BAND_ORDER: [usize; 4] = [1, 2, 3, 0];

/// A band's swatch; an unfilled band gets an outline, as in the chart.
fn band_swatch(color: Option<u32>) -> Div {
    match color {
        Some(color) => swatch(color),
        None => swatch(theme::panel())
            .border_1()
            .border_color(rgb(theme::text_muted())),
    }
}

/// A band's swatch, label and value, aligned on the text's baseline; the swatch,
/// which has none, is centred on its own.
fn band_entry((label, color, bytes): (&'static str, Option<u32>, u64)) -> Div {
    div()
        .flex()
        .items_baseline()
        .gap_2()
        .whitespace_nowrap()
        .text_xs()
        .child(band_swatch(color).self_center())
        .child(div().text_color(rgb(theme::text_muted())).child(label))
        .child(super::cpu::legend_value(label, format_bytes(bytes)))
}

/// Installed RAM over the last minutes, stacked: hardware reserved, in use, cache,
/// free. Hovering shows the values of the nearest sample.
fn history_panel(view: &MemoryView, cx: &mut Context<MemoryView>) -> Div {
    let history = view.data.read(cx).history();
    let history = &*history;
    let points = history.points();
    let Some(latest) = points.last() else {
        return panel().child(heading(tr::ram_usage()));
    };
    let values = |p: &MemoryUsePoint| chart_bands(p).map(|(_, _, bytes)| bytes);
    let colors = chart_bands(latest).map(|(_, color, _)| color);
    let max = points
        .iter()
        .map(|p| values(p).iter().sum::<u64>())
        .max()
        .unwrap_or(0);
    let runs = history
        .runs()
        .map(|run| {
            run.iter()
                .map(|p| StackedPoint {
                    age: latest.at.saturating_duration_since(p.at),
                    values: values(p),
                })
                .collect()
        })
        .collect();

    // One label per grid line, centred on it.
    let label_height = 16.;
    let y_labels = div()
        .flex_none()
        .relative()
        .w(px(Y_LABEL_WIDTH))
        .h(px(HISTORY_HEIGHT))
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .children((0..=GRID_DIVISIONS).map(|i| {
            let fraction = i as f32 / GRID_DIVISIONS as f32;
            let bytes = (max as f64 * f64::from(fraction)) as u64;
            div()
                .absolute()
                .right_0()
                .top(px(HISTORY_HEIGHT * (1. - fraction) - label_height / 2.))
                .line_height(px(label_height))
                .whitespace_nowrap()
                .child(if i == 0 {
                    "0".to_owned()
                } else {
                    format_bytes(bytes)
                })
        }));

    let hovered = view
        .chart_mouse
        .and_then(|mouse| view.sample_at(history, mouse))
        .and_then(|at| points.iter().find(|p| p.at == at));
    let chart = div()
        .id("memory-chart")
        .relative()
        .w_full()
        .h(px(HISTORY_HEIGHT))
        .on_mouse_move(cx.listener(|view, event: &MouseMoveEvent, _, cx| {
            // Re-render only when a different sample comes under the mouse.
            let history = view.data.read(cx).history();
            let before = view
                .chart_mouse
                .and_then(|mouse| view.sample_at(&history, mouse));
            view.chart_mouse = Some(event.position);
            if view.sample_at(&history, event.position) != before {
                cx.notify();
            }
        }))
        .on_hover(cx.listener(|view, hovered: &bool, _, cx| {
            if !*hovered && view.chart_mouse.take().is_some() {
                cx.notify();
            }
        }))
        .child(stacked_area(runs, colors, max, CHART_PER_PX, view.chart_bounds.clone()).size_full())
        .when_some(hovered, |chart, p| {
            let age = latest.at.saturating_duration_since(p.at);
            let from_right = age.as_secs_f32() / CHART_PER_PX.as_secs_f32();
            chart
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right(px(from_right))
                        .w(px(1.))
                        .bg(rgb(theme::text())),
                )
                .child(chart_tooltip(p, from_right, view.chart_bounds.width()))
        });

    panel()
        // The legend repeats figures shown elsewhere, so in a narrow window it is
        // dropped rather than wrapped: it wraps to a second line, which is clipped.
        .child(
            div()
                .flex()
                .flex_wrap()
                .items_baseline()
                .gap_x_6()
                .h(px(HEADER_HEIGHT))
                .line_height(px(HEADER_HEIGHT))
                .overflow_hidden()
                .child(div().flex_1().child(heading(tr::ram_usage())))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_baseline()
                        .gap_x_6()
                        .children(BAND_ORDER.map(|i| band_entry(chart_bands(latest)[i]))),
                ),
        )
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

/// Values of the hovered sample, beside its marker `from_right` pixels from the
/// chart's right edge: on the left, unless the chart is known to have more room on
/// the right.
fn chart_tooltip(p: &MemoryUsePoint, from_right: f32, chart_width: Option<Pixels>) -> Div {
    let time = power::local_time().earlier_by(Instant::now().saturating_duration_since(p.at));
    let tooltip = div()
        .absolute()
        .top_1()
        .flex()
        .flex_col()
        .gap_1()
        .px_2()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::panel()))
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::text_muted()))
                .child(time.with_millis()),
        )
        .children(BAND_ORDER.map(|i| band_entry(chart_bands(p)[i])));
    match chart_width.map(f32::from) {
        Some(width) if from_right > width / 2. => tooltip.left(px(width - from_right)).ml_2(),
        _ => tooltip.right(px(from_right)).mr_2(),
    }
}

fn physical_panel(
    c: &MemoryCounters,
    groups: &[Group; 3],
    total: u64,
    legend_toggle: Stateful<Div>,
    legend_expanded: bool,
    picker: &Picker,
) -> Div {
    let hardware_reserved = c
        .installed
        .map(|i| tr::reserved_amount(format_bytes(i.saturating_sub(c.total))))
        .unwrap_or_default();

    // Brackets above the bar name each group and mark where it ends. Bar segments
    // are laid out within their group, so both rows share the groups' proportions.
    let groups_shown = || groups.iter().filter(|g| g.bytes() > 0);
    let brackets = div().flex().gap(px(2.)).children(groups_shown().map(|g| {
        let fraction = g.bytes() as f32 / total as f32;
        // The outer box takes exactly the group's share, like the bar segment below
        // it. Padding and border sit on an inner box: on the sized box they would
        // set a minimum width, widening a small group (Free) and shifting the rest.
        div()
            .w(relative(fraction))
            .min_w(px(0.))
            .h(px(20.))
            .overflow_hidden()
            .child(
                div()
                    .size_full()
                    .px_1()
                    .pt_0p5()
                    .border_t_1()
                    .border_l_1()
                    .border_r_1()
                    .border_color(rgb(theme::text_muted()))
                    .child(bracket_label(g, total).size_full()),
            )
    }));

    let bar = div()
        .flex()
        .gap(px(2.))
        .h(px(32.))
        .children(groups_shown().map(|g| {
            let group_bytes = g.bytes() as f32;
            div()
                .flex()
                .gap(px(2.))
                .h_full()
                .min_w(px(0.))
                .w(relative(group_bytes / total as f32))
                .children(g.categories.iter().filter(|cat| cat.bytes > 0).map(|cat| {
                    // What the legend says, for when it is collapsed.
                    let tip = tr::ram_chart_tip(
                        cat.label,
                        format_bytes(cat.bytes),
                        pct(cat.bytes, total),
                        &cat.description,
                    );
                    let share = format!("({:.1}%)", pct(cat.bytes, total));
                    div()
                        .id(cat.label)
                        .h_full()
                        .w(relative(cat.bytes as f32 / group_bytes))
                        .rounded(px(4.))
                        .bg(rgb(cat.color))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.85))
                        .when(picker.is_selected(cat.kind), |d| {
                            d.border_2().border_color(rgb(theme::text()))
                        })
                        .tooltip(tooltip::text(tip))
                        .on_click(picker.on_click(cat.kind))
                        .child(
                            segment_label(cat.label, format_bytes(cat.bytes), share, cat.color)
                                .size_full(),
                        )
                }))
        }));

    // Entries in bar order, wrapping as the width needs; the brackets show the groups.
    let legend = div()
        .flex()
        .flex_wrap()
        .gap_x_6()
        .gap_y_2()
        .text_xs()
        .children(
            groups
                .iter()
                .flat_map(|g| g.categories.iter())
                .map(|cat| legend_entry(cat, picker)),
        );

    panel()
        .child(
            // The toggle has no text baseline, so the row centres; heading and
            // subtitle share a baseline within it.
            div()
                .flex()
                .items_center()
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .gap_3()
                        .items_baseline()
                        // Installed RAM; usable when firmware does not report it.
                        .child(heading(format!(
                            "RAM {}",
                            format_bytes(c.installed.unwrap_or(c.total))
                        )))
                        .child(muted(tr::usable_hardware_reserved(
                            &hardware_reserved,
                            format_bytes(c.total),
                        ))),
                )
                .child(legend_toggle),
        )
        .child(div().flex().flex_col().gap_1().child(brackets).child(bar))
        .when(legend_expanded, |d| d.child(legend))
}

/// Chevron in the corner of the physical memory panel that shows or hides its legend.
fn legend_toggle(expanded: bool, cx: &mut Context<MemoryView>) -> Stateful<Div> {
    div()
        .id("legend-toggle")
        .flex_none()
        .size(px(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_md()
        .cursor_pointer()
        .hover(|s| s.bg(rgb(theme::chrome())))
        .tooltip(tooltip::text(if expanded {
            tr::hide_legend()
        } else {
            tr::show_legend()
        }))
        .on_click(cx.listener(|view, _, _, cx| {
            view.legend_expanded = !view.legend_expanded;
            cx.notify();
        }))
        .child(
            svg()
                .path(if expanded {
                    CHEVRON_DOWN_ICON
                } else {
                    CHEVRON_RIGHT_ICON
                })
                .size(px(12.))
                .text_color(rgb(theme::text_muted())),
        )
}

/// One styled piece of a label: parts are joined with spaces.
struct Part {
    text: String,
    bold: bool,
    color: u32,
}

fn part(text: impl Into<String>, bold: bool, color: u32) -> Part {
    Part {
        text: text.into(),
        bold,
        color,
    }
}

/// Label in a bar segment, styled like a legend entry: the category in a light tint
/// of the segment's colour, its size in bold white, its share tinted. Parts are
/// dropped while it does not fit: the category first, then the share.
fn segment_label(category: &'static str, size: String, share: String, bg: u32) -> Canvas<()> {
    // The light palette's neutral segments (free memory) are too light for white.
    let (light, white) = if theme::is_light(bg) {
        (theme::text_muted(), theme::text())
    } else {
        (theme::tint(bg, LABEL_TINT), theme::ON_SERIES)
    };
    fitted_label(
        vec![
            vec![
                part(category, false, light),
                part(size.clone(), true, white),
                part(share.clone(), false, light),
            ],
            vec![part(size.clone(), true, white), part(share, false, light)],
            vec![part(size, true, white)],
        ],
        true,
        SEGMENT_LABEL_PADDING,
    )
}

/// Label of a group's bracket: "In use 20.6 GB (65.4%) – held by …". Parts are
/// dropped from the right while it does not fit, down to the group's name; without
/// room for that, nothing.
fn bracket_label(g: &Group, total: u64) -> Canvas<()> {
    let mut full = vec![
        part(g.label, true, theme::text()),
        part(format_bytes(g.bytes()), true, theme::text()),
        part(
            format!("({:.1}%)", pct(g.bytes(), total)),
            false,
            theme::text_muted(),
        ),
    ];
    if !g.description.is_empty() {
        full.push(part(
            format!("– {}", g.description),
            false,
            theme::text_muted(),
        ));
    }
    let candidates = (1..=full.len())
        .rev()
        .map(|n| {
            full[..n]
                .iter()
                .map(|p| part(p.text.clone(), p.bold, p.color))
                .collect()
        })
        .collect();
    fitted_label(candidates, false, 0.)
}

/// The first of `candidates` that fits the element's width less `padding` on each
/// side, centred or at the left; nothing if none fits. Drawn at paint time, when
/// the width is known.
fn fitted_label(candidates: Vec<Vec<Part>>, centred: bool, padding: f32) -> Canvas<()> {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            let font_size = rems(0.75).to_pixels(window.rem_size());
            let regular = window.text_style().font();
            let bold = Font {
                weight: FontWeight::SEMIBOLD,
                ..regular.clone()
            };
            let room = bounds.size.width - px(2. * padding);
            for parts in &candidates {
                let mut text = String::new();
                let mut runs = Vec::new();
                for (i, p) in parts.iter().enumerate() {
                    // The space before a part takes that part's style.
                    let piece = if i == 0 {
                        p.text.clone()
                    } else {
                        format!(" {}", p.text)
                    };
                    runs.push(TextRun {
                        len: piece.len(),
                        font: if p.bold {
                            bold.clone()
                        } else {
                            regular.clone()
                        },
                        color: rgb(p.color).into(),
                        background_color: None,
                        underline: None,
                        strikethrough: None,
                    });
                    text.push_str(&piece);
                }
                let line = window
                    .text_system()
                    .shape_line(text.into(), font_size, &runs, None);
                if line.width() > room {
                    continue;
                }
                let x = if centred {
                    bounds.left() + (bounds.size.width - line.width()) / 2.
                } else {
                    bounds.left() + px(padding)
                };
                // A line as tall as the element centres the text vertically.
                if let Err(err) = line.paint(
                    point(x, bounds.top()),
                    bounds.size.height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                ) {
                    tracing::warn!("painting a label failed: {err:#}");
                }
                return;
            }
        },
    )
}

/// A legend entry; clicking it shows or hides the category's box, like its bar
/// segment. The padding keeps the highlight off the text; the negative margin keeps
/// entries where they were without it.
fn legend_entry(cat: &Category, picker: &Picker) -> Stateful<Div> {
    div()
        .id(("legend", cat.kind as usize))
        .flex()
        .items_center()
        .gap_2()
        .px_1p5()
        .py_0p5()
        .mx(px(-6.))
        .my(px(-2.))
        .rounded_md()
        .cursor_pointer()
        .whitespace_nowrap()
        .hover(|s| s.bg(rgb(theme::chrome())))
        .when(picker.is_selected(cat.kind), |d| {
            d.bg(rgb(theme::selected()))
        })
        .on_click(picker.on_click(cat.kind))
        .child(swatch(cat.color))
        .child(div().text_color(rgb(theme::text_muted())).child(cat.label))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format_bytes(cat.bytes)),
        )
}

/// Details of the category picked in the bar or legend, shown under the bar.
fn category_box(snap: &MemorySnapshot, cat: &Category, total: u64, picker: &Picker) -> Div {
    let c = &snap.counters;
    let items = detail_items(snap, cat.kind);
    panel()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(swatch(cat.color))
                .child(heading(cat.label))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format_bytes(cat.bytes)),
                )
                .child(muted(tr::usable_ram_percent(pct(cat.bytes, total)))),
        )
        .child(muted(explanation(cat.kind)))
        .when(cat.kind == Kind::Compression, |d| {
            d.child(compression_details(c))
        })
        .when(cat.kind == Kind::Modified, |d| d.child(modified_details(c)))
        .when(!items.is_empty(), |d| {
            d.child(detail_list(
                items
                    .into_iter()
                    .map(|(label, bytes)| (label, format_bytes(bytes))),
            ))
        })
        .when(cat.kind == Kind::Shared, |d| {
            d.child(kernel_in_shared(c.kernel_extras, picker))
        })
        .when(cat.kind == Kind::Kernel, |d| {
            d.child(
                div()
                    .flex()
                    .gap_4()
                    .child(picker.open_pools())
                    .child(picker.open_drivers()),
            )
        })
}

/// Parts of a category's box, label and value, side by side as they fit.
fn detail_list(items: impl IntoIterator<Item = (String, String)>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .gap_x_10()
        .gap_y_1()
        .children(items.into_iter().map(|(label, value)| {
            div()
                .w(px(DETAIL_ITEM_WIDTH))
                .flex()
                .justify_between()
                .gap_3()
                .text_sm()
                .child(
                    div()
                        .min_w(px(0.))
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_color(rgb(theme::text_muted()))
                        .child(label),
                )
                .child(div().flex_none().child(value))
        }))
}

/// The kernel's memory in Shared & other: cheap estimates with every
/// snapshot, and the page database's exact figures when the user reads them
/// (about a second of CPU, so never on a schedule).
fn kernel_in_shared(extras: Option<KernelExtras>, picker: &Picker) -> Div {
    let exact = &picker.exact;
    let action = if exact.reading {
        muted(tr::reading_the_page_database()).into_any_element()
    } else if exact.elevated {
        picker.read_exact().into_any_element()
    } else {
        muted(tr::exact_figures_access()).into_any_element()
    };
    let read = exact.latest.as_ref().map(|(reading, at)| {
        let figures = match exact_rows(reading) {
            Ok(rows) => detail_list(
                rows.into_iter()
                    .map(|(label, bytes)| (label.to_owned(), format_bytes(bytes))),
            ),
            Err(why) => muted(tr::page_database_error(&why)),
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(muted(tr::exact_figures_at(at)))
            .child(figures)
    });
    div()
        .flex()
        .flex_col()
        .gap_2()
        .child(heading(tr::kernel_memory_in_it()))
        .children(extras.map(|e| detail_list(estimate_rows(e))))
        .child(muted(if extras.is_some() {
            tr::memory_estimates_note()
        } else {
            tr::kernel_pages_note()
        }))
        .child(div().flex().items_center().gap_4().child(action))
        .children(read)
}

/// The live estimates' rows.
fn estimate_rows(extras: KernelExtras) -> Vec<(String, String)> {
    vec![
        (
            tr::driver_locked().to_owned(),
            format!("≈{}", format_bytes(extras.driver_locked)),
        ),
        (
            tr::page_database().to_owned(),
            format_bytes(extras.page_database),
        ),
    ]
}

/// The exact rows from a page database reading, or why there are none.
fn exact_rows(reading: &Reading) -> Result<Vec<(&'static str, u64)>, String> {
    let memory = reading.as_ref().map_err(Clone::clone)?;
    let Some(pages) = &memory.pages else {
        return Err(memory
            .pages_missing
            .clone()
            .unwrap_or_else(|| tr::not_read_lower().into()));
    };
    let mut rows = vec![
        (tr::driver_locked(), pages.active(USE_DRIVER_LOCKED)),
        (tr::page_tables(), pages.active(USE_PAGE_TABLE)),
        (tr::kernel_stacks(), pages.active(USE_KERNEL_STACK)),
    ];
    let other = pages.other_active();
    if other > 0 {
        rows.push((tr::other_kernel_use(), other));
    }
    Ok(rows)
}

/// What a category holds, for its box.
fn explanation(kind: Kind) -> &'static str {
    match kind {
        Kind::Processes => tr::private_tip(),
        Kind::Shared => tr::shared_tip(),
        Kind::Kernel => tr::kernel_tip(),
        Kind::SystemCache => tr::file_cache_tip(),
        Kind::Standby => tr::standby_tip(),
        Kind::Free => tr::free_tip(),
        Kind::Compression => tr::compression_tip(),
        Kind::Graphics => tr::devices_tip(),
        Kind::Modified => tr::modified_tip(),
    }
}

/// The parts a category is made of, largest first where it has a natural order.
fn detail_items(snap: &MemorySnapshot, kind: Kind) -> Vec<(String, u64)> {
    let c = &snap.counters;
    match kind {
        Kind::Processes => {
            let apps = snap.applications();
            let mut items: Vec<(String, u64)> = apps
                .iter()
                .take(TOP_APPS)
                .map(|app| {
                    let label = if app.processes > 1 {
                        format!("{} ×{}", app.name, app.processes)
                    } else {
                        app.name.clone()
                    };
                    (label, app.private_working_set)
                })
                .collect();
            let rest = apps.len().saturating_sub(TOP_APPS);
            if rest > 0 {
                let rest_bytes = apps
                    .iter()
                    .skip(TOP_APPS)
                    .map(|a| a.private_working_set)
                    .sum();
                items.push((tr::more_programs(rest), rest_bytes));
            }
            items
        }
        Kind::Kernel => {
            let mut items = vec![
                (tr::paged_pool_resident().to_owned(), c.pool_paged_resident),
                (tr::non_paged_pool().to_owned(), c.pool_nonpaged),
                (tr::drivers().to_owned(), c.driver_resident),
                (tr::kernel_code().to_owned(), c.system_code_resident),
            ];
            let mut processes: Vec<_> = snap.kernel_processes.iter().collect();
            processes.sort_by_key(|p| std::cmp::Reverse(p.private_working_set));
            items.extend(
                processes
                    .into_iter()
                    .map(|p| (tr::process_private(&p.name), p.private_working_set)),
            );
            items
        }
        Kind::Standby => vec![
            (tr::core_priority_6_7().to_owned(), c.standby_core),
            (tr::normal_priority_4_5().to_owned(), c.standby_normal),
            (tr::reserve_priority_0_3().to_owned(), c.standby_reserve),
        ],
        _ => Vec::new(),
    }
}

/// What the compression store holds, under its box's header (which gives its size).
fn compression_details(c: &MemoryCounters) -> Div {
    let color = theme::SERIES[3];
    let details = div().flex().flex_col().gap_3();
    // Contents unknown or the store is empty: only its size is known.
    let (Some(stats), Some(not_in_ram), Some(in_ram)) = (
        c.compression,
        c.compression_not_in_ram(),
        c.compression_in_ram(),
    ) else {
        return details.child(muted(tr::store_unreadable()));
    };

    let figure = |label: &'static str, value: String, color: u32| {
        div().flex().flex_col().child(muted(label)).child(
            div()
                .text_xl()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(color))
                .child(value),
        )
    };
    // Both bars share one scale: all data in the store, uncompressed.
    let scale = stats.data_compressed.max(1) as f32;
    let in_ram_part = c.compression_store.min(stats.compressed_size);
    let bar = |parts: Vec<(u64, u32, f32)>| {
        div()
            .flex()
            .gap(px(2.))
            .h(px(10.))
            .children(
                parts
                    .into_iter()
                    .filter(|p| p.0 > 0)
                    .map(|(bytes, color, alpha)| {
                        div()
                            .h_full()
                            .w(relative(bytes as f32 / scale))
                            .rounded(px(3.))
                            .bg(gpui::Rgba {
                                a: alpha,
                                ..rgb(color)
                            })
                    }),
            )
    };
    let bar_label = |left: String, right: String| {
        div()
            .flex()
            .justify_between()
            .text_xs()
            .text_color(rgb(theme::text_muted()))
            .child(left)
            .child(div().text_color(rgb(theme::text())).child(right))
    };

    details
        .child(
            div()
                .flex()
                .gap_6()
                .child(figure(
                    tr::data_held_in_ram(),
                    format!("≈{}", format_bytes(in_ram.data)),
                    theme::text(),
                ))
                .child(figure(
                    tr::ram_used(),
                    format_bytes(c.compression_store),
                    theme::text(),
                ))
                .child(figure(
                    tr::saved(),
                    format!("≈{}", format_bytes(in_ram.saved)),
                    theme::good(),
                ))
                .child(figure(
                    tr::ratio(),
                    format!("{:.1} : 1", in_ram.ratio),
                    theme::text(),
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(bar_label(
                    tr::store_uncompressed().into(),
                    format_bytes(stats.data_compressed),
                ))
                .child(bar(vec![(stats.data_compressed, color, 0.35)]))
                .child(bar_label(
                    tr::store_split().into(),
                    format!(
                        "{} · {}",
                        format_bytes(in_ram_part),
                        format_bytes(not_in_ram)
                    ),
                ))
                .child(bar(vec![
                    (in_ram_part, color, 1.0),
                    (not_in_ram, theme::track(), 1.0),
                ])),
        )
        .child(muted(tr::store_estimate_note()))
}

/// How fast modified pages are saved, under the Modified box's header (which gives
/// how many wait).
fn modified_details(c: &MemoryCounters) -> Div {
    let written = c
        .bytes_written_per_sec
        .map(|b| format!("{}/s", format_bytes(b as u64)))
        .unwrap_or_else(|| "–".into());
    div()
        .w(px(DETAIL_ITEM_WIDTH))
        .child(kv(tr::written_to_disk(), written))
}

fn commit_panel(snap: &MemorySnapshot) -> Div {
    let c = &snap.counters;
    let fraction = c.commit_total as f32 / c.commit_limit.max(1) as f32;
    let no_page_file = c.no_page_file();
    let page_file = match c.page_file {
        _ if no_page_file => None,
        Some(pf) => Some(
            div()
                .flex()
                .flex_col()
                .gap_3()
                .child(kv(
                    tr::page_file_in_use(),
                    tr::part_of_total(format_bytes(pf.in_use), format_bytes(pf.size)),
                ))
                .child(kv(tr::page_file_peak(), format_bytes(pf.peak))),
        ),
        None => Some(kv(
            tr::page_file_approx(),
            format_bytes(c.commit_limit.saturating_sub(c.total)),
        )),
    };
    panel()
        .child(heading(tr::commit()))
        .child(muted(if no_page_file {
            tr::promise_ram_only()
        } else {
            tr::promise_with_page_file()
        }))
        .child(
            div()
                .h(px(6.))
                .rounded(px(3.))
                .bg(rgb(theme::track()))
                .child(
                    div()
                        .h_full()
                        .w(relative(fraction))
                        .rounded(px(3.))
                        .bg(rgb(theme::SERIES[6])),
                ),
        )
        .child(kv(tr::committed(), format_bytes(c.commit_total)))
        .child(kv(tr::limit(), format_bytes(c.commit_limit)))
        .child(kv(tr::peak(), format_bytes(c.commit_peak)))
        .children(page_file)
        .child(muted(tr::commit_note()))
}

fn pct(part: u64, total: u64) -> f64 {
    part as f64 * 100.0 / total.max(1) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shows(c: &MemoryCounters, kind: Kind) -> bool {
        groups(&MemoryBreakdown::default(), c)
            .iter()
            .flat_map(|g| &g.categories)
            .any(|cat| cat.kind == kind)
    }

    #[test]
    fn the_compression_store_is_shown_only_where_compression_is_on() {
        let mut c = MemoryCounters::default();
        assert!(!shows(&c, Kind::Compression));
        c.compression_enabled = true;
        assert!(shows(&c, Kind::Compression));
    }

    #[test]
    fn gpu_and_npu_memory_is_shown_only_where_windows_reports_it() {
        let mut c = MemoryCounters::default();
        assert!(!shows(&c, Kind::Graphics));
        c.graphics = Some(0);
        assert!(shows(&c, Kind::Graphics));
    }

    fn reading(pages: Option<rwpi_data::model::kernel::KernelPages>) -> Reading {
        Ok(rwpi_data::model::kernel::KernelMemory {
            pages_missing: pages.is_none().then(|| "needs administrator rights".into()),
            pages,
            ..Default::default()
        })
    }

    /// The page database's rows: page tables, kernel stacks and driver locked,
    /// and the unnamed uses only when they hold pages.
    #[test]
    fn exact_rows_come_from_the_page_database() {
        use rwpi_data::model::kernel::{KernelPages, UsePages};
        let uses = |list: &[(u8, u64)]| {
            list.iter()
                .map(|&(page_use, active)| UsePages {
                    page_use,
                    active,
                    ..Default::default()
                })
                .collect()
        };
        let pages = KernelPages {
            uses: uses(&[
                (USE_PAGE_TABLE, 300),
                (USE_KERNEL_STACK, 70),
                (USE_DRIVER_LOCKED, 600),
            ]),
            ..Default::default()
        };
        assert_eq!(
            exact_rows(&reading(Some(pages.clone()))),
            Ok(vec![
                ("Driver locked", 600),
                ("Page tables", 300),
                ("Kernel stacks", 70),
            ])
        );
        let with_other = KernelPages {
            uses: uses(&[(USE_PAGE_TABLE, 300), (12, 20), (13, 2)]),
            ..pages
        };
        assert_eq!(
            exact_rows(&reading(Some(with_other))).expect("rows").last(),
            Some(&("Other kernel use", 22))
        );
    }

    #[test]
    fn exact_rows_say_why_there_are_none() {
        assert_eq!(
            exact_rows(&reading(None)),
            Err("needs administrator rights".into())
        );
        assert_eq!(exact_rows(&Err("lost".into())), Err("lost".into()));
    }

    /// The estimates are marked as such; the page database's size is not an
    /// estimate.
    #[test]
    fn estimates_are_marked() {
        let rows = estimate_rows(KernelExtras {
            driver_locked: 1 << 30,
            page_database: 1 << 29,
        });
        assert!(rows[0].1.starts_with('≈'), "{rows:?}");
        assert!(!rows[1].1.starts_with('≈'), "{rows:?}");
    }
}
