use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileRecord {
    pub hash: String,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snapshot {
    pub id: String,
    pub captured_ms: u64,
    pub label: String,
    pub files: BTreeMap<String, FileRecord>,
    pub directories: BTreeSet<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotSummary {
    pub id: String,
    pub captured_ms: u64,
    pub label: String,
    pub files: usize,
    pub bytes: u64,
    pub warnings: usize,
}

impl Snapshot {
    pub fn summary(&self) -> SnapshotSummary {
        SnapshotSummary {
            id: self.id.clone(),
            captured_ms: self.captured_ms,
            label: self.label.clone(),
            files: self.files.len(),
            bytes: self
                .files
                .values()
                .map(|file| file.bytes)
                .fold(0, u64::saturating_add),
            warnings: self.warnings.len(),
        }
    }
}
