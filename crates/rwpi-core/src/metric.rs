//! Identifiers and metadata for the metrics RWPI tracks.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetricKind {
    CpuTotal,
    CpuPerCore(u16),
    MemoryUsed,
    DiskRead,
    DiskWrite,
    NetRx,
    NetTx,
    GpuUtilization,
}
