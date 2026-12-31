//! One look for Applications, Network › Ports, and RAM › Pools and Drivers, on
//! gpui-component's `DataTable`: no borders or stripes, the first column frozen,
//! header labels small and muted (the sorted one in the text colour, with ▾ or
//! ▴), cells padding themselves, draggable dividers, and one
//! column taking the width the others leave. Sorting is the view's: a click on
//! a header sorts by it (amounts largest first, text A to Z), again reverses.

pub mod highlight;
mod picker;
pub use picker::Picker;

use std::sync::Arc;

use gpui::{
    canvas, div, prelude::*, px, rgb, AnyElement, App, Context, Div, Edges, Entity, Focusable,
    FontWeight, IntoElement, Pixels, SharedString, Stateful, WeakEntity, Window,
};
use gpui_component::menu::{ContextMenuExt, PopupMenu, PopupMenuItem};
use gpui_component::table::{
    Column as TableColumn, DataTable, TableDelegate, TableEvent, TableState,
};

use crate::{
    components::{tooltip, widgets::Figure},
    i18n as tr, theme,
};

pub fn refresh_stamp(
    schedule: crate::provider::Schedule,
    battery: bool,
    narrow: bool,
    updated_at: Option<rwpi_data::collectors::power::ClockTime>,
) -> Div {
    use crate::provider::Schedule;
    let (schedule, full) = match schedule {
        Schedule::Every(interval) if interval.as_secs() >= 60 => {
            let minutes = interval.as_secs() / 60;
            (tr::every_minutes(minutes), tr::refresh_minutes(minutes))
        }
        Schedule::Every(interval) => {
            let seconds = interval.as_secs();
            (tr::every_seconds(seconds), tr::refresh_seconds(seconds))
        }
        Schedule::Manual if battery => ("manual".into(), tr::battery_manual_refresh().into()),
        Schedule::Manual => ("manual".into(), tr::manual_refresh().into()),
    };
    let chip = if battery && !narrow {
        tr::on_battery_schedule(&schedule)
    } else {
        schedule
    };
    let updated = updated_at.map(|t| {
        if narrow {
            t.to_string()
        } else {
            tr::updated_at(t)
        }
    });
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(rgb(theme::text_muted()))
        .child(
            div()
                .id("refresh-schedule")
                .flex()
                .items_center()
                .gap_1p5()
                .px_2()
                .py_0p5()
                .rounded_md()
                .border_1()
                .border_color(rgb(theme::border()))
                .tooltip(tooltip::text(full))
                .when(battery, |d| {
                    d.child(div().size(px(6.)).rounded_sm().bg(rgb(theme::warning())))
                })
                .child(chip),
        )
        .children(updated)
}

pub fn frame() -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .rounded_lg()
        .border_1()
        .border_color(rgb(theme::border()))
        .bg(rgb(theme::panel()))
        .overflow_hidden()
}

pub fn body(content: impl IntoElement, picker: Option<Div>) -> Div {
    div()
        .flex_1()
        .min_h(px(0.))
        .flex()
        .border_t_1()
        .border_color(rgb(theme::border()))
        .child(content)
        .children(picker)
}

/// A table state set up the shared way: the view selects and sorts.
pub fn state<D: TableDelegate>(state: TableState<D>) -> TableState<D> {
    state
        .row_selectable(false)
        .col_selectable(false)
        .col_resizable(false)
        .col_movable(false)
        .sortable(false)
}

/// The table element.
pub fn table<D: TableDelegate>(state: &Entity<TableState<D>>) -> DataTable<D> {
    DataTable::new(state).bordered(false).stripe(false)
}

/// A column: `width` wide, right-aligned for amounts; the first one stays in
/// view when the table scrolls sideways.
pub fn column(
    key: impl Into<SharedString>,
    label: &'static str,
    width: f32,
    right: bool,
    first: bool,
) -> TableColumn {
    let column = TableColumn::new(key, label)
        .width(px(width))
        // The cells pad themselves.
        .paddings(Edges::all(px(0.)))
        .resizable(false)
        .movable(false)
        .selectable(false);
    let column = if right { column.text_right() } else { column };
    if first {
        column.fixed_left()
    } else {
        column
    }
}

