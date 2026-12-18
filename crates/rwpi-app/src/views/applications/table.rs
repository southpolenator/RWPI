//! Applications and Processes on gpui-component's `DataTable`: the name and
//! optional type stay frozen as figures scroll sideways. Only rows in view are
//! built. Each page still builds a whole row at once (`RowCells`); the table
//! asks for a row when it lays it out and then takes its cells one by one.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, rgb, AnyElement, App, Context, Div, FocusHandle, Focusable, ParentElement,
    SharedString, Stateful, WeakEntity, Window,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::table::{Column as TableColumn, TableDelegate, TableState};
use rwpi_data::model::apps::AppKind;

use super::{ApplicationsView, Column, Selection, Sort, EXITED_OPACITY};
use crate::{components::table, i18n as tr, theme};

/// The cells of one row, in column order, and how the row looks.
pub(super) struct RowCells {
    name: AnyElement,
    kind: Option<AppKind>,
    count_or_pid: AnyElement,
    figures: Vec<AnyElement>,
    /// Exited processes are listed a while longer, dimmed.
    dim: bool,
    select: Option<Selection>,
    selected: bool,
}

impl RowCells {
    pub(super) fn new(
        name: impl IntoElement,
        kind: Option<AppKind>,
        count_or_pid: impl IntoElement,
    ) -> Self {
        Self {
            name: name.into_any_element(),
            kind,
            count_or_pid: count_or_pid.into_any_element(),
            figures: Vec::new(),
            dim: false,
            select: None,
            selected: false,
        }
    }

    pub(super) fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    /// The detail panel uses the same figures regardless of which columns are visible.
    pub(super) fn process_figures(self) -> impl Iterator<Item = AnyElement> {
        self.figures.into_iter()
    }

    pub(super) fn selects(mut self, key: Selection, selected: bool) -> Self {
        self.select = Some(key);
        self.selected = selected;
        self
    }
}

impl ParentElement for RowCells {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.figures.extend(elements);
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
    pub(super) menu_focus: Option<FocusHandle>,
    /// A totals row comes first, frozen under the header.
    totals: bool,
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
            menu_focus: None,
            totals: false,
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
        totals: bool,
        columns: Vec<TableCol>,
        sort: Sort,
        empty: &'static str,
    ) -> bool {
        self.rows = rows;
        self.totals = totals;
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
        self.rows + usize::from(self.totals)
    }

    fn column(&self, col_ix: usize, _: &App) -> TableColumn {
        let c = &self.columns[col_ix];
        let frozen = matches!(c.sort, Some(Column::Kind | Column::Name));
        table::column(c.key.clone(), c.label, c.width, c.right, frozen)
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
        let view = self.view.clone();
        table::header(col_ix, c.label, c.right, sorted, c.tooltip).when_some(c.sort, |d, column| {
            table::sortable(d).on_click(move |_, _, cx| {
                let _ = view.update(cx, |view, cx| view.sort_by(column, cx));
            })
        })
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(index) = row_ix.checked_sub(usize::from(self.totals)) else {
            return menu;
        };
        // The table can refresh and reorder while the menu is open.
        let Some((key, parent)) = self
            .view
            .upgrade()
            .and_then(|v| v.read(cx).process_targets(index))
        else {
            return menu;
        };
        self.menu_focus = Some(menu.focus_handle(cx));
        let owner_view = self.view.clone();
        let parent_view = self.view.clone();
        menu.item(
            PopupMenuItem::new(tr::go_to_application()).on_click(move |_, _, cx| {
                let _ = owner_view.update(cx, |v, cx| v.go_to(Selection::App(key.clone()), cx));
            }),
        )
        .item(
            PopupMenuItem::new(tr::go_to_parent_process())
                .disabled(parent.is_none())
                .on_click(move |_, _, cx| {
                    if let Some(id) = parent {
                        let _ = parent_view.update(cx, |v, cx| v.go_to(Selection::Process(id), cx));
                    }
                }),
        )
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let tr = div().id(("row", row_ix));
        if row_ix >= self.rows_count(cx) {
            return tr;
        }
        let totals = self.totals && row_ix == 0;
        let row = self
            .view
            .update(cx, |view, cx| {
                let row = if totals {
                    view.table_row(row_ix, super::TableRow::Totals, cx)
                } else {
                    view.row_cells(row_ix - usize::from(self.totals), cx)
                }?;
                // Totals and grouped exits leave the Type cell blank when shown.
                let kind = view.show_type.then(|| match row.kind {
                    Some(kind) => view.kind_cell(row_ix, kind).into_any_element(),
                    None => div().into_any_element(),
                });
                Some((row, kind))
            })
            .ok()
            .flatten();
        let Some((row, kind)) = row else {
            self.cells.remove(&row_ix);
            return tr;
        };
        let cells = std::iter::once(row.name)
            .chain(kind)
            .chain([row.count_or_pid])
            .chain(row.figures);
        self.cells.insert(row_ix, cells.map(Some).collect());
        let view = self.view.clone();
        tr.when(totals, |d| {
            d.bg(rgb(theme::chrome()))
                .text_color(rgb(theme::text_muted()))
                .text_sm()
        })
        .when(row.dim, |d| d.opacity(EXITED_OPACITY))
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
        table::empty(self.empty)
    }
}
