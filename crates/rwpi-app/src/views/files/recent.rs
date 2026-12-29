//! Rolling rates use the elapsed time of samples that ended within the
//! window, including quiet intervals. Gaps while the page is closed add no time.
use super::{Row, RowKey};
use rwpi_data::model::disk::FileIo;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

const WINDOW: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 8 * FileIo::MAX_ROWS;

struct Sample {
    end: Instant,
    span: Duration,
    rows: Vec<Row>,
    incomplete: bool,
    truncated: bool,
}

#[derive(Default)]
pub(super) struct Recent {
    samples: VecDeque<Sample>,
    entries: usize,
    discarded: Option<Instant>,
    pub(super) incomplete: bool,
    pub(super) truncated: bool,
}

impl Recent {
    pub(super) fn push(&mut self, now: Instant, span: Duration, rows: &[Row], io: &FileIo) {
        while let Some(first) = self.samples.front() {
            let expired = now.duration_since(first.end) >= WINDOW;
            if !expired && self.entries + rows.len() <= MAX_ENTRIES {
                break;
            }
            if !expired {
                self.discarded = Some(first.end);
            }
            self.entries -= first.rows.len();
            self.samples.pop_front();
        }
        if !io.resolved.is_empty() {
            for sample in &mut self.samples {
                for row in &mut sample.rows {
                    row.resolve(io);
                }
            }
        }
        self.entries += rows.len();
        self.samples.push_back(Sample {
            end: now,
            span,
            rows: rows.to_vec(),
            incomplete: io.incomplete(),
            truncated: io.truncated,
        });
    }

    pub(super) fn list(&mut self) -> Arc<Vec<Row>> {
        let mut indices: HashMap<RowKey, usize> = HashMap::new();
        let mut result: Vec<Row> = Vec::new();
        // Include the full span of the oldest retained sample because we
        // also count all its bytes, even if it straddles the window edge.
        let span = self.samples.iter().map(|s| s.span).sum::<Duration>();
        self.incomplete = self.samples.iter().any(|s| s.incomplete);
        self.truncated = self.samples.iter().any(|s| s.truncated)
            || self
                .discarded
                .zip(self.samples.back())
                .is_some_and(|(t, s)| s.end.duration_since(t) < WINDOW);
        // Prefer recent activity if the row limit is reached.
        for row in self.samples.iter().rev().flat_map(|s| &s.rows) {
            let key = row.identity();
            if let Some(&index) = indices.get(&key) {
                result[index].stats.add(row.stats);
            } else if result.len() < FileIo::MAX_ROWS {
                indices.insert(key, result.len());
                result.push(Row {
                    span: Some(span),
                    ..row.clone()
                });
            } else {
                self.truncated = true;
            }
        }
        Arc::new(result)
    }
}
