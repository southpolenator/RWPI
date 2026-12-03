use std::time::SystemTime;

use crate::metric::MetricKind;

#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub metric: MetricKind,
    pub timestamp: SystemTime,
    pub value: f64,
}
