//! The applications table on gpui-component's `DataTable`: a frozen Name
//! column, header and rows scrolling together sideways, only the rows in view
//! built. Each page still builds a whole row at once (`RowCells`); the table
//! asks for a row when it lays it out and then takes its cells one by one.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, rgb, AnyElement, App, Context, Div, ParentElement, SharedString, Stateful,
    WeakEntity, Window,
};
use gpui_component::table::{Column as TableColumn, TableDelegate, TableState};

use super::{ApplicationsView, Column, Sort, EXITED_OPACITY};
use crate::{components::tooltip, theme};

/// The cells of one row, in column order, and how the row looks.
pub(super) struct RowCells {
    cells: Vec<AnyElement>,
    /// Exited processes are listed a while longer, dimmed.
    dim: bool,
    /// The application a click on the row selects (or unselects).
    select: Option<String>,
    selected: bool,
}

impl RowCells {
    pub(super) fn new() -> Self {
        Self {
            cells: Vec::new(),
            dim: false,
            select: None,
            selected: false,
        }
    }

    pub(super) fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    /// A click selects the application with `key`; `selected` says whether it is.
    pub(super) fn selects(mut self, key: String, selected: bool) -> Self {
        self.select = Some(key);
        self.selected = selected;
        self
    }
}

impl ParentElement for RowCells {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.cells.extend(elements);
    }
}

impl FluentBuilder for RowCells {}

/// A column of the shown page's table.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TableCol {
    pub key: SharedString,
    pub label: &'static str,
    pub width: f32,
    pub tooltip: Option<&'static str>,
    /// The order clicking the header sorts by; `None`: not sortable (the bar).
    pub sort: Option<Column>,
    /// Amounts are right-aligned, names left-aligned.
    pub right: bool,
}

/// Feeds the shown page's rows to the table.
pub(super) struct AppsTable {
    view: WeakEntity<ApplicationsView>,
    rows: usize,
    columns: Vec<TableCol>,
    sort: Sort,
    /// Shown when no row is listed.
    empty: &'static str,
    /// Cells of the rows laid out in this frame, taken one by one by
    /// `render_td`; a row is built anew whenever the table lays it out.
    cells: HashMap<usize, Vec<Option<AnyElement>>>,
}

impl AppsTable {
    pub(super) fn new(view: WeakEntity<ApplicationsView>, sort: Sort) -> Self {
        Self {
            view,
            rows: 0,
            columns: Vec::new(),
            sort,
            empty: "",
            cells: HashMap::new(),
        }
    }

    /// Takes in what the view shows now: whether the columns changed, which
    /// needs the table to lay them out again.
    pub(super) fn set(
        &mut self,
        rows: usize,
        columns: Vec<TableCol>,
        sort: Sort,
        empty: &'static str,
    ) -> bool {
        self.rows = rows;
        self.sort = sort;
        self.empty = empty;
        // Built for rows that may have changed since.
        self.cells.clear();
        let changed = self.columns != columns;
        self.columns = columns;
        changed
    }
}

impl TableDelegate for AppsTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows
    }

    fn column(&self, col_ix: usize, _: &App) -> TableColumn {
        let c = &self.columns[col_ix];
        let column = TableColumn::new(c.key.clone(), c.label)
            .width(px(c.width))
            // The cells pad themselves.
            .paddings(gpui::Edges::all(px(0.)))
            .resizable(false)
            .movable(false)
            .selectable(false);
        let column = if c.right { column.text_right() } else { column };
        if col_ix == 0 {
            column.fixed_left()
        } else {
            column
        }
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let c = &self.columns[col_ix];
        let sorted = c
            .sort
            .filter(|&column| column == self.sort.column)
            .map(|_| self.sort.descending);
        let arrow = match sorted {
            Some(true) => " ▾",
            Some(false) => " ▴",
            None => "",
        };
        let view = self.view.clone();
        header_cell(col_ix, c.right)
            .text_xs()
            .text_color(rgb(if sorted.is_some() {
                theme::text()
            } else {
                theme::text_muted()
            }))
            .when_some(c.sort, |d, column| {
                d.cursor_pointer()
                    .hover(|s| s.text_color(rgb(theme::text())))
                    .on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| view.sort_by(column, cx));
                    })
            })
            .when_some(c.tooltip, |d, tip| d.tooltip(tooltip::text(tip)))
            .child(format!("{}{arrow}", c.label))
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let tr = div().id(("row", row_ix));
        if row_ix >= self.rows {
            return tr;
        }
        let row = self
            .view
            .update(cx, |view, cx| view.row_cells(row_ix, cx))
            .ok()
            .flatten();
        let Some(row) = row else {
            self.cells.remove(&row_ix);
            return tr;
        };
        self.cells
            .insert(row_ix, row.cells.into_iter().map(Some).collect());
        let view = self.view.clone();
        tr.when(row.dim, |d| d.opacity(EXITED_OPACITY))
            .when(row.selected, |d| d.bg(rgb(theme::selected())))
            .when_some(row.select, |d, key| {
                d.cursor_pointer().on_click(move |_, _, cx| {
                    let _ = view.update(cx, |view, cx| view.select(key.clone(), cx));
                })
            })
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        self.cells
            .get_mut(&row_ix)
            .and_then(|cells| cells.get_mut(col_ix))
            .and_then(Option::take)
            .unwrap_or_else(|| div().into_any_element())
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .justify_center()
            .pt_6()
            .text_sm()
            .text_color(rgb(theme::text_muted()))
            .child(self.empty)
    }
}

/// A header cell, its label lined up with the cells under it. The table
/// leaves room for a sort icon on the right of every header (it draws none
/// here), as wide as the cells' own right padding.
fn header_cell(col_ix: usize, right: bool) -> Stateful<Div> {
    div()
        .id(("sort", col_ix))
        .size_full()
        .pl_2()
        .when(!right, |d| d.pr_2())
        .flex()
        .items_center()
        .when(right, |d| d.justify_end())
}
