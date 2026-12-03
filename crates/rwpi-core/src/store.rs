//! Bounded in-memory time-series storage.

use std::collections::{HashMap, VecDeque};

use crate::{metric::MetricKind, sample::Sample};

pub struct Store {
    capacity: usize,
    series: HashMap<MetricKind, VecDeque<Sample>>,
}

impl Store {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            series: HashMap::new(),
        }
    }

    /// Appends a sample, evicting the oldest one of the same metric when full.
    /// A store with zero capacity keeps nothing.
    pub fn push(&mut self, sample: Sample) {
        if self.capacity == 0 {
            return;
        }
        let q = self.series.entry(sample.metric).or_default();
        if q.len() == self.capacity {
            q.pop_front();
        }
        q.push_back(sample);
    }

    /// Samples of `metric`, oldest first.
    pub fn series(&self, metric: MetricKind) -> impl Iterator<Item = &Sample> {
        self.series.get(&metric).into_iter().flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use super::*;

    fn sample(metric: MetricKind, value: f64) -> Sample {
        Sample {
            metric,
            timestamp: SystemTime::UNIX_EPOCH,
            value,
        }
    }

    fn values(store: &Store, metric: MetricKind) -> Vec<f64> {
        store.series(metric).map(|s| s.value).collect()
    }

    #[test]
    fn evicts_oldest_when_full() {
        let mut store = Store::new(2);
        for v in [1.0, 2.0, 3.0] {
            store.push(sample(MetricKind::CpuTotal, v));
        }
        assert_eq!(values(&store, MetricKind::CpuTotal), [2.0, 3.0]);
    }

    #[test]
    fn metrics_are_independent() {
        let mut store = Store::new(1);
        store.push(sample(MetricKind::CpuTotal, 1.0));
        store.push(sample(MetricKind::MemoryUsed, 2.0));
        assert_eq!(values(&store, MetricKind::CpuTotal), [1.0]);
        assert_eq!(values(&store, MetricKind::MemoryUsed), [2.0]);
    }

    #[test]
    fn unknown_metric_is_empty() {
        let store = Store::new(4);
        assert!(values(&store, MetricKind::NetRx).is_empty());
    }

    #[test]
    fn zero_capacity_keeps_nothing() {
        let mut store = Store::new(0);
        store.push(sample(MetricKind::CpuTotal, 1.0));
        store.push(sample(MetricKind::CpuTotal, 2.0));
        assert!(values(&store, MetricKind::CpuTotal).is_empty());
    }
}
