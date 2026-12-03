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

    pub fn push(&mut self, sample: Sample) {
        let q = self.series.entry(sample.metric).or_default();
        if q.len() == self.capacity {
            q.pop_front();
        }
        q.push_back(sample);
    }

    pub fn series(&self, metric: MetricKind) -> impl Iterator<Item = &Sample> {
        self.series.get(&metric).into_iter().flatten()
    }
}
