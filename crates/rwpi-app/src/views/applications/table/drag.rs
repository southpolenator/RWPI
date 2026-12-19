//! DataTable's built-in drag shows only the column name. Use the same
//! caption and the same sample as the header, and keep its move event.

use gpui::{
    div, prelude::*, px, rgb, App, Context, Div, DragMoveEvent, Entity, EntityId, Pixels, Stateful,
};
use gpui_component::table::{TableEvent, TableState};

use super::{heading::Preview, AppsTable, TableCol};
use crate::theme;

type State = TableState<AppsTable>;

struct ColumnDrag {
    table: EntityId,
    key: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Insertion {
    from: usize,
    to: usize,
}

impl Insertion {
    fn at(columns: &[TableCol], key: &str, x: Pixels, scroll: Pixels) -> Option<Self> {
        let from = columns.iter().position(|c| c.key() == key)?;
        let fixed = columns.partition_point(TableCol::frozen);
        let pinned = columns[..fixed].iter().map(|c| px(c.width)).sum::<Pixels>();
        if (x < pinned) != (from < fixed) {
            return None;
        }
        // Only scrolling columns move behind the frozen region. Crossing
        // a column's midpoint inserts on its far side.
        let (range, mut left) = if from < fixed {
            (0..fixed, px(0.))
        } else {
            (fixed..columns.len(), pinned + scroll)
        };
        let mut gap = range.start;
        for i in range {
            let width = px(columns[i].width);
            if x < left + width * 0.5 {
                break;
            }
            left += width;
            gap += 1;
        }
        let to = gap - usize::from(gap > from);
        (from != to).then_some(Self { from, to })
    }
}

pub(super) fn source(
    header: Stateful<Div>,
    table: &Entity<State>,
    index: usize,
    preview: Preview,
    cx: &App,
) -> Stateful<Div> {
    let delegate = table.read(cx).delegate();
    let drag = ColumnDrag {
        table: table.entity_id(),
        key: delegate.columns[index].key(),
    };
    let marker = delegate
        .insertion
        .filter(|m| m.to == index && cx.has_active_drag());
    let table = table.downgrade();
    header
        .when_some(marker, |d, m| {
            d.relative().child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .w(px(2.))
                    .map(|d| {
                        if m.from < m.to {
                            d.right_0()
                        } else {
                            d.left_0()
                        }
                    })
                    .bg(rgb(theme::accent())),
            )
        })
        .on_drag(drag, move |_, _, _, cx| {
            let table = table.clone();
            cx.new(|cx| {
                // Escape and drops outside the header never reach on_drop.
                cx.on_release(move |_, cx| {
                    let _ = table.update(cx, |table, cx| {
                        if table.delegate_mut().insertion.take().is_some() {
                            cx.notify();
                        }
                    });
                })
                .detach();
                preview.clone()
            })
        })
}

pub(super) fn drop_target(cx: &Context<State>) -> Stateful<Div> {
    div()
        .id("header")
        .on_drag_move(cx.listener(|table, e: &DragMoveEvent<ColumnDrag>, _, cx| {
            let drag = e.drag(cx);
            let insertion = if drag.table == cx.entity_id() && e.bounds.contains(&e.event.position)
            {
                Insertion::at(
                    table.delegate().columns(),
                    drag.key,
                    e.event.position.x - e.bounds.left(),
                    table.horizontal_scroll_handle.offset().x,
                )
            } else {
                None
            };
            if table.delegate().insertion != insertion {
                table.delegate_mut().insertion = insertion;
                cx.notify();
            }
        }))
        .on_drop(cx.listener(|table, drag: &ColumnDrag, _, cx| {
            if drag.table != cx.entity_id() {
                return;
            }
            if let Some(m) = table.delegate_mut().insertion.take() {
                cx.emit(TableEvent::MoveColumn(m.from, m.to));
                cx.notify();
            }
        }))
}

#[cfg(test)]
mod tests {
    use super::super::Column;
    use super::*;

    fn columns() -> Vec<TableCol> {
        [
            Column::Name,
            Column::Kind,
            Column::Cpu,
            Column::Disk,
            Column::Gpu,
        ]
        .into_iter()
        .map(|key| TableCol::new(Some(key), "label", 100., None))
        .collect()
    }

    #[test]
    fn dragging_across_midpoints_moves_in_both_directions() {
        let cols = columns();
        let at = |key, x| Insertion::at(&cols, key, px(x), px(0.));
        assert_eq!(at("Cpu", 349.), None);
        assert_eq!(at("Cpu", 350.), Some(Insertion { from: 2, to: 3 }));
        assert_eq!(at("Cpu", 480.), Some(Insertion { from: 2, to: 4 }));
        assert_eq!(at("Gpu", 210.), Some(Insertion { from: 4, to: 2 }));
        assert_eq!(at("Missing", 210.), None);
    }

    #[test]
    fn horizontal_scroll_affects_only_the_scrolling_section() {
        let cols = columns();
        let at = |key, x| Insertion::at(&cols, key, px(x), px(-100.));
        assert_eq!(at("Name", 170.), Some(Insertion { from: 0, to: 1 }));
        assert_eq!(at("Name", 260.), None);
        assert_eq!(at("Gpu", 190.), None);
        assert_eq!(at("Gpu", 210.), Some(Insertion { from: 4, to: 3 }));
    }
}
