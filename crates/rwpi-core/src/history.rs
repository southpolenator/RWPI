//! Time series of a view's chart: points over a bounded span, with gaps where
//! sampling paused.

use std::time::{Duration, Instant};

/// A point of a [`History`]: when it was taken, and the sampling interval then.
pub trait Timed {
    fn at(&self) -> Instant;
    /// A longer pause than a few intervals before the next point is a gap.
    fn interval(&self) -> Duration;
}

/// Points over the last `span`, oldest first. Gaps mark time without samples.
#[derive(Debug, Clone)]
pub struct History<P> {
    span: Duration,
    points: Vec<P>,
}

impl<P: Timed> History<P> {
    pub fn new(span: Duration) -> Self {
        Self {
            span,
            points: Vec::new(),
        }
    }

    pub fn span(&self) -> Duration {
        self.span
    }

    /// Appends a point and drops those older than `span` before it, except the last
    /// of them, so a chart of the span starts at its left edge.
    pub fn push(&mut self, point: P) {
        if let Some(cutoff) = point.at().checked_sub(self.span) {
            let older = self.points.partition_point(|p| p.at() < cutoff);
            self.points.drain(..older.saturating_sub(1));
        }
        self.points.push(point);
    }

    pub fn points(&self) -> &[P] {
        &self.points
    }

    /// Runs of consecutive points; a run ends where samples are further apart than
    /// [`GAP_INTERVALS`] sampling intervals (the view was hidden, or the UI was too
    /// busy to take them). A chart draws each run separately, so gaps stay empty.
    pub fn runs(&self) -> impl Iterator<Item = &[P]> {
        self.points.chunk_by(|a, b| !is_gap(a, b))
    }

    /// The point nearest to `at`, unless that is in a gap.
    pub fn nearest(&self, at: Instant) -> Option<&P> {
        let distance = |p: &P| {
            p.at()
                .saturating_duration_since(at)
                .max(at.saturating_duration_since(p.at()))
        };
        let nearest = self.points.iter().min_by_key(|p| distance(p))?;
        (distance(nearest) <= nearest.interval() * GAP_INTERVALS / 2).then_some(nearest)
    }
}

/// Samples further apart than this many sampling intervals leave a gap.
pub const GAP_INTERVALS: u32 = 3;

fn is_gap<P: Timed>(a: &P, b: &P) -> bool {
    b.at().saturating_duration_since(a.at()) > a.interval().max(b.interval()) * GAP_INTERVALS
}
