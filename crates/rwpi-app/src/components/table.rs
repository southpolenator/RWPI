//! One look for every table (Applications' pages, RAM › Pools and Drivers), on
//! gpui-component's `DataTable`: no borders or stripes, the first column frozen,
//! header labels small and muted (the sorted one in the text colour, with ▾ or
//! ▴), cells padding themselves, columns neither resizable nor movable, and one
//! column taking the width the others leave. Sorting is the view's: a click on
//! a header sorts by it (amounts largest first, text A to Z), again reverses.

use std::sync::Arc;

use gpui::{
    canvas, div, prelude::*, px, rgb, AnyElement, App, Context, Div, Edges, Entity, IntoElement,
    Pixels, SharedString, Stateful, WeakEntity, Window,
};
use gpui_component::table::{Column as TableColumn, DataTable, TableDelegate, TableState};

use crate::{components::tooltip, i18n as tr, theme};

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
    label: &'static str,
    right: bool,
    sorted: Option<bool>,
    tip: Option<&'static str>,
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
        .when(!label.is_empty(), |d| {
            d.tooltip(tooltip::text(tip.map_or_else(
                || SharedString::from(label),
                |text| format!("{label}\n{text}").into(),
            )))
        })
        .child(div().min_w(px(0.)).truncate().child(label))
        .child(div().flex_none().child(arrow))
}

/// A sortable header: [`header`] with the pointer and hover of a button.
pub fn sortable(header: Stateful<Div>) -> Stateful<Div> {
    header
        .cursor_pointer()
        .hover(|s| s.text_color(rgb(theme::text())))
}

/// A cell filling the table's cell: text left-aligned, amounts right-aligned.
pub fn cell(text: impl Into<SharedString>, right: bool) -> Div {
    div()
        .size_full()
        .min_w(px(0.))
        .px_2()
        .flex()
        .items_center()
        .when(right, |d| d.justify_end())
        .child(div().min_w(px(0.)).truncate().child(text.into()))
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

    fn label(self) -> &'static str;
    fn width(self) -> f32;
    /// Amounts: right-aligned, and sorted largest first on a first click.
    fn right(self) -> bool;
    fn tooltip(self) -> Option<&'static str> {
        None
    }
    /// The order of two rows by this column, ascending.
    fn compare(self, a: &Self::Row, b: &Self::Row) -> std::cmp::Ordering;
    /// The cell of `row`; `id` is unique in the table (for tooltips).
    fn cell(self, row: &Self::Row, id: usize) -> AnyElement;
}

/// Whether a row is listed.
type Keep<R> = Box<dyn Fn(&R) -> bool>;

/// A table of rows the view hands over whole, filtered and sorted here: the
/// RAM pages' lists.
pub struct ListTable<C: ListColumn> {
    all: Arc<Vec<C::Row>>,
    /// Indices into `all` of the listed rows, in the shown order.
    rows: Vec<usize>,
    columns: Vec<C>,
    /// The column sorted by, and whether descending.
    sort: (C, bool),
    /// The column taking the width the others leave, and its least width.
    fill: Option<(C, f32)>,
    /// The table's width, as laid out.
    width: f32,
    keep: Keep<C::Row>,
    /// Message to show when the filter excludes every row.
    no_matches: fn() -> &'static str,
}

impl<C: ListColumn> ListTable<C> {
    pub fn new(sort: (C, bool), fill: Option<(C, f32)>, no_matches: fn() -> &'static str) -> Self {
        Self {
            all: Arc::default(),
            rows: Vec::new(),
            columns: Vec::new(),
            sort,
            fill,
            width: 0.,
            keep: Box::new(|_| true),
            no_matches,
        }
    }

    /// Lists `all` in `columns`; whether the columns changed, which needs the
    /// table to lay them out again.
    pub fn set_rows(&mut self, all: Arc<Vec<C::Row>>, columns: Vec<C>) -> bool {
        self.all = all;
        self.update_rows();
        let changed = columns != self.columns;
        self.columns = columns;
        changed
    }

    /// Lists only the rows `keep` keeps.
    pub fn set_filter(&mut self, keep: impl Fn(&C::Row) -> bool + 'static) {
        self.keep = Box::new(keep);
        self.update_rows();
    }

    /// Takes in the table's width; whether the filling column's width changed.
    pub fn set_width(&mut self, width: Pixels) -> bool {
        let width = f32::from(width);
        let changed = self.fill.is_some() && width != self.width;
        self.width = width;
        changed
    }

    pub fn all(&self) -> &[C::Row] {
        &self.all
    }

    /// The listed rows, in the shown order.
    pub fn listed(&self) -> impl Iterator<Item = &C::Row> {
        self.rows.iter().map(|&i| &self.all[i])
    }

    #[cfg(test)]
    pub fn columns(&self) -> &[C] {
        &self.columns
    }

    #[cfg(test)]
    pub fn sort(&self) -> (C, bool) {
        self.sort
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
        let all = &self.all;
        let mut rows: Vec<usize> = (0..all.len()).filter(|&i| (self.keep)(&all[i])).collect();
        let (col, descending) = self.sort;
        rows.sort_by(|&a, &b| {
            let order = col.compare(&all[a], &all[b]);
            if descending {
                order.reverse()
            } else {
                order
            }
        });
        self.rows = rows;
    }

    pub fn width_of(&self, col: C) -> f32 {
        match self.fill {
            Some((fill, min)) if fill == col => {
                let others: f32 = self
                    .columns
                    .iter()
                    .filter(|&&c| c != fill)
                    .map(|c| c.width())
                    .sum();
                fill_width(self.width, others, min)
            }
            _ => col.width(),
        }
    }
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
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let col = self.columns[col_ix];
        let sorted = (self.sort.0 == col).then_some(self.sort.1);
        sortable(header(
            col_ix,
            col.label(),
            col.right(),
            sorted,
            col.tooltip(),
        ))
        .on_click(cx.listener(move |table, _, _, cx| {
            table.delegate_mut().sort_clicked(col_ix);
            table.refresh(cx);
        }))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        match (self.rows.get(row_ix), self.columns.get(col_ix)) {
            (Some(&i), Some(&col)) => col.cell(&self.all[i], row_ix * 32 + col_ix),
            _ => div().into_any_element(),
        }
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
