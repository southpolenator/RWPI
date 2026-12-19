//! Table shortcuts operate on the last rendered sample. A cursor names a row,
//! never its position in a sort order that may change on the next refresh.
use std::collections::HashSet;

use gpui::{App, Context, Focusable, KeyBinding, KeyDownEvent, NoAction, ScrollStrategy, Window};
use gpui_component::table::TableState;

use super::{ApplicationsView, AppsTable, Selection};

const MOVEMENT: [&str; 6] = ["up", "down", "pageup", "pagedown", "home", "end"];

impl ApplicationsView {
    pub(crate) fn bind_keys(cx: &mut App) {
        // DataTable consumes these actions even with row_selectable(false).
        // Only this table replaces them with its own key handler.
        cx.bind_keys(
            MOVEMENT
                .into_iter()
                .chain(["left", "right"])
                .map(|key| KeyBinding::new(key, NoAction, Some("ApplicationsTable > DataTable"))),
        );
    }

    pub(super) fn cursor_index(&self) -> Option<usize> {
        let cursor = self.list.cursor.as_ref()?;
        self.targets
            .iter()
            .position(|row| row.as_ref().is_some_and(|t| &t.selection == cursor))
    }

    pub(super) fn table_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers != Default::default()
            || !self.table.focus_handle(cx).is_focused(window)
        {
            return;
        }
        let key = event.keystroke.key.as_str();
        if MOVEMENT.contains(&key) {
            let current = self.cursor_index();
            let table = self.table.read(cx);
            if let Some(index) = moved(&self.targets, current, key, page_size(table)) {
                if let Some(from) = current.filter(|_| matches!(key, "pageup" | "pagedown")) {
                    // Keep the cursor at the same height when paging, until
                    // the viewport reaches the top or bottom of the list.
                    let scroll = &table.vertical_scroll_handle.0.borrow().base_handle;
                    let mut offset = scroll.offset();
                    let rows = from as f32 - index as f32;
                    offset.y += gpui_component::Size::default().table_row_height() * rows;
                    scroll.set_offset(offset);
                }
                self.list.cursor = self.targets[index].as_ref().map(|t| t.selection.clone());
                self.reveal_cursor = true;
                cx.notify();
            }
        } else if event.is_held {
            return;
        } else if let Some(index) = column_index(key) {
            let column = self.table.read(cx).delegate().sort_column(index);
            if let Some(column) = column {
                self.reveal_cursor = true;
                self.sort_by(column, cx);
            }
        } else {
            let Some(target) = self.cursor_index().and_then(|i| self.targets[i].as_ref()) else {
                return;
            };
            match (key, self.process_branch(&target.selection)) {
                ("left" | "right", Some((id, branch))) => {
                    let expand = key == "right";
                    if branch.expanded == Some(!expand) {
                        self.set_branch(id, expand);
                    } else if !expand {
                        if let Some(parent) = branch.parent {
                            self.list.cursor = Some(Selection::Process(parent));
                        } else if !self.processes {
                            self.list.cursor.clone_from(&target.destination);
                        }
                    }
                    self.reveal_cursor = true;
                    cx.notify();
                }
                ("left" | "right", None) if !self.processes => {
                    if let Some(app) = change_expansion(
                        &mut self.expanded,
                        key,
                        &target.selection,
                        target.destination.as_ref(),
                    ) {
                        self.list.cursor = Some(app);
                        self.reveal_cursor = true;
                        cx.notify();
                    }
                }
                ("enter", _) => self.select(target.selection.clone(), cx),
                ("delete", _) => self.confirm_end(target.clone(), window, cx),
                ("p", _) if !self.processes => {
                    let process = match &target.selection {
                        Selection::App(_) => target.destination.as_ref(),
                        process => Some(process),
                    };
                    if let Some(process) = process {
                        self.go_to(process.clone(), cx);
                    }
                }
                ("a", _) if matches!(target.selection, Selection::Process(_)) => {
                    if let Some(app) = &target.destination {
                        self.go_to(app.clone(), cx);
                    }
                }
                _ => return,
            }
        }
        cx.stop_propagation();
    }
}

// When a child disappears on collapse, keep the cursor on its application.
fn change_expansion(
    expanded: &mut HashSet<String>,
    key: &str,
    row: &Selection,
    destination: Option<&Selection>,
) -> Option<Selection> {
    let app = match (key, row) {
        ("left", Selection::Process(_)) => destination?,
        _ => row,
    };
    let Selection::App(name) = app else {
        return None;
    };
    let changed = match key {
        "right" => expanded.insert(name.clone()),
        "left" => expanded.remove(name),
        _ => false,
    };
    changed.then(|| app.clone())
}

