//! Choose a localized caption using the live width, including during a drag.

use gpui::{prelude::*, px, rems, App, Entity, Focusable, SharedString, Window};
use gpui_component::table::TableState;

use super::{AppsTable, Column, TableCol};
use crate::{components::table, i18n as tr};

#[derive(IntoElement)]
pub(super) struct Heading {
    pub table: Entity<TableState<AppsTable>>,
    pub index: usize,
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
        table::header(
            self.index,
            label,
            col.right,
            sorted,
            col.help(captions[0], period),
        )
        .when_some(col.sort, |d, column| {
            table::sortable(d).on_click(move |_, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.table.focus_handle(cx).focus(window, cx);
                    view.sort_by(column, cx);
                });
            })
        })
    }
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

    fn help(&self, wide: &'static str, period: bool) -> SharedString {
        use Column::*;
        if self.sort == Some(Kind) {
            return format!(
                "{}\n{} · {} · {} · {}",
                self.label,
                tr::app_kind(),
                tr::service_kind(),
                tr::component_kind(),
                tr::kernel_kind()
            )
            .into();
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
        format!("{title}\n{explanation}").into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
