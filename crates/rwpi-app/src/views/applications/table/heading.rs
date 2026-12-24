//! Choose a localized caption using the live width, including during a drag.

use gpui::{
    div, prelude::*, px, rems, rgb, AnyElement, App, Div, Entity, Focusable, FontWeight,
    WeakEntity, Window,
};
use gpui_component::{
    menu::{ContextMenuExt, PopupMenuItem},
    table::TableState,
};

use super::{drag, AppsTable, Column, Figure, TableCol};
use crate::{
    assets,
    components::{table, tooltip},
    i18n as tr, theme,
};
use rwpi_data::model::apps::AppKind;

#[derive(IntoElement)]
pub(super) struct Heading {
    pub table: Entity<TableState<AppsTable>>,
    pub index: usize,
}

pub(super) fn total_cell(cell: AnyElement) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::text()))
        .line_height(px(18.))
        .child(cell)
}

impl RenderOnce for Heading {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = self.table.read(cx);
        let delegate = state.delegate();
        let col = &delegate.columns[self.index];
        let sorted = col
            .sort
            .filter(|&c| c == delegate.sort.column)
            .map(|_| delegate.sort.descending);
        let width = state.col_width(self.index).unwrap_or(px(col.width));
        let measure = |text: &'static str| {
            let run = window.text_style().to_run(text.len());
            window
                .text_system()
                .shape_line(
                    text.into(),
                    rems(0.75).to_pixels(window.rem_size()),
                    &[run],
                    None,
                )
                .width
        };
        // DataTable reserves 8 px on the right. The header adds pl_2 and,
        // for left-aligned text, pr_2. Leave the arrow its full width.
        let mut available = width - px(8.) - window.rem_size() * if col.right { 0.5 } else { 1. };
        if let Some(descending) = sorted {
            available -= measure(if descending { " ▾" } else { " ▴" });
        }
        let view = delegate.view.clone();
        let period = view.upgrade().is_some_and(|v| v.read(cx).since_clear());
        let captions = col.captions(period);
        let label = choose(captions, |text| measure(text) <= available);
        let preview = Preview {
            table: self.table.downgrade(),
            key: col.key(),
            index: self.index,
            label,
            sorted,
            right: col.right,
            width,
            height: if delegate.show_totals {
                super::TOTALS_HEIGHT
            } else {
                gpui_component::Size::default().table_row_height()
            },
            inline: col.sort == Some(Column::Name) && available >= measure(label) + px(140.),
        };
        let total = delegate.totals.get(col.source).and_then(Option::as_ref);
        let header = preview
            .content(total, col.sort.is_some())
            .tooltip(col.help(captions[0], period, total).builder());
        let header = header.when_some(col.sort, |d, column| {
            table::sortable(d).on_click(move |_, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.table.focus_handle(cx).focus(window, cx);
                    view.sort_by(column, cx);
                });
            })
        });
        let view = delegate.view.clone();
        drag::source(header, &self.table, self.index, preview, cx)
            .context_menu(move |menu, _, cx| {
                let Some(entity) = view.upgrade() else {
                    return menu;
                };
                let current = entity.read(cx);
                let (processes, page, period) = (
                    current.processes,
                    current.preferences.active,
                    current.since_clear(),
                );
                let layout = current.preferences.layout(processes, page, period);
                let view = view.clone();
                menu.item(
                    PopupMenuItem::new(tr::reset_column_layout())
                        .disabled(!layout.has_widths())
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                if view.preferences.find(page).is_some() {
                                    view.preferences
                                        .update(|p| p.reset_layout(processes, page, period));
                                }
                                cx.notify();
                            });
                        }),
                )
            })
            .occlude(true)
    }
}

#[derive(Clone)]
pub(super) struct Preview {
    table: WeakEntity<TableState<AppsTable>>,
    key: &'static str,
    index: usize,
    label: &'static str,
    sorted: Option<bool>,
    right: bool,
    width: gpui::Pixels,
    height: gpui::Pixels,
    inline: bool,
}