fn column_index(key: &str) -> Option<usize> {
    match key.as_bytes() {
        [b'0'] => Some(9),
        [digit @ b'1'..=b'9'] => Some((digit - b'1') as usize),
        _ => None,
    }
}

// Measure the scrolling body only, excluding the header.
fn page_size(table: &TableState<AppsTable>) -> usize {
    let scroll = table.vertical_scroll_handle.0.borrow();
    let height = scroll.base_handle.bounds().size.height;
    let row_height = gpui_component::Size::default().table_row_height();
    ((height / row_height).floor() as usize).max(1)
}

pub(super) fn scroll_to(table: &TableState<AppsTable>, index: usize) {
    table
        .vertical_scroll_handle
        .scroll_to_item(index, ScrollStrategy::Nearest);
}

// Grouped exits have no selectable identity. Count them towards the height
// of a page, then continue in the direction of travel to a selectable row.
fn moved<T>(rows: &[Option<T>], current: Option<usize>, key: &str, page: usize) -> Option<usize> {
    let last = rows.len().checked_sub(1)?;
    let step = if matches!(key, "pageup" | "pagedown") {
        page
    } else {
        1
    };
    let (start, forward) = match key {
        "home" => (0, true),
        "end" => (last, false),
        "up" | "pageup" => (current.map_or(last, |i| i.saturating_sub(step)), false),
        "down" | "pagedown" => (
            current.map_or(0, |i| i.saturating_add(step).min(last)),
            true,
        ),
        _ => return None,
    };
    let selectable = |&i: &usize| rows[i].is_some();
    if forward {
        (start..=last)
            .find(selectable)
            .or_else(|| (0..start).rfind(selectable))
    } else {
        (0..=start)
            .rfind(selectable)
            .or_else(|| (start + 1..=last).find(selectable))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn horizontal_arrows_expand_and_collapse_without_toggling() {
        let app = Selection::App("browser".into());
        let child = Selection::Process(super::super::ProcessId {
            pid: 42,
            create_time: 1,
        });
        let mut expanded = HashSet::new();
        let mut press =
            |key, row, destination| change_expansion(&mut expanded, key, row, Some(destination));
        assert_eq!(press("left", &app, &child), None);
        assert_eq!(press("right", &app, &child), Some(app.clone()));
        assert_eq!(press("right", &app, &child), None);
        assert_eq!(press("right", &child, &app), None);
        assert_eq!(press("left", &child, &app), Some(app.clone()));
        assert_eq!(press("left", &app, &child), None);
        assert_eq!(press("right", &app, &child), Some(app.clone()));
        assert_eq!(press("left", &app, &child), Some(app.clone()));
        assert!(expanded.is_empty());
    }

    #[test]
    fn arrows_skip_grouped_exits_and_stop_at_the_edges() {
        let rows = [Some(0), None, Some(2), Some(3), None];
        assert_eq!(moved(&rows, None, "down", 3), Some(0));
        assert_eq!(moved(&rows, None, "up", 3), Some(3));
        assert_eq!(moved(&rows, Some(0), "down", 3), Some(2));
        assert_eq!(moved(&rows, Some(2), "up", 3), Some(0));
        assert_eq!(moved(&rows, Some(3), "down", 3), Some(3));
        assert_eq!(moved(&rows, Some(0), "up", 3), Some(0));
        assert_eq!(moved(&rows, Some(2), "home", 3), Some(0));
        assert_eq!(moved(&rows, Some(2), "end", 3), Some(3));
        assert_eq!(moved::<()>(&[], None, "down", 1), None);
    }

    #[test]
    fn pages_count_physical_rows_and_clamp() {
        let rows = [Some(0), Some(1), None, Some(3), Some(4), Some(5)];
        assert_eq!(moved(&rows, Some(1), "pagedown", 3), Some(4));
        assert_eq!(moved(&rows, Some(4), "pageup", 3), Some(1));
        assert_eq!(moved(&rows, Some(0), "pagedown", 2), Some(3));
        assert_eq!(moved(&rows, Some(4), "pagedown", 3), Some(5));
        assert_eq!(moved(&rows, Some(1), "pageup", 3), Some(0));
    }

    #[test]
    fn digits_address_displayed_columns_starting_at_one() {
        assert_eq!(column_index("1"), Some(0));
        assert_eq!(column_index("9"), Some(8));
        assert_eq!(column_index("0"), Some(9));
        assert_eq!(column_index("a"), None);
    }
}
