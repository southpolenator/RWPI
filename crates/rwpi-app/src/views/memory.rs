//! System memory view: where physical RAM goes.

use std::sync::mpsc::TryRecvError;
use std::time::Duration;

use gpui::{
    div, prelude::*, px, relative, rgb, Context, Div, FontWeight, SharedString, Task, Window,
};
use rwpi_core::memory::{format_bytes, MemoryBreakdown, MemorySnapshot};

use crate::{sampler, theme};

const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// How often the UI checks for new samples; well below the sample interval so
/// updates appear promptly.
const POLL_INTERVAL: Duration = Duration::from_millis(200);
/// Applications listed under "Programs (private)" before the rest are summarized.
const TOP_APPS: usize = 8;

pub struct MemoryView {
    latest: Option<MemorySnapshot>,
    _poll: Task<()>,
}

impl MemoryView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let rx = sampler::spawn_memory_sampler(SAMPLE_INTERVAL);
        let poll = cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            let mut newest = None;
            loop {
                match rx.try_recv() {
                    Ok(snapshot) => newest = Some(snapshot),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if let Some(snapshot) = newest {
                let updated = this.update(cx, |view, cx| {
                    view.latest = Some(snapshot);
                    cx.notify();
                });
                if updated.is_err() {
                    return;
                }
            }
        });
        Self {
            latest: None,
            _poll: poll,
        }
    }
}

/// A slice of physical memory as shown in the bar and the table.
struct Category {
    label: &'static str,
    color: u32,
    bytes: u64,
}

fn categories(b: &MemoryBreakdown) -> [Category; 7] {
    let s = theme::SERIES;
    [
        Category {
            label: "Programs (private)",
            color: s[0],
            bytes: b.process_private,
        },
        Category {
            label: "Shared & other",
            color: s[1],
            bytes: b.shared_and_other,
        },
        Category {
            label: "Kernel",
            color: s[2],
            bytes: b.kernel,
        },
        Category {
            label: "Compression store",
            color: s[3],
            bytes: b.compression_store,
        },
        Category {
            label: "Modified",
            color: s[4],
            bytes: b.modified,
        },
        Category {
            label: "Standby cache",
            color: s[5],
            bytes: b.standby,
        },
        Category {
            label: "Free",
            color: theme::TRACK,
            bytes: b.free,
        },
    ]
}

impl Render for MemoryView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.latest {
            Some(snapshot) => render_snapshot(snapshot).into_any_element(),
            None => div()
                .text_color(rgb(theme::TEXT_MUTED))
                .child("Collecting memory data…")
                .into_any_element(),
        };
        div()
            .id("memory-view")
            .size_full()
            .overflow_y_scroll()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Memory"),
            )
            .child(content)
    }
}

