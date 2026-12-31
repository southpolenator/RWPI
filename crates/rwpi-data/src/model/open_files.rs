//! A point-in-time observation of file use. Neither count proves a sharing violation.
use super::process_map::ProcessId;
use std::sync::Arc;

#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Uses {
    pub handles: usize,
    /// File-backed views, including loaded executable images.
    pub mappings: usize,
}

#[derive(Debug, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct OpenFile {
    pub owner: ProcessId,
    pub process: Arc<str>,
    pub path: String,
    pub uses: Uses,
}

#[derive(Debug, Default, rkyv::Archive, rkyv::Serialize, rkyv::Deserialize)]
pub struct Snapshot {
    pub rows: Vec<OpenFile>,
    /// Processes for which at least one kind of evidence could not be checked.
    pub unreadable: usize,
    pub truncated: bool,
}