/// A header cell, its label lined up with the cells under it: `sorted` is
/// `Some(descending)` for the column sorted by. The caller adds the click.
pub fn header(
    col_ix: usize,
    label: impl Into<SharedString>,
    right: bool,
    sorted: Option<bool>,
) -> Stateful<Div> {
    let arrow = match sorted {
        Some(true) => " ▾",
        Some(false) => " ▴",
        None => "",
    };
    // The table leaves room for a sort icon on the right of every header (it
    // draws none here), as wide as the cells' own right padding.
    div()
        .id(("sort", col_ix))
        .size_full()
        .pl_2()
        .when(!right, |d| d.pr_2())
        .flex()
        .items_center()
        .when(right, |d| d.justify_end())
        .text_xs()
        .text_color(rgb(if sorted.is_some() {
            theme::text()
        } else {
            theme::text_muted()
        }))
        // Translated headings may be longer than the numeric column beneath
        // them. Keep the sort arrow visible and the full label available.
        .child(div().min_w(px(0.)).truncate().child(label.into()))
        .child(div().flex_none().child(arrow))
}

pub const TOTALS_HEIGHT: Pixels = px(40.);

pub fn total_cell(cell: AnyElement) -> Div {
    div()
        .text_sm()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(rgb(theme::text()))
        .line_height(px(18.))
        .child(cell)
}

/// The same layout for list headings and the Applications drag preview.
pub struct Heading {
    pub index: usize,
    pub label: &'static str,
    pub right: bool,
    pub sorted: Option<bool>,
    pub width: Pixels,
    pub inline: bool,
}

impl Heading {
    pub fn content(&self, total: Option<AnyElement>, sortable: bool) -> Stateful<Div> {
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
        let caption = self::header(self.index, self.label, self.right, self.sorted)
            .when(sortable, |d| {
                d.group_hover("heading", |s| s.text_color(rgb(theme::text())))
            });
        let Some(total) = total else {
            return header.child(caption);
        };
        // Extend the body's padded cell through DataTable's sort icon space.
        let total = total_cell(total).mr(-px(8.)).min_w(px(0.));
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

/// A sortable header: [`header`] with the pointer and hover of a button.
pub fn sortable(header: Stateful<Div>) -> Stateful<Div> {
    header
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(theme::text())))
}

/// A cell filling the table's cell: text left-aligned, amounts right-aligned.
pub fn cell(text: impl Into<SharedString>, right: bool) -> Div {
    cell_content(text.into(), right)
}

pub fn cell_content(content: impl IntoElement, right: bool) -> Div {
    div()
        .size_full()
        .min_w(px(0.))
        .px_2()
        .flex()
        .items_center()
        .when(right, |d| d.justify_end())
        .child(div().min_w(px(0.)).truncate().child(content))
}

/// What the table shows without rows.
pub fn empty(text: impl Into<SharedString>) -> Div {
    div()
        .size_full()
        .flex()
        .justify_center()
        .pt_6()
        .text_sm()
        .text_color(rgb(theme::text_muted()))
        .child(text.into())
}

/// The width of the column that takes what the `others` leave of the table's
/// `table` width (its border and a pixel of rounding off), at least `min`.
pub fn fill_width(table: f32, others: f32, min: f32) -> f32 {
    (table - others - 3.).max(min)
}