fn render_snapshot(snap: &MemorySnapshot) -> Div {
    let c = &snap.counters;
    let b = snap.breakdown();
    let cats = categories(&b);
    let total = c.total.max(1);

    let hardware_reserved = c
        .installed
        .map(|i| {
            format!(
                " · {} hardware reserved",
                format_bytes(i.saturating_sub(c.total))
            )
        })
        .unwrap_or_default();
    let page_reads = c
        .page_reads_per_sec
        .map(|r| format!("{r:.0} /s"))
        .unwrap_or_else(|| "–".into());

    let tiles = div()
        .flex()
        .gap_3()
        .child(tile(
            "In use",
            format_bytes(b.in_use()),
            format!(
                "{:.0}% of {}",
                pct(b.in_use(), total),
                format_bytes(c.total)
            ),
        ))
        .child(tile(
            "Available",
            format_bytes(b.available()),
            format!(
                "free {} + standby cache {}",
                format_bytes(b.free),
                format_bytes(b.standby)
            ),
        ))
        .child(tile(
            "Committed",
            format_bytes(c.commit_total),
            format!("of {} limit", format_bytes(c.commit_limit)),
        ))
        .child(tile(
            "Compressed",
            format_bytes(c.compression_store),
            "compression store in RAM".into(),
        ))
        .child(tile(
            "Page reads",
            page_reads,
            "hard faults read from disk".into(),
        ));

    let bar =
        div()
            .flex()
            .gap(px(2.))
            .h(px(32.))
            .children(cats.iter().filter(|cat| cat.bytes > 0).map(|cat| {
                div()
                    .h_full()
                    .w(relative(cat.bytes as f32 / total as f32))
                    .rounded(px(4.))
                    .bg(rgb(cat.color))
            }));
    let legend = div()
        .flex()
        .flex_wrap()
        .gap_x_5()
        .gap_y_1()
        .text_xs()
        .children(cats.iter().map(|cat| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(swatch(cat.color))
                .child(div().text_color(rgb(theme::TEXT_MUTED)).child(cat.label))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format_bytes(cat.bytes)),
                )
        }));
    let physical = panel()
        .child(
            div()
                .flex()
                .gap_3()
                .items_baseline()
                .child(heading("Physical memory"))
                .child(muted(format!(
                    "{} usable{hardware_reserved}",
                    format_bytes(c.total)
                ))),
        )
        .child(bar)
        .child(legend);

    div()
        .flex()
        .flex_col()
        .gap_4()
        .child(tiles)
        .child(physical)
        .child(
            div()
                .flex()
                .gap_4()
                .items_start()
                .child(breakdown_table(snap, &cats, total))
                .child(
                    div()
                        .w(px(320.))
                        .flex_none()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .child(commit_panel(snap))
                        .child(notes_panel()),
                ),
        )
}

fn breakdown_table(snap: &MemorySnapshot, cats: &[Category; 7], total: u64) -> Div {
    let c = &snap.counters;
    let apps = snap.applications();

    let mut rows: Vec<Div> = vec![table_header()];
    for (i, cat) in cats.iter().enumerate() {
        rows.push(category_row(cat, total));
        match i {
            0 => {
                for app in apps.iter().take(TOP_APPS) {
                    let label = if app.processes > 1 {
                        format!("{} ×{}", app.name, app.processes)
                    } else {
                        app.name.clone()
                    };
                    rows.push(child_row(label, app.private_working_set));
                }
                let rest = apps.len().saturating_sub(TOP_APPS);
                if rest > 0 {
                    let rest_bytes = apps
                        .iter()
                        .skip(TOP_APPS)
                        .map(|a| a.private_working_set)
                        .sum();
                    rows.push(child_row(format!("{rest} more applications"), rest_bytes));
                }
            }
            2 => {
                rows.push(child_row("Paged pool (resident)", c.pool_paged_resident));
                rows.push(child_row("Non-paged pool", c.pool_nonpaged));
                rows.push(child_row(
                    "System file cache (active)",
                    c.system_cache_resident,
                ));
                rows.push(child_row("Drivers", c.driver_resident));
                rows.push(child_row("System code", c.system_code_resident));
            }
            5 => {
                rows.push(child_row("Core (priority 6–7)", c.standby_core));
                rows.push(child_row("Normal (priority 4–5)", c.standby_normal));
                rows.push(child_row("Reserve (priority 0–3)", c.standby_reserve));
            }
            _ => {}
        }
    }

    panel()
        .flex_1()
        .min_w(px(0.))
        .child(heading("Breakdown"))
        .child(div().flex().flex_col().children(rows))
}

fn table_header() -> Div {
    div()
        .flex()
        .py_1()
        .border_b_1()
        .border_color(rgb(theme::BORDER))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(div().flex_1().child("Category"))
        .child(div().w(px(90.)).flex().justify_end().child("Size"))
        .child(div().w(px(60.)).flex().justify_end().child("Share"))
        .child(div().w(px(160.)).ml_4())
}

