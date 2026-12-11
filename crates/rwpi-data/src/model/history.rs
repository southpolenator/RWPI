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

    /// The points, to complete them with what needs the points before them.
    pub fn points_mut(&mut self) -> &mut [P] {
        &mut self.points
    }

    /// Puts `older` points (oldest first: the RWPI service's history from before
    /// this process sampled) in front of the history's own. Only those older
    /// than its first point are taken, and the span is kept as [`push`](Self::push)
    /// keeps it.
    pub fn merge_older(&mut self, older: impl IntoIterator<Item = P>) {
        let first = self.points.first().map(Timed::at);
        let mut merged: Vec<P> = older
            .into_iter()
            .filter(|p| first.is_none_or(|first| p.at() < first))
            .collect();
        if merged.is_empty() {
            return;
        }
        merged.append(&mut self.points);
        let newest = merged.last().map(Timed::at);
        if let Some(cutoff) = newest.and_then(|newest| newest.checked_sub(self.span)) {
            let older = merged.partition_point(|p| p.at() < cutoff);
            merged.drain(..older.saturating_sub(1));
        }
        self.points = merged;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq)]
    struct Point(Instant);

    impl Timed for Point {
        fn at(&self) -> Instant {
            self.0
        }

        fn interval(&self) -> Duration {
            Duration::from_secs(1)
        }
    }

    #[test]
    fn older_points_go_in_front_and_the_span_is_kept() {
        let start = Instant::now();
        let at = |s: u64| Point(start + Duration::from_secs(s));
        let mut history = History::new(Duration::from_secs(10));
        for s in 20..23 {
            history.push(at(s));
        }
        // The service sampled 5..=21: only what is older than the own 20 counts,
        // and the span (10 s before the newest, 22) keeps 12 onwards plus one.
        history.merge_older((5..=21).map(at));
        let seconds: Vec<u64> = history
            .points()
            .iter()
            .map(|p| p.0.duration_since(start).as_secs())
            .collect();
        assert_eq!(seconds, [11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22]);
        // Into an empty history: all of it, as pushed.
        let mut empty = History::new(Duration::from_secs(100));
        empty.merge_older((0..3).map(at));
        assert_eq!(empty.points().len(), 3);
    }
}