impl Preview {
    fn content(&self, total: Option<&Figure>, sortable: bool) -> gpui::Stateful<Div> {
        // DataTable reserves 8 px for its sort icon. Include that space in
        // the hover target while keeping the caption aligned with the cells.
        let header = div()
            .id(("heading", self.index))
            .group("heading")
            .w(self.width)
            .h_full()
            .flex_none()
            .pr(px(8.))
            .flex();
        let caption = table::header(self.index, self.label, self.right, self.sorted)
            .when(sortable, |d| {
                d.group_hover("heading", |s| s.text_color(rgb(theme::text())))
            });
        let Some(total) = total else {
            return header.child(caption);
        };
        // Extend the body's padded cell through DataTable's sort icon space.
        let total = total_cell(total.clone().element(self.right))
            .mr(-px(8.))
            .min_w(px(0.));
        if self.inline {
            header
                .items_center()
                .child(caption.w_auto().flex_none().pr_0())
                .child(total.flex_1().h_full())
        } else {
            header
                .flex_col()
                .justify_center()
                .child(caption.h(px(16.)).line_height(px(16.)))
                .child(total.h(px(18.)))
        }
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        use gpui_component::ActiveTheme;
        let table = self.table.upgrade();
        let total = table.as_ref().and_then(|table| {
            let delegate = table.read(cx).delegate();
            current_total(&delegate.columns, &delegate.totals, self.key)
        });
        div()
            .w(self.width)
            .h(self.height)
            .bg(cx.theme().tokens.table_head)
            .shadow_md()
            .overflow_hidden()
            .whitespace_nowrap()
            .child(self.content(total, false))
    }
}

// Optional columns can appear or disappear during a drag. Resolve the
// original column by key against the same sample that supplied the totals.
fn current_total<'a>(
    columns: &[TableCol],
    totals: &'a [Option<Figure>],
    key: &str,
) -> Option<&'a Figure> {
    let column = columns.iter().find(|col| col.key() == key)?;
    totals.get(column.source)?.as_ref()
}

fn choose(labels: [&'static str; 3], fits: impl Fn(&'static str) -> bool) -> &'static str {
    labels
        .into_iter()
        .find(|&label| fits(label))
        .unwrap_or(labels[2])
}

impl TableCol {
    fn captions(&self, period: bool) -> [&'static str; 3] {
        use Column::*;
        let normal = self.label;
        let (wide, short) = match self.sort {
            Some(Processes) => (tr::processes(), "#"),
            Some(Pid) => (tr::pid_tip(), "PID"),
            Some(Threads) => (tr::threads_tip(), normal),
            Some(Handles) => (tr::handles_tip(), normal),
            Some(Freed) => (tr::ram_freed_if_closed(), "RAM"),
            Some(Commit) => (normal, tr::commit()),
            Some(MemoryTraffic) => (normal, if period { "≈ MB" } else { "≈ MB/s" }),
            Some(Shared) => (normal, tr::shared()),
            Some(Cpu) => (normal, "CPU"),
            Some(Kernel) => (normal, tr::kernel()),
            Some(Switches) if period => (tr::context_switches(), normal),
            Some(Switches) => (tr::context_switches_s(), tr::switch_s()),
            Some(Faults) if period => (tr::page_faults(), normal),
            Some(Faults) => (tr::page_faults_s(), normal),
            Some(Io) if period => (tr::i_o_operations(), normal),
            Some(Io) => (tr::i_o_operations_s(), normal),
            Some(Received) => (normal, "↓"),
            Some(Sent) => (normal, "↑"),
            Some(Network) => (tr::received_and_sent(), tr::network_short()),
            Some(Connections) => (tr::tcp_connections(), "TCP"),
            Some(Average) => (tr::average_rate(), tr::rate()),
            Some(Disk) => (tr::physical_disk_read_and_write(), normal),
            Some(FileIo) => (tr::file_io_read_write(), normal),
            Some(DiskRead | FileRead) => (normal, tr::read()),
            Some(DiskWrite | FileWrite) => (normal, tr::write()),
            Some(GpuEngine) => (tr::busiest_engine(), normal),
            Some(GpuDedicated) => (tr::dedicated_memory(), normal),
            Some(GpuMemory) => (tr::gpu_memory(), normal),
            Some(Gpu) if period => (tr::avg_gpu(), "GPU"),
            Some(Npu) if period => (tr::avg_npu(), "NPU"),
            Some(Power) if !period => (tr::windows_energy_estimate(), tr::power_short()),
            Some(PowerNetwork) => (normal, tr::network_short()),
            None => (tr::by_component(), normal),
            _ => (normal, normal),
        };
        [wide, normal, short]
    }