fn category_row(cat: &Category, total: u64) -> Div {
    let fraction = cat.bytes as f32 / total as f32;
    div()
        .flex()
        .items_center()
        .py_1p5()
        .border_b_1()
        .border_color(rgb(theme::BORDER))
        .text_sm()
        .child(
            div()
                .flex_1()
                .flex()
                .items_center()
                .gap_2()
                .child(swatch(cat.color))
                .child(cat.label),
        )
        .child(
            div()
                .w(px(90.))
                .flex()
                .justify_end()
                .child(format_bytes(cat.bytes)),
        )
        .child(
            div()
                .w(px(60.))
                .flex()
                .justify_end()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(format!("{:.0}%", fraction * 100.0)),
        )
        .child(
            div().w(px(160.)).ml_4().h(px(8.)).child(
                div()
                    .h_full()
                    .w(relative(fraction))
                    .rounded(px(2.))
                    .bg(rgb(cat.color)),
            ),
        )
}

fn child_row(label: impl Into<SharedString>, bytes: u64) -> Div {
    div()
        .flex()
        .py_0p5()
        .pl(px(26.))
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(div().flex_1().child(label.into()))
        .child(
            div()
                .w(px(90.))
                .flex()
                .justify_end()
                .child(format_bytes(bytes)),
        )
        .child(div().w(px(60.)))
        .child(div().w(px(160.)).ml_4())
}

fn commit_panel(snap: &MemorySnapshot) -> Div {
    let c = &snap.counters;
    let fraction = c.commit_total as f32 / c.commit_limit.max(1) as f32;
    let paging_file = c.commit_limit.saturating_sub(c.total);
    panel()
        .child(heading("Commit"))
        .child(muted("Memory promised to programs (RAM + page file)"))
        .child(
            div().h(px(6.)).rounded(px(3.)).bg(rgb(theme::TRACK)).child(
                div()
                    .h_full()
                    .w(relative(fraction))
                    .rounded(px(3.))
                    .bg(rgb(theme::SERIES[6])),
            ),
        )
        .child(kv("Committed", format_bytes(c.commit_total)))
        .child(kv("Limit", format_bytes(c.commit_limit)))
        .child(kv("Page file (approx.)", format_bytes(paging_file)))
        .child(kv("Peak", format_bytes(c.commit_peak)))
}

fn notes_panel() -> Div {
    panel()
        .child(heading("About the categories"))
        .child(muted(
            "Programs (private): pages only one process uses (sum of private working sets).",
        ))
        .child(muted(
            "Shared & other: everything else in use – shared DLL/EXE code, mapped files, \
             page tables, driver-locked memory (e.g. virtual machines).",
        ))
        .child(muted(
            "Standby cache: file data kept in RAM; handed to programs instantly when needed.",
        ))
}

fn tile(label: &'static str, value: String, detail: String) -> Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .p_3()
        .rounded_lg()
        .bg(rgb(theme::PANEL))
        .border_1()
        .border_color(rgb(theme::BORDER))
        .child(muted(label))
        .child(
            div()
                .text_2xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(value),
        )
        .child(
            div()
                .text_xs()
                .text_color(rgb(theme::TEXT_MUTED))
                .child(detail),
        )
}

fn panel() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(rgb(theme::PANEL))
        .border_1()
        .border_color(rgb(theme::BORDER))
}

fn heading(text: &'static str) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_xs()
        .text_color(rgb(theme::TEXT_MUTED))
        .child(text.into())
}

fn kv(key: &'static str, value: String) -> Div {
    div()
        .flex()
        .justify_between()
        .text_sm()
        .child(div().text_color(rgb(theme::TEXT_MUTED)).child(key))
        .child(value)
}

fn swatch(color: u32) -> Div {
    div()
        .size(px(10.))
        .flex_none()
        .rounded(px(3.))
        .bg(rgb(color))
}

fn pct(part: u64, total: u64) -> f64 {
    part as f64 * 100.0 / total.max(1) as f64
}
