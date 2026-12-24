//! Visibility belongs to a table and period. Widths belong to a particular
//! grouping, since application names and process names can need different space.

use std::collections::BTreeMap;

use gpui::Pixels;

use super::{name_width, Column, TableCol, COL_PID, COL_PROCESSES};

const MAX_WIDTH: f32 = 4096.;
const MIN_NAME: f32 = 96.;
const MIN_WIDTH: f32 = 40.;

impl TableCol {
    pub(super) fn new(
        sort: Option<Column>,
        label: &'static str,
        width: f32,
        tooltip: Option<&'static str>,
    ) -> Self {
        Self {
            source: 0,
            sort,
            label,
            width,
            tooltip,
            max_width: MAX_WIDTH,
            right: !matches!(
                sort,
                None | Some(Column::Name | Column::Kind | Column::User)
            ),
        }
    }

    pub(super) fn key(&self) -> &'static str {
        self.sort.map_or("Bar", Column::key)
    }

    pub(super) fn frozen(&self) -> bool {
        matches!(self.sort, Some(Column::Name | Column::Kind))
    }

    pub(super) fn minimum(&self) -> f32 {
        match self.sort {
            Some(Column::Name) => MIN_NAME,
            _ => MIN_WIDTH,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Visibility(BTreeMap<&'static str, bool>);

impl Visibility {
    pub(super) fn uses_cache(&self, memory_table: bool) -> bool {
        self.visible(Column::CacheMisses.key(), memory_table)
            || self.visible(Column::MemoryTraffic.key(), false)
    }

    pub(super) fn visible(&self, key: &str, default: bool) -> bool {
        self.0.get(key).copied().unwrap_or(default)
    }

    pub(super) fn toggle(&mut self, key: &'static str, default: bool) {
        let show = !self.visible(key, default);
        if show == default {
            self.0.remove(key);
        } else {
            self.0.insert(key, show);
        }
    }

    pub(super) fn extra(&self) -> impl Iterator<Item = Column> + '_ {
        self.0
            .iter()
            .filter(|(_, show)| **show)
            .filter_map(|(key, _)| Column::from_key(key))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Layout(Vec<(&'static str, Option<f32>)>);

impl Layout {
    pub(super) fn parse(text: &str) -> Self {
        Self::parse_for(text, &mut Visibility::default())
    }

    pub(super) fn parse_for(text: &str, visibility: &mut Visibility) -> Self {
        let mut entries = Vec::new();
        for token in text.split_whitespace() {
            let visible = token.starts_with('+');
            let changed = visible || token.starts_with('-');
            let token = token.trim_start_matches(['+', '-']);
            let (key, width) = match token.split_once(':') {
                Some((key, value)) => (
                    key,
                    value
                        .parse::<f32>()
                        .ok()
                        .filter(|w| (1.0..=MAX_WIDTH).contains(w)),
                ),
                None => (token, None),
            };
            let key = match key {
                "Bar" => "Bar",
                _ => match Column::from_key(key) {
                    Some(column) => column.key(),
                    None => continue,
                },
            };
            if changed {
                if key != "Name" {
                    // Older files can specify different selections in each list.
                    // Keep explicit choices from either and prefer showing on conflict.
                    *visibility.0.entry(key).or_default() |= visible;
                }
                continue;
            }
            if !entries.iter().any(|&(k, _)| k == key) {
                entries.push((key, width));
            }
        }
        Self(entries)
    }

    pub(super) fn format(&self) -> Option<String> {
        self.format_for(&Visibility::default(), false)
    }

    // Keep the existing file format readable by earlier versions. Only PID
    // and process count belong to one grouping each.
    pub(super) fn format_for(&self, visibility: &Visibility, processes: bool) -> Option<String> {
        let widths = self.0.iter().map(|(key, width)| match width {
            Some(width) => format!("{key}:{width}"),
            None => key.to_string(),
        });
        let skip = if processes { "Processes" } else { "Pid" };
        let choices = visibility
            .0
            .iter()
            .filter(|(key, _)| **key != skip)
            .map(|(key, show)| format!("{}{key}", if *show { "+" } else { "-" }));
        let text = widths.chain(choices).collect::<Vec<_>>().join(" ");
        (!text.is_empty()).then_some(text)
    }

    pub(super) fn has_widths(&self) -> bool {
        self.0.iter().any(|(_, w)| w.is_some())
    }
    pub(super) fn reset_widths(&mut self) {
        self.0.clear()
    }
    // Only replace the slots for keys in this layout. Other pages and newly
    // introduced fields retain their positions in the shared order.
    pub(super) fn merge_order(&mut self, layout: &Self) {
        let mut keys = layout.0.iter().map(|e| e.0);
        for (key, _) in &mut self.0 {
            if layout.0.iter().any(|e| e.0 == *key) {
                if let Some(next) = keys.next() {
                    *key = next;
                }
            }
        }
    }

    pub(super) fn order(&self, cols: &mut [TableCol]) {
        cols.sort_by_key(|c| {
            (
                !c.frozen(),
                self.0
                    .iter()
                    .position(|(k, _)| *k == c.key())
                    .unwrap_or(usize::MAX),
            )
        });
    }

    pub(super) fn apply(
        &self,
        cols: &mut [TableCol],
        table: f32,
        processes: bool,
        show_type: bool,
        visibility: &Visibility,
    ) {
        for (source, col) in cols.iter_mut().enumerate() {
            col.source = source;
            if let Some((_, Some(width))) = self.0.iter().find(|(key, _)| *key == col.key()) {
                col.width = width.clamp(col.minimum(), MAX_WIDTH);
            }
        }
        // Keep a scrollable area even when restoring a layout on a smaller display.
        let next = if processes { COL_PID } else { COL_PROCESSES };
        let frozen = if table > 0. {
            (table - next).max(MIN_NAME + MIN_WIDTH)
        } else {
            MAX_WIDTH
        };
        let kind = if show_type {
            cols[1].width = cols[1].width.min(frozen - cols[0].minimum());
            cols[1].width
        } else {
            0.
        };
        if !self
            .0
            .iter()
            .any(|&(key, width)| key == "Name" && width.is_some())
        {
            let others = cols[1 + usize::from(show_type)..]
                .iter()
                .filter(|c| visibility.visible(c.key(), true))
                .map(|c| c.width)
                .sum();
            cols[0].width = name_width(table, others, processes, kind);
        }
        cols[0].max_width = (frozen - kind).min(MAX_WIDTH);
        cols[0].width = cols[0].width.clamp(MIN_NAME, cols[0].max_width);
        if show_type {
            cols[1].max_width = (frozen - cols[0].width).min(MAX_WIDTH);
        }
        // Stable sort leaves newly available columns in their default order.
        self.order(cols);
    }

    // Columns absent from this sample (hardware, permissions, settings) keep
    // their place and width until they reappear.
    fn include(&mut self, cols: &[TableCol]) {
        for col in cols {
            if !self.0.iter().any(|(k, _)| *k == col.key()) {
                self.0.push((col.key(), None));
            }
        }
    }

    pub(super) fn resize(&mut self, cols: &[TableCol], widths: &[Pixels]) {
        for (col, &width) in cols.iter().zip(widths) {
            let width = f32::from(width);
            if col.width != width {
                self.set_width(cols, col.key(), width);
            }
        }
    }

    pub(super) fn set_width(&mut self, cols: &[TableCol], key: &'static str, width: f32) {
        self.include(cols);
        if let Some(entry) = self.0.iter_mut().find(|(k, _)| *k == key) {
            entry.1 = Some(width.min(MAX_WIDTH));
        }
    }

    pub(super) fn move_column(&mut self, cols: &[TableCol], from: usize, to: usize) {
        let (Some(src), Some(dst)) = (cols.get(from), cols.get(to)) else {
            return;
        };
        if src.frozen() != dst.frozen() {
            return;
        }
        self.include(cols);
        let index = |col: &TableCol| self.0.iter().position(|(k, _)| *k == col.key());
        if let (Some(from), Some(to)) = (index(src), index(dst)) {
            let entry = self.0.remove(from);
            self.0.insert(to, entry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn traffic_can_keep_the_counter_active_without_the_raw_column() {
        let mut layout = Visibility::default();
        assert!(layout.uses_cache(true));
        assert!(!layout.uses_cache(false));
        layout.toggle("CacheMisses", true);
        assert!(!layout.uses_cache(true));
        layout.toggle("MemoryTraffic", false);
        let mut saved = Visibility::default();
        Layout::parse_for(
            &Layout::default().format_for(&layout, false).unwrap(),
            &mut saved,
        );
        assert!(saved.uses_cache(true));
        assert!(saved.uses_cache(false));
    }

    fn columns() -> Vec<TableCol> {
        [
            Some(Column::Name),
            Some(Column::Kind),
            Some(Column::Processes),
            Some(Column::User),
            Some(Column::Cpu),
            None,
        ]
        .into_iter()
        .map(|sort| TableCol::new(sort, "translated", 80., None))
        .collect()
    }

    #[test]
    fn reordering_preserves_cell_sources_widths_and_frozen_regions() {
        let mut layout = Layout::default();
        let mut cols = columns();
        layout.apply(&mut cols, 1000., false, true, &Visibility::default());
        layout.resize(
            &cols,
            &[px(597.), px(80.), px(80.), px(80.), px(124.5), px(80.)],
        );
        layout.move_column(&cols, 4, 2);
        layout.move_column(&cols, 1, 0);
        layout.move_column(&cols, 5, 0);
        let mut restored = columns();
        Layout::parse(&layout.format().unwrap()).apply(
            &mut restored,
            1000.,
            false,
            true,
            &Visibility::default(),
        );
        assert_eq!(
            restored.iter().map(|c| c.source).collect::<Vec<_>>(),
            [1, 0, 4, 2, 3, 5]
        );
        assert_eq!(restored[2].sort, Some(Column::Cpu));
        assert_eq!(restored[2].width, 124.5);
        assert_eq!(restored[1].width, 552.5);
    }

    #[test]
    fn hidden_columns_keep_their_width_and_return_in_order() {
        let mut layout = Layout::parse("Name Kind Processes User:182 Cpu Bar");
        let mut subset = columns();
        subset.remove(3);
        subset.remove(1);
        layout.apply(&mut subset, 800., false, false, &Visibility::default());
        assert_eq!(subset[2].source, 2);
        layout.move_column(&subset, 3, 2);
        let mut all = columns();
        layout.apply(&mut all, 800., false, true, &Visibility::default());
        assert_eq!(all[3].width, 182.);
        assert_eq!(all[4].sort, None);
        assert_eq!(all[5].source, 4);
    }

    #[test]
    fn invalid_widths_and_large_frozen_columns_leave_room_to_scroll() {
        let layout = Layout::parse("Cpu:NaN Cpu:200 Unknown:88 Kind:400 Name:220 User:inf Bar:-1");
        let mut cols = columns();
        layout.apply(&mut cols, 300., false, true, &Visibility::default());
        assert_eq!(cols[0].sort, Some(Column::Kind));
        assert_eq!(cols[1].sort, Some(Column::Name));
        assert!(cols[0].width + cols[1].width <= 300. - COL_PROCESSES);
        assert_eq!(cols[0].max_width, cols[0].width);
        assert_eq!(cols[1].max_width, cols[1].width);
        assert!(cols[2..].iter().all(|c| c.width == 80.));
        let mut wider = columns();
        layout.apply(&mut wider, 1400., false, true, &Visibility::default());
        assert_eq!(wider[0].width, 400.);
        assert_eq!(wider[1].width, 220.);
    }
}