/// Records in the view the width its parent was laid out at, and re-renders
/// the view when it changed (the columns depend on it). Place it in a
/// `relative` box around the table.
pub fn measure<V: 'static>(
    view: WeakEntity<V>,
    slot: fn(&mut V) -> &mut Pixels,
) -> impl IntoElement {
    canvas(
        move |bounds, _, cx| {
            let changed = view
                .update(cx, |view, _| {
                    let width = slot(view);
                    let changed = *width != bounds.size.width;
                    *width = bounds.size.width;
                    changed
                })
                .unwrap_or(false);
            // GPUI drops a notify made while the window draws (it does not
            // mark the window dirty), so the frame with the new width would
            // wait for some other redraw: a reading, the mouse. Deferred, it
            // runs once the draw is done and schedules the next frame.
            if changed {
                let view = view.clone();
                cx.defer(move |cx| {
                    let _ = view.update(cx, |_, cx| cx.notify());
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

/// A column of a [`ListTable`]: how it is labelled, laid out, sorted and drawn.
pub trait ListColumn: Copy + PartialEq + 'static {
    type Row: 'static;
    type Filter: Default + 'static;

    fn matches(row: &Self::Row, filter: &Self::Filter) -> bool;

    fn label(self) -> &'static str;
    fn icon(self) -> &'static str;
    fn width(self) -> f32;
    /// Amounts: right-aligned, and sorted largest first on a first click.
    fn right(self) -> bool;
    fn text(self, row: &Self::Row) -> String;
    fn leading_width(self) -> f32 {
        0.
    }
    fn tooltip(self) -> Option<&'static str> {
        None
    }
    /// The order of two rows by this column, ascending.
    fn compare(self, a: &Self::Row, b: &Self::Row) -> std::cmp::Ordering;
    /// Keep expanded detail rows next to their parent after sorting either way.
    fn arrange_rows(_all: &[Self::Row], _sorted: &mut Vec<usize>) {}
    /// The cell and optional hover text. The table manages tooltip visibility.
    fn cell(self, row: &Self::Row, filter: &Self::Filter) -> (Div, Option<String>);
}

type DecorateRow<R> = Box<dyn Fn(Stateful<Div>, &R, &mut App) -> Stateful<Div>>;
type RowMenu<R> = Box<dyn Fn(PopupMenu, &R, &App) -> PopupMenu>;
type SortRequest = Box<dyn Fn(&mut App)>;

/// A table of rows the view hands over whole, filtered and sorted here.
pub struct ListTable<C: ListColumn> {
    all: Arc<Vec<C::Row>>,
    /// Indices into `all` of the listed rows, in the shown order.
    rows: Vec<usize>,
    columns: Vec<C>,
    available: Vec<C>,
    hidden: Vec<C>,
    order: Vec<C>,
    widths: Vec<(C, f32)>,
    totals: Vec<Figure<C>>,
    /// The column sorted by, and whether descending.
    sort: (C, bool),
    /// Large snapshots can prepare the visible indices on a worker.
    sort_request: Option<SortRequest>,
    /// The column taking the width the others leave, and its least width.
    fill: Option<(C, f32)>,
    /// The table's width, as laid out.
    width: f32,
    filter: C::Filter,
    decorate: Option<DecorateRow<C::Row>>,
    menu: Option<RowMenu<C::Row>>,
    menu_focus: Option<gpui::FocusHandle>,
    /// Message to show when the filter excludes every row.
    no_matches: fn() -> &'static str,
}

impl<C: ListColumn> ListTable<C> {
    pub fn new(sort: (C, bool), fill: Option<(C, f32)>, no_matches: fn() -> &'static str) -> Self {
        Self {
            all: Arc::default(),
            rows: Vec::new(),
            columns: Vec::new(),
            available: Vec::new(),
            hidden: Vec::new(),
            order: Vec::new(),
            widths: Vec::new(),
            totals: Vec::new(),
            sort,
            sort_request: None,
            fill,
            width: 0.,
            filter: C::Filter::default(),
            decorate: None,
            menu: None,
            menu_focus: None,
            no_matches,
        }
    }

    /// Attach selection and click handling to the current row, independent of sort order.
    pub fn decorate_rows(
        &mut self,
        decorate: impl Fn(Stateful<Div>, &C::Row, &mut App) -> Stateful<Div> + 'static,
    ) {
        self.decorate = Some(Box::new(decorate));
    }

    fn menu_open(&self, window: &Window) -> bool {
        self.menu_focus
            .as_ref()
            .is_some_and(|f| f.is_focused(window))
    }

    pub fn row_menu(&mut self, menu: impl Fn(PopupMenu, &C::Row, &App) -> PopupMenu + 'static) {
        self.menu = Some(Box::new(menu));
    }

    pub fn set_totals(&mut self, totals: Vec<Figure<C>>) {
        self.totals = totals;
    }

    pub fn show_column(&mut self, col: C, visible: bool) -> bool {
        if self.hidden.contains(&col) != visible || (!visible && self.columns.len() == 1) {
            return false;
        }
        if visible {
            self.hidden.retain(|&c| c != col);
        } else {
            self.hidden.push(col);
        }
        self.sync_columns()
    }

    fn sync_columns(&mut self) -> bool {
        let mut columns = self.available.clone();
        if !self.order.is_empty() {
            columns.sort_by_key(|c| self.order.iter().position(|v| v == c).unwrap_or(usize::MAX));
        }
        columns.retain(|c| !self.hidden.contains(c));
        // A reading with fewer privileges can remove all chosen columns.
        if columns.is_empty() {
            if let Some(&first) = self.available.first() {
                self.hidden.retain(|&c| c != first);
                columns.push(first);
            }
        }
        if !columns.contains(&self.sort.0) {
            if let Some(&first) = columns.first() {
                self.sort = (first, first.right());
                self.update_rows();
            }
        }
        let changed = columns != self.columns;
        self.columns = columns;
        changed
    }

    /// Keep visibility, order and widths across samples, including when
    /// Windows starts or stops reporting a privileged column.
    pub fn set_rows(&mut self, all: Arc<Vec<C::Row>>, available: Vec<C>) -> bool {
        self.all = all;
        self.update_rows();
        if self.available == available {
            return false;
        }
        self.available = available;
        self.sync_columns()
    }

    fn resize(&mut self, widths: &[Pixels]) {
        for (&col, &width) in self.columns.iter().zip(widths) {
            let width = f32::from(width);
            if (self.width_of(col) - width).abs() >= 1. {
                self.widths.retain(|&(c, _)| c != col);
                self.widths.push((col, width));
                // Only the dragged column changes. The filling column
                // then takes what its neighbours leave.
                break;
            }
        }
    }

    fn reorder(&mut self, from: usize, to: usize) {
        if from == 0 || to == 0 || from >= self.columns.len() || to >= self.columns.len() {
            return;
        }
        let col = self.columns.remove(from);
        self.columns.insert(to, col);
        // Preserve the positions of hidden columns when moving a visible one.
        let mut order = self.available.clone();
        order.sort_by_key(|c| self.order.iter().position(|v| v == c).unwrap_or(usize::MAX));
        let mut visible = self.columns.iter();
        for slot in &mut order {
            if !self.hidden.contains(slot) {
                if let Some(&col) = visible.next() {
                    *slot = col;
                }
            }
        }
        self.order = order;
    }

    /// Filtering and drawing use the same query, including after a refresh.
    pub fn set_filter(&mut self, filter: C::Filter) {
        self.filter = filter;
        self.update_rows();
    }

    /// Takes in the table's width; whether the filling column's width changed.
    pub fn set_width(&mut self, width: Pixels) -> bool {
        let width = f32::from(width);
        let changed = self.fill.is_some() && width != self.width;
        self.width = width;
        changed
    }

    /// Refresh a column that does not affect filtering. Only re-sort if needed.
    pub fn update_items(&mut self, column: C, update: impl FnMut(&mut C::Row))
    where
        C::Row: Clone,
    {
        Arc::make_mut(&mut self.all).iter_mut().for_each(update);
        if self.sort.0 == column {
            self.update_rows();
        }
    }

    pub fn all(&self) -> &[C::Row] {
        &self.all
    }

    /// The listed rows, in the shown order.
    pub fn listed(&self) -> impl ExactSizeIterator<Item = &C::Row> {
        self.rows.iter().map(|&i| &self.all[i])
    }

    pub fn columns(&self) -> &[C] {
        &self.columns
    }

    pub fn sort(&self) -> (C, bool) {
        self.sort
    }

    /// Delegate header clicks to the view. It also handles sort changes
    /// caused by hiding the sorted column.
    pub fn on_sort_request(&mut self, request: impl Fn(&mut App) + 'static) {
        self.sort_request = Some(Box::new(request));
    }

    pub fn set_prepared(&mut self, all: Arc<Vec<C::Row>>, rows: Vec<usize>, filter: C::Filter) {
        self.all = all;
        self.rows = rows;
        self.filter = filter;
    }

    /// A click on column `col_ix`'s header: sorts by it (amounts largest
    /// first, text A to Z); again, the other way.
    pub fn sort_clicked(&mut self, col_ix: usize) {
        let Some(&col) = self.columns.get(col_ix) else {
            return;
        };
        self.sort = match self.sort {
            (sorted, descending) if sorted == col => (col, !descending),
            _ => (col, col.right()),
        };
        self.update_rows();
    }

    fn update_rows(&mut self) {
        if self.sort_request.is_some() {
            return;
        }
        let all = &self.all;
        let mut rows: Vec<usize> = (0..all.len())
            .filter(|&i| C::matches(&all[i], &self.filter))
            .collect();
        let (col, descending) = self.sort;
        rows.sort_by(|&a, &b| {
            let order = col.compare(&all[a], &all[b]);
            if descending {
                order.reverse()
            } else {
                order
            }
        });
        C::arrange_rows(all, &mut rows);
        self.rows = rows;
    }

    // The identifying column carries a row count, not a sum of the
    // values in that column (especially important for port numbers).
    fn header_value(&self, figure: &Figure<C>) -> String {
        if self.available.first() == Some(&figure.column) {
            let mut count = format!("{} · {}", figure.label, figure.value);
            if let Some(of) = &figure.of {
                count.push(' ');
                count.push_str(of);
            }
            count
        } else {
            figure.value.clone()
        }
    }

    fn preferred(&self, col: C) -> Option<f32> {
        self.widths
            .iter()
            .find(|&&(c, _)| c == col)
            .map(|&(_, w)| w)
    }

    pub fn width_of(&self, col: C) -> f32 {
        if let Some(width) = self.preferred(col) {
            return width;
        }
        match self.fill {
            Some((fill, min)) if fill == col => {
                let others: f32 = self
                    .columns
                    .iter()
                    .filter(|&&c| c != fill)
                    .map(|&c| self.preferred(c).unwrap_or_else(|| c.width()))
                    .sum();
                fill_width(self.width, others, min)
            }
            _ => col.width(),
        }
    }
}

pub fn list<C: ListColumn, V: 'static>(
    delegate: ListTable<C>,
    window: &mut Window,
    cx: &mut Context<V>,
) -> Entity<TableState<ListTable<C>>> {
    let table = cx.new(|cx| {
        state(TableState::new(delegate, window, cx))
            .col_resizable(true)
            .col_movable(true)
    });
    cx.subscribe(&table, |_, table, event: &TableEvent, cx| {
        table.update(cx, |table, cx| {
            match event {
                TableEvent::ColumnWidthsChanged(widths) => table.delegate_mut().resize(widths),
                TableEvent::MoveColumn(from, to) => table.delegate_mut().reorder(*from, *to),
                _ => return,
            }
            table.refresh(cx);
        });
    })
    .detach();
    table
}

impl<C: ListColumn> TableDelegate for ListTable<C> {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> TableColumn {
        let col = self.columns[col_ix];
        column(
            col.label(),
            col.label(),
            self.width_of(col),
            col.right(),
            col_ix == 0,
        )
        .resizable(true)
        .movable(col_ix != 0)
        .min_width(px(48.))
        .max_width(px(1600.))
    }

    fn fit_column(
        &mut self,
        index: usize,
        window: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let col = *self.columns.get(index)?;
        let measure = |text: String, size: f32| {
            let run = window.text_style().to_run(text.len());
            window
                .text_system()
                .shape_line(text.into(), window.rem_size() * size, &[run], None)
                .width
        };
        let header = measure(format!("{} ▾", col.label()), 0.75) + px(8.);
        let total = self
            .totals
            .iter()
            .find(|v| v.column == col)
            .map(|v| measure(self.header_value(v), 0.875) + px(4.))
            .unwrap_or_default();
        // Shaping every filename in a large snapshot would block the UI.
        let stride = if self.sort_request.is_some() {
            self.rows.len().div_ceil(512).max(1)
        } else {
            1
        };
        let width = self
            .listed()
            .step_by(stride)
            .map(|r| measure(col.text(r), 0.875) + px(col.leading_width()))
            .fold(header.max(total), Pixels::max);
        Some(width + window.rem_size() + px(2.))
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let col = self.columns[col_ix];
        let sorted = (self.sort.0 == col).then_some(self.sort.1);
        let mut help = tooltip::Header::new(col.label(), col.tooltip(), col.icon());
        let total = self.totals.iter().find(|f| f.column == col).map(|f| {
            let mut detail = f.detail();
            // Keep system comparisons available without the elevated columns.
            if col_ix == 0 {
                for missing in self
                    .totals
                    .iter()
                    .filter(|v| !self.available.contains(&v.column))
                {
                    detail.push_str("\n\n");
                    detail.push_str(&missing.detail());
                }
            }
            help.total = Some(detail.into());
            cell(self.header_value(f), col.right()).into_any_element()
        });
        let width = self.width_of(col);
        let heading = Heading {
            index: col_ix,
            label: col.label(),
            right: col.right(),
            sorted,
            width: px(width),
            inline: col_ix == 0 && !col.right() && width >= 220.,
        };
        let table = cx.weak_entity();
        let defaults = self.widths.is_empty() && self.order.is_empty();
        sortable(heading.content(total, true))
            .w_auto()
            .flex_1()
            .mr(-px(8.))
            // Removing the builder also clears an already visible or pending tip.
            .when(!self.menu_open(window), |d| d.tooltip(help.builder()))
            .on_click(cx.listener(move |table, _, _, cx| {
                table.delegate_mut().sort_clicked(col_ix);
                if let Some(request) = &table.delegate().sort_request {
                    request(cx);
                }
                cx.notify();
            }))
            .context_menu(move |menu, _, cx| {
                let _ = table.update(cx, |table, cx| {
                    table.delegate_mut().menu_focus = Some(menu.focus_handle(cx));
                    cx.notify();
                });
                let table = table.clone();
                menu.item(
                    PopupMenuItem::new(tr::reset_column_layout())
                        .disabled(defaults)
                        .on_click(move |_, _, cx| {
                            let _ = table.update(cx, |table, cx| {
                                let list = table.delegate_mut();
                                list.widths.clear();
                                list.order.clear();
                                list.sync_columns();
                                table.refresh(cx);
                            });
                        }),
                )
            })
            .occlude(true)
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        match (&self.menu, self.rows.get(row_ix)) {
            (Some(build), Some(&i)) => {
                self.menu_focus = Some(menu.focus_handle(cx));
                cx.notify();
                build(menu, &self.all[i], cx)
            }
            _ => menu,
        }
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let row = div().id(("row", row_ix));
        match (&self.decorate, self.rows.get(row_ix)) {
            (Some(decorate), Some(&i)) => decorate(row, &self.all[i], cx),
            _ => row,
        }
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        window: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let (cell, tip) = match (self.rows.get(row_ix), self.columns.get(col_ix)) {
            (Some(&i), Some(&col)) => col.cell(&self.all[i], &self.filter),
            _ => (div(), None),
        };
        // Omitting the builder clears both pending and visible GPUI tooltips.
        cell.id(("list-cell", row_ix * 32 + col_ix))
            .when_some(tip.filter(|_| !self.menu_open(window)), |d, text| {
                d.tooltip(tooltip::text(text))
            })
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        empty(if self.all.is_empty() {
            tr::nothing_to_list()
        } else {
            (self.no_matches)()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_filling_column_takes_the_rest_but_not_less_than_its_minimum() {
        assert_eq!(fill_width(1000., 500., 220.), 497.);
        assert_eq!(fill_width(600., 500., 220.), 220.);
    }
}
