use crate::Vault;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
};

const READ_BUFFER_SIZE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditReport {
    /// Number of snapshot summaries returned by the vault, including ones that could not be read.
    pub snapshots: usize,
    /// Number of file records in snapshots that could be read.
    pub files: usize,
    /// Number of unique blob hashes referenced by readable snapshots.
    pub blobs: usize,
    /// Number of bytes streamed while checking unique blobs, including partial reads.
    pub bytes: u64,
    /// Snapshot and blob integrity failures, in snapshot history order.
    pub issues: Vec<AuditIssue>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuditIssue {
    SnapshotUnavailable {
        snapshot_id: String,
        message: String,
    },
    BlobPathError {
        hash: String,
        snapshot_id: String,
        path: String,
        message: String,
    },
    MissingBlob {
        hash: String,
        snapshot_id: String,
        path: String,
    },
    BlobOpenError {
        hash: String,
        snapshot_id: String,
        path: String,
        message: String,
    },
    BlobReadError {
        hash: String,
        snapshot_id: String,
        path: String,
        bytes_read: u64,
        message: String,
    },
    HashMismatch {
        hash: String,
        actual_hash: String,
        snapshot_id: String,
        path: String,
    },
    SizeMismatch {
        hash: String,
        expected_bytes: u64,
        actual_bytes: u64,
        snapshot_id: String,
        path: String,
    },
    ConflictingSizes {
        hash: String,
        first_expected_bytes: u64,
        conflicting_expected_bytes: u64,
        first_snapshot_id: String,
        first_path: String,
        conflicting_snapshot_id: String,
        conflicting_path: String,
    },
}

struct FirstReference {
    expected_bytes: u64,
    snapshot_id: String,
    path: String,
    conflict_reported: bool,
}

struct HashReadError {
    source: io::Error,
    bytes_read: u64,
}

/// Verify snapshots and their referenced content-addressed blobs without changing vault data.
///
/// History is processed in the order returned by the vault (newest first). Each unique hash is
/// opened and streamed once, using a fixed-size buffer; references to the same hash are checked
/// for conflicting recorded sizes without retaining the snapshots or blob contents.
pub fn verify(vault: &Vault) -> anyhow::Result<AuditReport> {
    let snapshot_ids = vault.snapshot_ids()?;
    let mut report = AuditReport {
        snapshots: snapshot_ids.len(),
        files: 0,
        blobs: 0,
        bytes: 0,
        issues: Vec::new(),
    };
    let mut first_references: HashMap<String, FirstReference> = HashMap::new();

    for snapshot_id in snapshot_ids {
        let snapshot = match vault.snapshot(&snapshot_id) {
            Ok(snapshot) => snapshot,
            Err(error) => {
                report.issues.push(AuditIssue::SnapshotUnavailable {
                    snapshot_id,
                    message: format!("{error:#}"),
                });
                continue;
            }
        };

        for (path, file_record) in snapshot.files {
            report.files = report.files.saturating_add(1);
            if let Some(first) = first_references.get_mut(&file_record.hash) {
                if first.expected_bytes != file_record.bytes && !first.conflict_reported {
                    first.conflict_reported = true;
                    report.issues.push(AuditIssue::ConflictingSizes {
                        hash: file_record.hash,
                        first_expected_bytes: first.expected_bytes,
                        conflicting_expected_bytes: file_record.bytes,
                        first_snapshot_id: first.snapshot_id.clone(),
                        first_path: first.path.clone(),
                        conflicting_snapshot_id: snapshot.id.clone(),
                        conflicting_path: path,
                    });
                }
                continue;
            }

            report.blobs = report.blobs.saturating_add(1);
            first_references.insert(
                file_record.hash.clone(),
                FirstReference {
                    expected_bytes: file_record.bytes,
                    snapshot_id: snapshot.id.clone(),
                    path: path.clone(),
                    conflict_reported: false,
                },
            );

            let blob_path = match vault.blob_path(&file_record.hash) {
                Ok(blob_path) => blob_path,
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|error| error.kind() == io::ErrorKind::NotFound) =>
                {
                    report.issues.push(AuditIssue::MissingBlob {
                        hash: file_record.hash,
                        snapshot_id: snapshot.id.clone(),
                        path,
                    });
                    continue;
                }
                Err(error) => {
                    report.issues.push(AuditIssue::BlobPathError {
                        hash: file_record.hash,
                        snapshot_id: snapshot.id.clone(),
                        path,
                        message: format!("{error:#}"),
                    });
                    continue;
                }
            };

            let blob = match File::open(&blob_path) {
                Ok(blob) => blob,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    report.issues.push(AuditIssue::MissingBlob {
                        hash: file_record.hash,
                        snapshot_id: snapshot.id.clone(),
                        path,
                    });
                    continue;
                }
                Err(error) => {
                    report.issues.push(AuditIssue::BlobOpenError {
                        hash: file_record.hash,
                        snapshot_id: snapshot.id.clone(),
                        path,
                        message: error.to_string(),
                    });
                    continue;
                }
            };

            let (actual_hash, actual_bytes) = match hash_reader(blob) {
                Ok(result) => result,
                Err(error) => {
                    report.bytes = report.bytes.saturating_add(error.bytes_read);
                    report.issues.push(AuditIssue::BlobReadError {
                        hash: file_record.hash,
                        snapshot_id: snapshot.id.clone(),
                        path,
                        bytes_read: error.bytes_read,
                        message: error.source.to_string(),
                    });
                    continue;
                }
            };
            report.bytes = report.bytes.saturating_add(actual_bytes);

            if actual_hash != file_record.hash {
                report.issues.push(AuditIssue::HashMismatch {
                    hash: file_record.hash.clone(),
                    actual_hash,
                    snapshot_id: snapshot.id.clone(),
                    path: path.clone(),
                });
            }
            if actual_bytes != file_record.bytes {
                report.issues.push(AuditIssue::SizeMismatch {
                    hash: file_record.hash,
                    expected_bytes: file_record.bytes,
                    actual_bytes,
                    snapshot_id: snapshot.id.clone(),
                    path,
                });
            }
        }
    }

    Ok(report)
}

fn hash_reader(mut reader: impl Read) -> Result<(String, u64), HashReadError> {
    let mut hasher = blake3::Hasher::new();
    let mut buffer = [0_u8; READ_BUFFER_SIZE];
    let mut bytes_read = 0_u64;

    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(source) => return Err(HashReadError { source, bytes_read }),
        };
        hasher.update(&buffer[..count]);
        bytes_read = bytes_read.saturating_add(count as u64);
    }

    Ok((hasher.finalize().to_hex().to_string(), bytes_read))
}
