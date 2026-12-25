//! Applications and Processes on gpui-component's `DataTable`: the name and
//! optional type stay frozen as figures scroll sideways. Only fitting a column
//! needs off-screen rows. Each page builds a whole row at once (`RowCells`); the table
//! asks for a row when it lays it out and then takes its cells one by one.

mod drag;
mod heading;

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, rgb, size, AnyElement, App, AvailableSpace, Context, Div, FocusHandle,
    Focusable, ParentElement, Pixels, Stateful, WeakEntity, Window,
};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::table::{Column as TableColumn, TableDelegate, TableState};
use rwpi_data::collectors::process_control::FileAction;
use rwpi_data::model::apps::AppKind;

use super::{actions, ApplicationsView, Column, Selection, Sort, EXITED_OPACITY};
use crate::{components::table, i18n as tr, theme};

pub(super) use table::TOTALS_HEIGHT;

/// GPUI elements belong to one frame. Both the header and drag preview
/// draw from the same formatted values on each refresh.
#[derive(Clone)]
pub(super) enum Figure {
    Text {
        value: gpui::SharedString,
        weight: Option<gpui::FontWeight>,
        tip: Option<&'static str>,
    },
    Bar(Vec<super::Part>, Pixels),
    Shaded(String, Option<f64>, f64, u32),
    Empty,
}

impl FluentBuilder for Figure {}

impl Figure {
    pub(super) fn font_weight(mut self, weight: gpui::FontWeight) -> Self {
        if let Self::Text { weight: w, .. } = &mut self {
            *w = Some(weight);
        }
        self
    }

    pub(super) fn tip(mut self, text: &'static str) -> Self {
        if let Self::Text { tip, .. } = &mut self {
            *tip = Some(text);
        }
        self
    }

    fn element(self, right: bool) -> AnyElement {
        match self {
            Self::Text { value, weight, .. } => table::cell(value, right)
                .when_some(weight, |d, w| d.font_weight(w))
                .into_any_element(),
            Self::Bar(parts, height) => super::render_bar(&parts, height).into_any_element(),
            Self::Shaded(text, amount, max, color) => {
                super::amount_cell(text, amount, max, color).into_any_element()
            }
            Self::Empty => div().w(px(super::COL_BAR)).flex_none().into_any_element(),
        }
    }
}

enum Identity {
    Entry {
        name: AnyElement,
        kind: Option<AppKind>,
        count_or_pid: AnyElement,
    },
    Totals {
        name: String,
        processes: Option<usize>,
    },
}

pub(super) struct RowCells {
    identity: Identity,
    pub(super) figures: Vec<Figure>,
    dim: bool,
}

impl RowCells {
    pub(super) fn new(
        name: impl IntoElement,
        kind: Option<AppKind>,
        count_or_pid: impl IntoElement,
    ) -> Self {
        Self {
            identity: Identity::Entry {
                name: name.into_any_element(),
                kind,
                count_or_pid: count_or_pid.into_any_element(),
            },
            figures: Vec::new(),
            dim: false,
        }
    }

    pub(super) fn totals(name: String, processes: Option<usize>) -> Self {
        Self {
            identity: Identity::Totals { name, processes },
            figures: Vec::new(),
            dim: false,
        }
    }

    pub(super) fn dim(mut self, dim: bool) -> Self {
        self.dim = dim;
        self
    }

    pub(super) fn child(mut self, figure: Figure) -> Self {
        self.figures.push(figure);
        self
    }

    pub(super) fn children(mut self, figures: impl IntoIterator<Item = Figure>) -> Self {
        self.figures.extend(figures);
        self
    }

    /// Keep source indices for the optional columns even when they have no total.
    fn into_totals(self, show_type: bool, show_user: bool) -> Vec<Option<Figure>> {
        let Identity::Totals { name, processes } = self.identity else {
            return Vec::new();
        };
        let mut cells = vec![Some(super::cell(name))];
        if show_type {
            cells.push(None);
        }
        cells.push(processes.map(|n| super::cell(n.to_string())));
        if show_user {
            cells.push(None);
        }
        cells.extend(self.figures.into_iter().map(Some));
        cells
    }

