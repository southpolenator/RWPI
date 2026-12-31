//! Immutable snapshot rows and their cached ascending order. Only background
//! tasks touch the sort cache. The drawing code reads the rows directly.
use super::{basename, Col, Filter, ListColumn, ProcessId, Snapshot};
use rwpi_data::model::open_files::Uses;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
};

pub(super) struct Path {
    pub display: Arc<str>,
    pub folded: String,
    name_start: usize,
}

impl Path {
    pub fn name(&self) -> &str {
        &self.folded[self.name_start..]
    }
}

pub(super) struct Owner {
    pub id: ProcessId,
    pub display: Arc<str>,
    pub folded: String,
    pub pid: String,
}

pub(super) struct Row {
    pub path: Arc<Path>,
    pub owner: Arc<Owner>,
    pub uses: Uses,
}

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Totals {
    pub handles: usize,
    pub mappings: usize,
}

impl Totals {
    fn add(&mut self, row: &Row) {
        self.handles += row.uses.handles;
        self.mappings += row.uses.mappings;
    }
}

pub(super) struct Selection {
    pub indices: Vec<usize>,
    pub totals: Totals,
}

struct Order {
    column: Col,
    ascending: Vec<usize>,
}

pub(super) struct Index {
    pub rows: Arc<Vec<Row>>,
    pub unreadable: usize,
    pub truncated: bool,
    totals: Totals,
    order: Mutex<Option<Order>>,
}

impl Index {
    pub fn prepare(snapshot: Snapshot, cancelled: impl Fn() -> bool) -> Option<Self> {
        let mut paths: HashMap<Arc<str>, Arc<Path>> = HashMap::new();
        let mut owners = HashMap::new();
        let mut totals = Totals::default();
        let mut rows = Vec::with_capacity(snapshot.rows.len());
        for (i, file) in snapshot.rows.into_iter().enumerate() {
            if i % 1024 == 0 && cancelled() {
                return None;
            }
            let owner = owners.entry(file.owner).or_insert_with(|| {
                Arc::new(Owner {
                    id: file.owner,
                    folded: file.process.to_lowercase(),
                    display: file.process,
                    pid: file.owner.pid.to_string(),
                })
            });
            // Keep display spelling, including case, even on case-sensitive volumes.
            let path = if let Some(path) = paths.get(file.path.as_str()) {
                path.clone()
            } else {
                let folded = file.path.to_lowercase();
                let name_start = folded.len() - basename(&folded).len();
                let path = Arc::new(Path {
                    display: file.path.into(),
                    folded,
                    name_start,
                });
                paths.insert(path.display.clone(), path.clone());
                path
            };
            let row = Row {
                path,
                owner: owner.clone(),
                uses: file.uses,
            };
            totals.add(&row);
            rows.push(row);
        }
        Some(Self {
            rows: Arc::new(rows),
            unreadable: snapshot.unreadable,
            truncated: snapshot.truncated,
            totals,
            order: Mutex::default(),
        })
    }

    pub fn select(
        &self,
        (column, descending): (Col, bool),
        filter: &Filter,
        cancelled: impl Fn() -> bool,
    ) -> Option<Selection> {
        // A new keystroke can arrive during a sort. Finish that sort once
        // and reuse it for the latest query, skipping obsolete filters.
        let mut cache = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if cancelled() {
            return None;
        }
        if cache.as_ref().is_none_or(|order| order.column != column) {
            let mut ascending: Vec<_> = (0..self.rows.len()).collect();
            ascending.sort_unstable_by(|&a, &b| column.compare(&self.rows[a], &self.rows[b]));
            *cache = Some(Order { column, ascending });
        }
        let order = &cache.as_ref()?.ascending;
        if cancelled() {
            return None;
        }
        let mut selection = if filter.query.is_empty() && !filter.exact {
            Selection {
                indices: order.clone(),
                totals: self.totals,
            }
        } else {
            // Read the snapshot sequentially, then visit only the compact
            // match flags in sort order. Many rows share an owner or path.
            let mut hits = Vec::with_capacity(self.rows.len());
            let mut count = 0;
            let mut totals = Totals::default();
            for (i, row) in self.rows.iter().enumerate() {
                if i % 1024 == 0 && cancelled() {
                    return None;
                }
                let matched = Col::matches(row, filter);
                if matched {
                    count += 1;
                    totals.add(row);
                }
                hits.push(matched);
            }
            let mut indices = Vec::with_capacity(count);
            indices.extend(order.iter().copied().filter(|&i| hits[i]));
            Selection { indices, totals }
        };
        if descending {
            selection.indices.reverse();
        }
        Some(selection)
    }
}