    fn help(&self, wide: &'static str, period: bool, total: Option<&Figure>) -> tooltip::Header {
        use Column::*;
        if self.sort == Some(Kind) {
            let mut help = tooltip::Header::new(self.label, None, self.icon());
            help.legend = Some(kind_legend);
            return help;
        }
        let explanation = self.tooltip.unwrap_or_else(|| match self.sort {
            Some(User) => tr::account_tip(),
            Some(Processes) => tr::processes_tip(),
            Some(Pid) => tr::pid_tip(),
            Some(Threads) => tr::threads_tip(),
            Some(Handles) => tr::handles_tip(),
            Some(Private) => tr::pages_only_one_process_uses(),
            Some(Shared) => tr::shared_pages(),
            Some(Total) => tr::ram_used(),
            Some(Commit) => tr::commit_tip(),
            Some(Kernel) => tr::kernel_time_tip(),
            Some(Switches | Faults | Io | CpuTime) => tr::since_clear(),
            Some(Received | Sent) => tr::period_traffic_tip(),
            Some(DiskRead | DiskWrite) if period => tr::period_disk_tip(),
            Some(DiskRead | DiskWrite) => tr::disk_tip(),
            Some(FileRead | FileWrite) if period => tr::period_file_tip(),
            Some(FileRead | FileWrite) => tr::file_tip(),
            Some(GpuEngine) if period => tr::gpu_average_tip(),
            Some(GpuEngine) => tr::gpu_tip(),
            None => tr::bars_tip(),
            _ => wide,
        });
        let title = if wide == explanation {
            self.label
        } else {
            wide
        };
        let mut help = tooltip::Header::new(title, Some(explanation), self.icon());
        if let Some(Figure::Text { tip, .. }) = total {
            help.total = *tip;
        }
        help
    }

    fn icon(&self) -> &'static str {
        use Column::*;
        match self.sort {
            Some(User) => assets::USER_ICON,
            Some(Kind) => assets::OVERVIEW_ICON,
            Some(Name) => assets::APPLICATIONS_ICON,
            Some(Pid) => assets::PID_ICON,
            Some(Processes) => assets::PROCESSES_ICON,
            Some(Freed | Private | Shared | Total | Commit | RamChange | DeviceMemory) => {
                assets::MEMORY_ICON
            }
            Some(Cpu | CpuTime | Kernel | PowerCpu) => assets::CPU_ICON,
            Some(Threads) => assets::THREADS_ICON,
            Some(Handles) => assets::HANDLES_ICON,
            Some(Switches) => assets::SWITCHES_ICON,
            Some(Faults | HardFaults) => assets::FAULTS_ICON,
            Some(Io) => assets::IO_ICON,
            Some(Started) => assets::STARTED_ICON,
            Some(Exited) => assets::EXITED_ICON,
            Some(CacheMisses | MemoryTraffic) => assets::CACHE_MISSES_ICON,
            Some(
                Network | Received | Sent | LoopbackReceived | LoopbackSent | Average | Connections
                | Listening | Udp | PowerNetwork,
            ) => assets::NETWORK_ICON,
            Some(Disk | DiskRead | DiskWrite | FileIo | FileRead | FileWrite | PowerDisk) => {
                assets::DISK_ICON
            }
            Some(
                Gpu | GpuEngine | GpuTime | GpuDedicated | GpuShared | GpuMemory | GpuAllocated
                | GpuPinned | GpuVramOnly | PowerGpu,
            ) => assets::GPU_ICON,
            Some(Npu | NpuMemory | NpuTime | PowerNpu) => assets::NPU_ICON,
            Some(PowerDisplay) => assets::DISPLAY_ICON,
            Some(Power | PowerOther) => assets::POWER_ICON,
            None => assets::BARS_ICON,
        }
    }
}

