use crate::{Change, ChangeKind, Snapshot, SnapshotSummary, Vault, compare, verify};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

const LOOKBACK_LIMIT: usize = 64;
const EVIDENCE_LIMIT: usize = 6;

#[derive(Clone, Debug, Serialize)]
pub struct Answer {
    pub heading: String,
    pub detail: String,
    pub evidence: Vec<Evidence>,
    pub action: Option<Review>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Evidence {
    pub label: String,
    pub detail: String,
    pub checkpoint: Option<String>,
    pub change: Option<ChangeKind>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Review {
    pub before: Option<String>,
    pub after: String,
    pub filter: Option<ChangeKind>,
}

enum Question<'a> {
    Summary,
    Filter(ChangeKind),
    Find(&'a str),
    Recover,
    Largest,
    Verify,
    Help,
}

pub fn ask(
    vault: &Vault,
    history: &[SnapshotSummary],
    before_id: Option<&str>,
    after_id: &str,
    question: &str,
) -> Result<Answer> {
    ensure!(
        question.chars().count() <= 350,
        "Keep the question within 350 characters."
    );
    match interpret(question) {
        Question::Find(needle) => find(vault, history, needle),
        Question::Help => Ok(Answer {
            heading: "Search saved checkpoints".into(),
            detail: "Enter a filename, or use “what changed?”, “what moved?” or “verify vault”."
                .into(),
            evidence: Vec::new(),
            action: None,
        }),
        Question::Verify => {
            let audit = verify(vault)?;
            let issue_count = audit.issues.len();
            Ok(Answer {
                heading: if issue_count == 0 {
                    "Vault verified".into()
                } else {
                    format!(
                        "{} found",
                        quantity(issue_count, "integrity issue", "integrity issues")
                    )
                },
                detail: format!(
                    "Checked {} across {}. {}.",
                    quantity(audit.blobs, "stored file version", "stored file versions"),
                    quantity(audit.snapshots, "checkpoint", "checkpoints"),
                    if issue_count == 0 {
                        "All referenced data matched its recorded hash and size"
                    } else {
                        "Use the vault integrity report for the affected paths"
                    }
                ),
                evidence: Vec::new(),
                action: None,
            })
        }
        Question::Largest => largest(&vault.snapshot(after_id)?),
        query => {
            let after = vault.snapshot(after_id)?;
            let before = before_id.map(|id| vault.snapshot(id)).transpose()?;
            Ok(comparison(before.as_ref(), &after, query))
        }
    }
}

fn interpret(question: &str) -> Question<'_> {
    let raw = question.trim().trim_end_matches(['?', '!']).trim();
    let lower = raw.to_lowercase();
    for command in ["find ", "locate ", "search for ", "where is ", "where did "] {
        if lower.starts_with(command) {
            let needle = raw[command.len()..].trim();
            let needle = if command == "where did " && needle.len() > 3 && lower.ends_with(" go") {
                &needle[..needle.len() - 3]
            } else {
                needle
            };
            let needle = needle.trim().trim_matches(['"', '\'']);
            if !needle.is_empty() {
                return Question::Find(needle);
            }
        }
    }
    let path = raw.trim_matches(['"', '\'']);
    let has_extension = path.rsplit_once('.').is_some_and(|(_, extension)| {
        !extension.is_empty()
            && extension.len() <= 10
            && extension.chars().all(char::is_alphanumeric)
    });
    if path.contains(['/', '\\']) || has_extension {
        return Question::Find(path);
    }
    let words: BTreeSet<_> = lower.split(|c: char| !c.is_alphanumeric()).collect();
    if words.contains("verify") || words.contains("integrity") || words.contains("corrupt") {
        Question::Verify
    } else if ["recover", "restore", "rewind"]
        .into_iter()
        .any(|word| words.contains(word))
    {
        Question::Recover
    } else if ["largest", "biggest", "size"]
        .into_iter()
        .any(|word| words.contains(word))
    {
        Question::Largest
    } else if ["removed", "deleted", "missing"]
        .into_iter()
        .any(|word| words.contains(word))
    {
        Question::Filter(ChangeKind::Removed)
    } else if ["moved", "renamed", "rename"]
        .into_iter()
        .any(|word| words.contains(word))
    {
        Question::Filter(ChangeKind::Moved)
    } else if words.contains("added") || words.contains("new") {
        Question::Filter(ChangeKind::Added)
    } else if words.contains("modified") || words.contains("overwritten") {
        Question::Filter(ChangeKind::Modified)
    } else if [
        "changed",
        "changes",
        "compare",
        "summary",
        "happened",
        "summarize",
    ]
    .into_iter()
    .any(|word| words.contains(word))
    {
        Question::Summary
    } else if raw.is_empty() || lower == "help" {
        Question::Help
    } else {
        Question::Find(path)
    }
}

fn comparison(before: Option<&Snapshot>, after: &Snapshot, query: Question<'_>) -> Answer {
    let baseline = before
        .map(|snapshot| snapshot.label.as_str())
        .unwrap_or("the empty state");
    let receipt = format!("Compared {baseline} with {}.", after.label);
    let empty = Snapshot {
        id: String::new(),
        captured_ms: 0,
        label: String::new(),
        files: BTreeMap::new(),
        directories: BTreeSet::new(),
        warnings: Vec::new(),
    };
    let reference = before.unwrap_or(&empty);
    let changes = compare(reference, after);
    let filter = match query {
        Question::Filter(kind) => Some(kind),
        _ => None,
    };
    let mut review = Some(Review {
        before: before.map(|snapshot| snapshot.id.clone()),
        after: after.id.clone(),
        filter,
    });
    let (heading, detail) = match query {
        Question::Recover if before.is_none() => {
            review = None;
            ("Choose an earlier checkpoint".into(), "The comparison starts from an empty state. Select a saved checkpoint with the files you want to recover.".into())
        }
        Question::Recover => (
            format!("Review {baseline}"),
            format!(
                "{baseline} is the earlier checkpoint in this comparison. Inspect its files, then choose Restore before checkpoint to create a verified copy in a fresh folder."
            ),
        ),
        Question::Filter(kind) => {
            let count = changes.iter().filter(|change| change.kind == kind).count();
            let (one, many) = match kind {
                ChangeKind::Added => ("file added", "files added"),
                ChangeKind::Removed => ("file removed", "files removed"),
                ChangeKind::Modified => ("file modified", "files modified"),
                ChangeKind::Moved => ("file moved", "files moved"),
            };
            (quantity(count, one, many), receipt)
        }
        _ => {
            let mut counts = [0; 4];
            for change in &changes {
                counts[kind_index(change.kind)] += 1;
            }
            let directory_changes = reference
                .directories
                .symmetric_difference(&after.directories)
                .count();
            let [added, removed, modified, moved] = counts;
            let detail = format!(
                "{added} added, {removed} removed, {modified} modified, and {moved} moved. {receipt}"
            );
            let detail = if directory_changes == 0 {
                detail
            } else {
                format!(
                    "{detail} The directory lists differ in {}.",
                    quantity(directory_changes, "path", "paths")
                )
            };
            (
                quantity(changes.len(), "file changed", "files changed"),
                detail,
            )
        }
    };
    let evidence = changes
        .iter()
        .filter(|change| filter.is_none_or(|kind| change.kind == kind))
        .take(EVIDENCE_LIMIT)
        .map(change_evidence)
        .collect();
    Answer {
        heading,
        detail,
        evidence,
        action: review,
    }
}

fn kind_index(kind: ChangeKind) -> usize {
    match kind {
        ChangeKind::Added => 0,
        ChangeKind::Removed => 1,
        ChangeKind::Modified => 2,
        ChangeKind::Moved => 3,
    }
}

fn change_evidence(change: &Change) -> Evidence {
    let detail = match (&change.kind, &change.before_path) {
        (ChangeKind::Added, _) => "Added".into(),
        (ChangeKind::Removed, _) => "Removed".into(),
        (ChangeKind::Modified, _) => "Modified".into(),
        (ChangeKind::Moved, Some(path)) => format!("Moved from {path}"),
        (ChangeKind::Moved, None) => "Moved".into(),
    };
    Evidence {
        label: change.path.clone(),
        detail,
        checkpoint: None,
        change: Some(change.kind),
    }
}

fn find(vault: &Vault, history: &[SnapshotSummary], needle: &str) -> Result<Answer> {
    let terms = needle.to_lowercase().replace('\\', "/");
    let mut found = BTreeMap::new();
    let mut unreadable = 0;
    for summary in history.iter().take(LOOKBACK_LIMIT) {
        let Ok(snapshot) = vault.snapshot(&summary.id) else {
            unreadable += 1;
            continue;
        };
        for path in snapshot.files.keys() {
            let normalized = path.to_lowercase();
            let basename = normalized.rsplit('/').next().unwrap_or(&normalized);
            let score = if normalized == terms {
                3
            } else if basename == terms {
                2
            } else if normalized.contains(&terms) {
                1
            } else {
                continue;
            };
            if found.len() < EVIDENCE_LIMIT || found.contains_key(path) {
                found
                    .entry(path.clone())
                    .or_insert_with(|| (score, summary));
            } else if let Some((lowest, _)) = found
                .iter()
                .min_by_key(|(_, (score, summary))| (*score, summary.captured_ms))
            {
                if found[lowest].0 < score {
                    let lowest = lowest.clone();
                    found.remove(&lowest);
                    found.insert(path.clone(), (score, summary));
                }
            }
        }
    }
    let mut results: Vec<_> = found.into_iter().collect();
    results.sort_by_key(|(_, (rank, summary))| {
        (
            std::cmp::Reverse(*rank),
            std::cmp::Reverse(summary.captured_ms),
        )
    });
    let evidence = results
        .into_iter()
        .map(|(path, (_, summary))| Evidence {
            label: path,
            detail: format!("Last seen in {}", summary.label),
            checkpoint: Some(summary.id.clone()),
            change: None,
        })
        .collect::<Vec<_>>();
    let scanned = history.len().min(LOOKBACK_LIMIT) - unreadable;
    let skipped = history.len().saturating_sub(scanned);
    let detail = if skipped == 0 {
        format!(
            "Searched {} for {needle}.",
            quantity(scanned, "saved checkpoint", "saved checkpoints")
        )
    } else {
        format!(
            "Searched {} for {needle}. {} outside the scan or unreadable.",
            quantity(scanned, "saved checkpoint", "saved checkpoints"),
            quantity(skipped, "checkpoint", "checkpoints")
        )
    };
    Ok(Answer {
        heading: if evidence.is_empty() {
            "No matching saved path".into()
        } else {
            "Latest matching file versions".into()
        },
        detail,
        evidence,
        action: None,
    })
}

fn largest(snapshot: &Snapshot) -> Result<Answer> {
    let mut files: Vec<_> = snapshot.files.iter().collect();
    files.sort_by_key(|(path, record)| (std::cmp::Reverse(record.bytes), *path));
    Ok(Answer {
        heading: "Largest files in the comparison checkpoint".into(),
        detail: format!("File sizes in {}.", snapshot.label),
        evidence: files
            .into_iter()
            .take(EVIDENCE_LIMIT)
            .map(|(path, record)| Evidence {
                label: path.clone(),
                detail: format!("{} bytes", record.bytes),
                checkpoint: Some(snapshot.id.clone()),
                change: None,
            })
            .collect(),
        action: None,
    })
}

fn quantity(count: usize, singular: &str, plural: &str) -> String {
    format!("{count} {}", if count == 1 { singular } else { plural })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_quoted_unicode_paths_and_where_did_questions() {
        assert!(matches!(
            interpret("Find \"Logs/Árbol.md\""),
            Question::Find("Logs/Árbol.md")
        ));
        assert!(matches!(
            interpret("Where did \"Árbol.md\" GO?"),
            Question::Find("Árbol.md")
        ));
        assert!(matches!(interpret("where did go"), Question::Find("go")));
        assert!(matches!(
            interpret("Missing readings.csv"),
            Question::Find("Missing readings.csv")
        ));
    }

    #[test]
    fn reports_empty_reference_without_proposing_a_restore() {
        let after = Snapshot {
            id: "new".into(),
            captured_ms: 1,
            label: "First".into(),
            files: BTreeMap::new(),
            directories: BTreeSet::from(["Empty directory".into()]),
            warnings: Vec::new(),
        };
        let recovery = comparison(None, &after, Question::Recover);
        assert!(recovery.action.is_none());
        let summary = comparison(None, &after, Question::Summary);
        assert!(summary.detail.contains("1 path"));
    }
}