    pub(super) fn process_figures(self) -> impl Iterator<Item = AnyElement> {
        self.figures.into_iter().map(|figure| figure.element(true))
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
    menu_focus: Option<FocusHandle>,
    show_totals: bool,
    /// Rebuilt once per header, in the page's original column order.
    totals: Vec<Option<Figure>>,
    insertion: Option<drag::Insertion>,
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
    pub(super) fn menu_open(&self, window: &Window) -> bool {
        self.menu_focus
            .as_ref()
            .is_some_and(|f| f.is_focused(window))
    }

    pub(super) fn new(view: WeakEntity<ApplicationsView>, sort: Sort) -> Self {
        Self {
            view,
            rows: 0,
            menu_focus: None,
            show_totals: false,
            totals: Vec::new(),
            insertion: None,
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
        self.show_totals = totals;
        self.sort = sort;
        self.empty = empty;
        // Built for rows that may have changed since.
        self.cells.clear();
        let changed = self.columns != columns;
        if changed {
            self.insertion = None;
        }
        self.columns = columns;
        changed
    }

    pub(super) fn sort_column(&self, index: usize) -> Option<Column> {
        self.columns.get(index)?.sort
    }

    pub(super) fn columns(&self) -> &[TableCol] {
        &self.columns
    }

    fn header_totals(&self, cx: &mut Context<TableState<Self>>) -> Vec<Option<Figure>> {
        if !self.show_totals {
            return Vec::new();
        }
        self.view
            .update(cx, |view, cx| {
                let row = view.table_row(0, super::TableRow::Totals, cx)?;
                Some(row.into_totals(view.show_type, view.show_user))
            })
            .ok()
            .flatten()
            .unwrap_or_default()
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
        let total = self
            .header_totals(cx)
            .get_mut(source)
            .and_then(Option::take);
        let total = total.map(|cell| {
            let mut element = table::total_cell(cell.element(column.right))
                .whitespace_nowrap()
                .into_any_element();
            element.layout_as_root(space, window, cx).width
        });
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
            .chain(total)
            .max()
            .map(|width| width + px(2.))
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
        table::column(c.key(), c.label, c.width, c.right, c.frozen())
            .resizable(true)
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
                    view.edit_layout(|layout| {
                        layout.set_width(&delegate.columns, key, f32::from(width))
                    });
                    cx.notify();
                });
            });
        }
        self.totals = self.header_totals(cx);
        drag::drop_target(cx)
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
        // The table can refresh and reorder while the menu is open.
        let Some(view) = self.view.upgrade() else {
            return menu;
        };
        let view = view.read(cx);
        let Some(Some(target)) = view.targets.get(row_ix).cloned() else {
            return menu;
        };
        self.menu_focus = Some(menu.focus_handle(cx));
        let path = target.path.as_deref();
        let copy_path = actions::copy_path_item(path);
        let location = actions::file_item(FileAction::OpenLocation, path);
        let properties = actions::file_item(FileAction::Properties, path);
        let end_view = self.view.clone();
        let mut end = PopupMenuItem::new(tr::end_task()).disabled(!target.enabled || view.ending);
        if target.admin {
            end = end.icon(gpui_component::Icon::empty().path(crate::assets::SHIELD_ICON));
        }
        let menu = menu
            .item(end.on_click(move |_, window, cx| {
                let _ = end_view.update(cx, |v, cx| v.confirm_end(target.clone(), window, cx));
            }))
            .separator()
            .item(copy_path)
            .item(location)
            .item(properties);
        let Some((key, parent)) = view.process_targets(row_ix) else {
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
        let row = self
            .view
            .update(cx, |view, cx| {
                let row = view.row_cells(row_ix, cx)?;
                let Identity::Entry {
                    mut name,
                    kind,
                    count_or_pid,
                } = row.identity
                else {
                    return None;
                };
                // Grouped exits leave the Type cell blank when shown.
                let kind = view.show_type.then(|| match kind {
                    Some(kind) => view.kind_cell(row_ix, kind).into_any_element(),
                    None => div().into_any_element(),
                });
                let target = view.targets.get(row_ix).and_then(Option::as_ref);
                let selection = target.map(|t| &t.selection);
                let branch =
                    selection
                        .and_then(|s| view.process_branch(s))
                        .map(|(id, branch)| {
                            // The omitted parent marker occupies the last indent.
                            let levels = branch
                                .depth
                                .saturating_sub(usize::from(branch.skipped.is_some()));
                            let indent = levels as f32 * super::EXPANDER;
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .ml(px(indent + if view.processes { 8. } else { 4. }))
                                .w(px(super::EXPANDER
                                    * if branch.skipped.is_some() { 2. } else { 1. }))
                                .when_some(branch.skipped, |d, parent| {
                                    let tip = format!(
                                        "{} · {} {} · {}",
                                        view.ancestry
                                            .exited
                                            .get(&parent)
                                            .map_or(tr::unknown(), |p| p.name.as_str()),
                                        tr::parent_pid(),
                                        parent.pid,
                                        tr::exited_lower()
                                    );
                                    d.child(
                                        div()
                                            .id(("skipped-parent", row_ix))
                                            .flex_none()
                                            .w(px(super::EXPANDER))
                                            .text_color(rgb(theme::text_muted()))
                                            .tooltip(view.row_tooltip(tip))
                                            .child("⋯"),
                                    )
                                })
                                .when_some(branch.expanded, |d, expanded| {
                                    let icon = if expanded {
                                        crate::assets::CHEVRON_DOWN_ICON
                                    } else {
                                        crate::assets::CHEVRON_RIGHT_ICON
                                    };
                                    d.child(
                                        super::row_chevron(("expand-process", row_ix), icon)
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.table.focus_handle(cx).focus(window, cx);
                                                this.set_branch(id, !expanded);
                                                cx.stop_propagation();
                                                cx.notify();
                                            })),
                                    )
                                })
                        });
                let jump = match selection {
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
                                .when(branch.is_some(), |d| d.w(px(super::EXPANDER)))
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
                if jump.is_some() || branch.is_some() || admin {
                    name = div()
                        .size_full()
                        .flex()
                        .items_center()
                        .children(jump)
                        .children(branch)
                        .child(div().flex_1().min_w(gpui::px(0.)).h_full().child(name))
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
                let cells = std::iter::once(name)
                    .chain(kind)
                    .chain([count_or_pid])
                    .chain(user)
                    .chain(row.figures.into_iter().map(|f| f.element(true)))
                    .map(Some)
                    .collect();
                Some((
                    cells,
                    row.dim,
                    highlighted,
                    target.map(|t| t.selection.clone()),
                ))
            })
            .ok()
            .flatten();
        let Some((cells, dim, highlighted, selection)) = row else {
            self.cells.remove(&row_ix);
            return tr;
        };
        self.cells.insert(row_ix, cells);
        let view = self.view.clone();
        tr.when(dim, |d| d.opacity(EXITED_OPACITY))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_keep_figures_aligned_with_optional_columns_and_pid() {
        let present = |kind, user, processes: bool| {
            RowCells::totals("3 applications".into(), (!processes).then_some(4))
                .child(super::super::cell("0.75"))
                .into_totals(kind, user)
                .iter()
                .map(Option::is_some)
                .collect::<Vec<_>>()
        };
        assert_eq!(present(true, true, false), [true, false, true, false, true]);
        assert_eq!(present(true, true, true), [true, false, false, false, true]);
        assert_eq!(present(false, true, false), [true, true, false, true]);
        assert_eq!(present(true, false, false), [true, false, true, true]);
        assert_eq!(present(false, false, true), [true, false, true]);
    }
}
