//! Applications and Processes on gpui-component's `DataTable`: the name and
//! optional type stay frozen as figures scroll sideways. Only fitting a column
//! needs off-screen rows. Each page builds a whole row at once (`RowCells`); the table
//! asks for a row when it lays it out and then takes its cells one by one.

mod heading;

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, rgb, size, AnyElement, App, AvailableSpace, Context, Div, FocusHandle,
    Focusable, ParentElement, Pixels, Stateful, WeakEntity, Window,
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
    /// Index in the row as assembled by the page, before header drags.
    pub source: usize,
    pub label: &'static str,
    pub width: f32,
    pub max_width: f32,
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
    pub(super) totals: bool,
    columns: Vec<TableCol>,
    fit: Option<usize>,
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
            fit: None,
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

    pub(super) fn sort_column(&self, index: usize) -> Option<Column> {
        self.columns.get(index)?.sort
    }

    pub(super) fn columns(&self) -> &[TableCol] {
        &self.columns
    }

    fn content_width(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        let column = self.columns.get(index)?;
        if column.sort.is_none() {
            return Some(px(super::COL_BAR));
        }
        let source = column.source;
        let space = size(AvailableSpace::MaxContent, AvailableSpace::MaxContent);
        // Build even the off-screen rows for this one gesture. Measuring the
        // actual cells includes indentation, icons, badges and font weights.
        (0..self.rows_count(cx))
            .filter_map(|row| {
                let _ = self.render_tr(row, window, cx);
                let cell = self.cells.remove(&row)?.get_mut(source)?.take()?;
                let mut element = div()
                    .text_sm()
                    .whitespace_nowrap()
                    .child(cell)
                    .into_any_element();
                Some(element.layout_as_root(space, window, cx).width)
            })
            .max()
            .map(|width| width + px(2.))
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
        table::column(c.key(), c.label, c.width, c.right, c.frozen())
            .resizable(true)
            .movable(true)
            .min_width(px(c.minimum()))
            .max_width(px(c.max_width))
    }

    fn fit_column(
        &mut self,
        index: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Option<Pixels> {
        // GPUI can only lay out elements during drawing. Acknowledge the
        // double-click now so its second press cannot also drag the divider.
        let width = self.columns.get(index)?.width;
        self.fit = Some(index);
        cx.notify();
        Some(px(width))
    }

    fn render_header(
        &mut self,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        if let Some((index, width)) = self.fit.take().and_then(|index| {
            self.content_width(index, window, cx)
                .map(|width| (index, width))
        }) {
            let key = self.columns[index].key();
            cx.defer_in(window, move |table, _, cx| {
                let delegate = table.delegate();
                let _ = delegate.view.update(cx, |view, cx| {
                    view.edit_layout()
                        .set_width(&delegate.columns, key, f32::from(width));
                    cx.notify();
                });
            });
        }
        div().id("header")
    }

    fn render_th(
        &mut self,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        heading::Heading {
            table: cx.entity(),
            index: col_ix,
        }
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
        let Some(view) = self.view.upgrade() else {
            return menu;
        };
        let view = view.read(cx);
        let Some(Some(target)) = view.targets.get(index).cloned() else {
            return menu;
        };
        self.menu_focus = Some(menu.focus_handle(cx));
        let end_view = self.view.clone();
        let mut end = PopupMenuItem::new(tr::end_task()).disabled(!target.enabled || view.ending);
        if target.admin {
            end = end.icon(gpui_component::Icon::empty().path(crate::assets::SHIELD_ICON));
        }
        let menu = menu.item(end.on_click(move |_, window, cx| {
            let _ = end_view.update(cx, |v, cx| v.confirm_end(target.clone(), window, cx));
        }));
        let Some((key, parent)) = view.process_targets(index) else {
            return menu;
        };
        let owner_view = self.view.clone();
        let parent_view = self.view.clone();
        menu.separator()
            .item(
                PopupMenuItem::new(tr::go_to_application()).on_click(move |_, _, cx| {
                    let _ = owner_view.update(cx, |v, cx| v.go_to(Selection::App(key.clone()), cx));
                }),
            )
            .item(
                PopupMenuItem::new(tr::go_to_parent_process())
                    .disabled(parent.is_none())
                    .on_click(move |_, _, cx| {
                        if let Some(id) = parent {
                            let _ =
                                parent_view.update(cx, |v, cx| v.go_to(Selection::Process(id), cx));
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
                let mut row = if totals {
                    view.table_row(row_ix, super::TableRow::Totals, cx)
                } else {
                    view.row_cells(row_ix - usize::from(self.totals), cx)
                }?;
                // Totals and grouped exits leave the Type cell blank when shown.
                let kind = view.show_type.then(|| match row.kind {
                    Some(kind) => view.kind_cell(row_ix, kind).into_any_element(),
                    None => div().into_any_element(),
                });
                let target = row_ix
                    .checked_sub(usize::from(self.totals))
                    .and_then(|i| view.targets.get(i))
                    .and_then(Option::as_ref);
                let jump = match target.map(|t| &t.selection) {
                    Some(Selection::Process(id)) if !view.processes => {
                        let id = *id;
                        let button = super::row_chevron(
                            ("jump-process", row_ix),
                            crate::assets::CHEVRONS_RIGHT_ICON,
                        )
                        .tooltip(view.row_tooltip(format!("{} (P)", tr::processes())))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.go_to(Selection::Process(id), cx);
                        }));
                        Some(
                            super::child_indent()
                                .ml_2()
                                .flex()
                                .justify_end()
                                .items_center()
                                .child(button),
                        )
                    }
                    _ => None,
                };
                let admin = target.is_some_and(|t| t.admin);
                if jump.is_some() || admin {
                    row.name = div()
                        .size_full()
                        .flex()
                        .items_center()
                        .children(jump)
                        .child(div().flex_1().min_w(gpui::px(0.)).h_full().child(row.name))
                        .when(admin, |d| {
                            d.child(
                                div()
                                    .id(("end-admin", row_ix))
                                    .flex_none()
                                    .pr_2()
                                    .tooltip(view.row_tooltip(tr::end_admin()))
                                    .child(
                                        gpui::svg()
                                            .path(crate::assets::SHIELD_ICON)
                                            .size(gpui::px(15.))
                                            .text_color(rgb(theme::warning())),
                                    ),
                            )
                        })
                        .into_any_element();
                }
                let user = view.show_user.then(|| match target {
                    Some(t) => table::cell(t.user.clone(), false)
                        .id(("user", row_ix))
                        .tooltip(view.row_tooltip(t.user.clone()))
                        .into_any_element(),
                    None => div().into_any_element(),
                });
                let highlighted =
                    target.is_some_and(|t| view.list.cursor.as_ref() == Some(&t.selection));
                Some((
                    row,
                    kind,
                    user,
                    highlighted,
                    target.map(|t| t.selection.clone()),
                ))
            })
            .ok()
            .flatten();
        let Some((row, kind, user, highlighted, selection)) = row else {
            self.cells.remove(&row_ix);
            return tr;
        };
        let cells = std::iter::once(row.name)
            .chain(kind)
            .chain([row.count_or_pid])
            .chain(user)
            .chain(row.figures);
        self.cells.insert(row_ix, cells.map(Some).collect());
        let view = self.view.clone();
        tr.when(totals, |d| {
            d.bg(rgb(theme::chrome()))
                .text_color(rgb(theme::text_muted()))
                .text_sm()
        })
        .when(row.dim, |d| d.opacity(EXITED_OPACITY))
        .when(highlighted, |d| d.bg(rgb(theme::selected())))
        .when_some(selection, |d, key| {
            d.cursor_pointer().on_click(move |_, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    view.table.focus_handle(cx).focus(window, cx);
                    view.select(key.clone(), cx);
                });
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
        let source = self.columns.get(col_ix).map(|col| col.source);
        self.cells
            .get_mut(&row_ix)
            .and_then(|cells| cells.get_mut(source?))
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
