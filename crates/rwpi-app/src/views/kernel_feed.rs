//! The kernel's memory as RAM › Pools and RAM › Drivers get it: one reading
//! from the kernel memory worker (`KernelData`), which they share. It is
//! read when one of them is first shown and on their refresh buttons, never
//! on a schedule: reading the drivers' files takes a second the first time,
//! and the physical page database (elevated) a second every time. With it, a
//! RAM snapshot taken at the same refresh, so the pages can set their sums
//! against the System view's Kernel & drivers figures.

use crate::i18n as tr;
use std::sync::Arc;

use gpui::{div, prelude::*, rgb, App, Context, Div, Entity};
use gpui_component::{button::Button, Icon, Sizable as _};
use rwpi_data::collectors::power::ClockTime;
use rwpi_data::model::kernel::KernelMemory;
use rwpi_data::model::memory::MemorySnapshot;

use crate::{
    assets::REFRESH_ICON,
    provider::{worker::Demand, DataProvider, KernelData, MemoryData, Schedule},
    theme,
};

pub struct KernelFeed {
    data: Entity<KernelData>,
    ram: Entity<MemoryData>,
    /// Held while the page is shown.
    demand: Option<Demand>,
    /// A RAM snapshot with each reading (~5 ms), held while the page is shown.
    ram_demand: Option<Demand>,
    /// The pass of the reading shown.
    seen: u64,
    /// The latest reading, or why it could not be read.
    pub memory: Option<Arc<Result<KernelMemory, String>>>,
    /// When it arrived.
    pub read_at: Option<ClockTime>,
    /// A refresh was asked for and has not arrived yet.
    refreshing: bool,
}

impl KernelFeed {
    /// A feed of `DataProvider`'s kernel memory; the view calls
    /// [`take`](Self::take) when that changes.
    pub fn new<V: 'static>(
        cx: &mut Context<V>,
        on_change: impl Fn(&mut V, &mut Context<V>) + 'static,
    ) -> Self {
        let provider = DataProvider::global(cx);
        let (data, ram) = (provider.kernel.clone(), provider.memory.clone());
        let on_change = std::rc::Rc::new(on_change);
        let changed = on_change.clone();
        cx.observe(&data, move |view, _, cx| changed(view, cx))
            .detach();
        cx.observe(&ram, move |view, _, cx| on_change(view, cx))
            .detach();
        let mut feed = Self {
            data,
            ram,
            demand: None,
            ram_demand: None,
            seen: 0,
            memory: None,
            read_at: None,
            refreshing: false,
        };
        feed.take(cx);
        feed
    }

    /// Asks for the reading while the page is shown: once, when there is none
    /// yet.
    pub fn set_active(&mut self, active: bool, cx: &App) {
        if active && self.demand.is_none() {
            self.demand = Some(self.data.read(cx).demand(Schedule::Manual));
            // A fresh one: the latest may be from whenever the System view
            // was last shown.
            let ram = self.ram.read(cx).demand_snapshots(Schedule::Manual);
            ram.refresh();
            self.ram_demand = Some(ram);
        } else if !active {
            self.demand = None;
            self.ram_demand = None;
        }
    }

    /// Takes a newer reading than the one shown; whether there was one.
    pub fn take(&mut self, cx: &App) -> bool {
        let Some(part) = self.data.read(cx).latest() else {
            return false;
        };
        if part.seq <= self.seen {
            return false;
        }
        self.seen = part.seq;
        self.memory = Some(part.value.clone());
        self.read_at = Some(part.read_at);
        self.refreshing = false;
        true
    }

    /// The reading, if it could be made.
    pub fn kernel(&self) -> Option<&KernelMemory> {
        self.memory.as_deref().and_then(|m| m.as_ref().ok())
    }

    /// The latest RAM snapshot: the System view's figures.
    pub fn ram(&self, cx: &App) -> Option<Arc<MemorySnapshot>> {
        self.ram.read(cx).snapshot()
    }

    /// Why the latest reading could not be made.
    pub fn error(&self) -> Option<&str> {
        self.memory
            .as_deref()
            .and_then(|m| m.as_ref().err())
            .map(String::as_str)
    }

    fn refresh(&mut self) {
        if let Some(demand) = &self.demand {
            demand.refresh();
            self.refreshing = true;
        }
        if let Some(ram) = &self.ram_demand {
            ram.refresh();
        }
    }

    /// When the figures are from, and the refresh button.
    pub fn refresh_button<V: 'static>(
        &self,
        id: &'static str,
        cx: &mut Context<V>,
        feed: impl Fn(&mut V) -> &mut KernelFeed + 'static,
    ) -> Div {
        let busy = self.refreshing || (self.demand.is_some() && self.memory.is_none());
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap_2()
            .text_xs()
            .text_color(rgb(theme::text_muted()))
            .children(self.read_at.map(tr::read_at))
            .child(
                Button::new(id)
                    .outline()
                    .small()
                    .icon(Icon::empty().path(REFRESH_ICON))
                    .loading(busy)
                    .loading_icon(Icon::empty().path(REFRESH_ICON))
                    .tooltip(if busy {
                        tr::reading()
                    } else {
                        tr::read_again()
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let feed = feed(view);
                        if !feed.refreshing {
                            feed.refresh();
                            cx.notify();
                        }
                    })),
            )
    }
}