fn kind_legend() -> Div {
    use AppKind::*;
    div().flex().flex_col().gap_1().children(
        [Application, Service, Windows, Kernel]
            .into_iter()
            .map(|kind| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when(tr::rtl(), |d| d.flex_row_reverse())
                    .child(super::super::kind_tile(kind, 20.))
                    .child(tr::application_kind(kind))
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_help_includes_only_the_visible_totals_note() {
        use crate::views::applications::cell;

        let col = TableCol::new(Some(Column::Freed), "RAM", 104., Some("Per entry"));
        let ram = cell("21 GB").tip("Split shared pages fairly");
        let help = col.help("RAM freed if closed", false, Some(&ram));
        assert_eq!(help.title, "RAM freed if closed");
        assert_eq!(help.explanation, Some("Per entry"));
        assert_eq!(help.icon, assets::MEMORY_ICON);
        assert_eq!(help.total, Some("Split shared pages fairly"));
        assert_eq!(col.help("RAM freed if closed", false, None).total, None);
        assert_eq!(
            col.help("RAM freed if closed", false, Some(&cell("–")))
                .total,
            None
        );
    }

    #[test]
    fn type_has_a_legend_and_plain_captions_are_not_repeated() {
        let kind = TableCol::new(Some(Column::Kind), "Type", 64., None);
        let help = kind.help("Type", false, None);
        assert_eq!(help.icon, assets::OVERVIEW_ICON);
        assert!(help.legend.is_some());
        assert!(help.explanation.is_none());
        let gpu = TableCol::new(Some(Column::Gpu), "GPU", 88., None);
        assert!(gpu.help("GPU", false, None).explanation.is_none());
    }

    #[test]
    fn preview_follows_new_samples_even_when_the_column_moves() {
        use crate::views::applications::cell;

        let mut cpu = TableCol::new(Some(Column::Cpu), "CPU", 104., None);
        let disk = TableCol::new(Some(Column::Disk), "Disk", 104., None);
        let first = [Some(cell("0.75"))];
        let next = [None, Some(cell("1.20"))];
        let value = |columns: &[TableCol], totals: &[Option<Figure>]| match current_total(
            columns, totals, "Cpu",
        ) {
            Some(Figure::Text { value, .. }) => Some(value.clone()),
            _ => None,
        };
        assert_eq!(
            value(std::slice::from_ref(&cpu), &first).as_deref(),
            Some("0.75")
        );
        cpu.source = 1;
        assert_eq!(
            value(&[disk.clone(), cpu.clone()], &next).as_deref(),
            Some("1.20")
        );
        assert_eq!(value(&[cpu], &[]), None);
        assert_eq!(value(&[disk], &first), None);
    }

    #[test]
    fn prefers_the_most_descriptive_caption_that_fits() {
        let captions = ["TCP connections", "TCP conn.", "TCP"];
        let at = |width| choose(captions, |s| s.len() <= width);
        assert_eq!(at(15), "TCP connections");
        assert_eq!(at(9), "TCP conn.");
        assert_eq!(at(8), "TCP");
        assert_eq!(at(1), "TCP");
    }
}
