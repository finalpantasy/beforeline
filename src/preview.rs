use crate::{model::FileRecord, vault::Vault};
use anyhow::{Context, Result, ensure};
use std::{fs::File, io::Read};

const MAX_PREVIEW_BYTES: u64 = 128 * 1024;
const MAX_PREVIEW_LINES: usize = 500;

#[derive(Debug, Clone, serde::Serialize)]
pub enum ContentPreview {
    Text(Vec<DiffLine>),
    Unavailable(String),
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct DiffLine {
    pub kind: LineKind,
    pub before: Option<usize>,
    pub after: Option<usize>,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
pub enum LineKind {
    Equal,
    Removed,
    Added,
}

/// Build a bounded UTF-8 text diff from the vault's content-addressed blobs.
///
/// Only validated BLAKE3 object names are passed to `Vault::blob_path`; snapshot
/// file paths are never used to load content here.
pub fn preview(
    vault: &Vault,
    before: Option<&FileRecord>,
    after: Option<&FileRecord>,
) -> Result<ContentPreview> {
    if before.is_none() && after.is_none() {
        return Ok(ContentPreview::Unavailable(
            "The file is absent from both versions.".into(),
        ));
    }

    // Load both sides before deciding to return an unavailable result so an
    // integrity failure on either stored blob is still surfaced to callers.
    let before_loaded = before
        .map(|record| read_text_blob(vault, record))
        .transpose()?;
    let after_loaded = after
        .map(|record| read_text_blob(vault, record))
        .transpose()?;

    if matches!(&before_loaded, Some(LoadedText::TooLarge))
        || matches!(&after_loaded, Some(LoadedText::TooLarge))
    {
        return Ok(ContentPreview::Unavailable(format!(
            "One or both files exceed the {MAX_PREVIEW_BYTES}-byte preview limit."
        )));
    }

    if matches!(&before_loaded, Some(LoadedText::NonText))
        || matches!(&after_loaded, Some(LoadedText::NonText))
    {
        return Ok(ContentPreview::Unavailable(
            "One or both files are binary or are not valid UTF-8 text.".into(),
        ));
    }

    let before_text = match before_loaded {
        Some(LoadedText::Text(text)) => text,
        None => String::new(),
        Some(LoadedText::NonText | LoadedText::TooLarge) => unreachable!("handled above"),
    };
    let after_text = match after_loaded {
        Some(LoadedText::Text(text)) => text,
        None => String::new(),
        Some(LoadedText::NonText | LoadedText::TooLarge) => unreachable!("handled above"),
    };

    let Some(before_lines) = split_lines(&before_text) else {
        return Ok(ContentPreview::Unavailable(format!(
            "One or both files exceed the {MAX_PREVIEW_LINES}-line preview limit."
        )));
    };
    let Some(after_lines) = split_lines(&after_text) else {
        return Ok(ContentPreview::Unavailable(format!(
            "One or both files exceed the {MAX_PREVIEW_LINES}-line preview limit."
        )));
    };

    Ok(ContentPreview::Text(diff_lines(
        &before_lines,
        &after_lines,
    )))
}

enum LoadedText {
    Text(String),
    NonText,
    TooLarge,
}

/// Read a single object with a strict cap, validating its stored size and hash
/// before interpreting it as text.
fn read_text_blob(vault: &Vault, record: &FileRecord) -> Result<LoadedText> {
    ensure!(
        is_blake3_hash(&record.hash),
        "stored content has an invalid BLAKE3 hash"
    );

    let path = vault.blob_path(&record.hash)?;
    let file =
        File::open(&path).with_context(|| format!("open stored content blob {}", record.hash))?;
    let stored_len = file
        .metadata()
        .with_context(|| format!("read metadata for content blob {}", record.hash))?
        .len();
    ensure!(
        stored_len == record.bytes,
        "stored content length does not match its file record"
    );

    if stored_len > MAX_PREVIEW_BYTES {
        return Ok(LoadedText::TooLarge);
    }

    // The file may change after its metadata is read. The extra byte detects
    // growth without allowing the allocation to exceed the preview bound.
    let mut bytes = Vec::with_capacity(stored_len as usize);
    file.take(MAX_PREVIEW_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read stored content blob {}", record.hash))?;
    ensure!(
        bytes.len() as u64 == record.bytes,
        "stored content changed size while it was being read"
    );
    let actual_hash = blake3::hash(&bytes).to_hex().to_string();
    ensure!(
        actual_hash == record.hash,
        "stored content failed its BLAKE3 integrity check"
    );

    if bytes.contains(&0) {
        return Ok(LoadedText::NonText);
    }
    match String::from_utf8(bytes) {
        Ok(text) => Ok(LoadedText::Text(text)),
        Err(_) => Ok(LoadedText::NonText),
    }
}

fn is_blake3_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Split into physical lines while retaining each original line ending.
/// ASCII CR/LF bytes cannot occur inside a UTF-8 multibyte code point, so all
/// produced slices remain valid UTF-8 boundaries.
fn split_lines(text: &str) -> Option<Vec<&str>> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut cursor = 0;

    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\n' => {
                cursor += 1;
                if lines.len() == MAX_PREVIEW_LINES {
                    return None;
                }
                lines.push(&text[start..cursor]);
                start = cursor;
            }
            b'\r' => {
                cursor += 1;
                if cursor < bytes.len() && bytes[cursor] == b'\n' {
                    cursor += 1;
                }
                if lines.len() == MAX_PREVIEW_LINES {
                    return None;
                }
                lines.push(&text[start..cursor]);
                start = cursor;
            }
            _ => cursor += 1,
        }
    }

    if start < text.len() {
        if lines.len() == MAX_PREVIEW_LINES {
            return None;
        }
        lines.push(&text[start..]);
    }
    Some(lines)
}

fn diff_lines(before: &[&str], after: &[&str]) -> Vec<DiffLine> {
    let width = after.len() + 1;
    let mut lcs = vec![0u16; (before.len() + 1) * width];

    for before_index in (0..before.len()).rev() {
        for after_index in (0..after.len()).rev() {
            let cell = before_index * width + after_index;
            lcs[cell] = if before[before_index] == after[after_index] {
                lcs[(before_index + 1) * width + after_index + 1] + 1
            } else {
                lcs[(before_index + 1) * width + after_index]
                    .max(lcs[before_index * width + after_index + 1])
            };
        }
    }

    let mut diff = Vec::with_capacity(before.len() + after.len());
    let (mut before_index, mut after_index) = (0, 0);
    while before_index < before.len() || after_index < after.len() {
        if before_index < before.len()
            && after_index < after.len()
            && before[before_index] == after[after_index]
        {
            diff.push(DiffLine {
                kind: LineKind::Equal,
                before: Some(before_index + 1),
                after: Some(after_index + 1),
                text: display_line(before[before_index]),
            });
            before_index += 1;
            after_index += 1;
        } else if before_index < before.len()
            && (after_index == after.len()
                || lcs[(before_index + 1) * width + after_index]
                    >= lcs[before_index * width + after_index + 1])
        {
            diff.push(DiffLine {
                kind: LineKind::Removed,
                before: Some(before_index + 1),
                after: None,
                text: display_line(before[before_index]),
            });
            before_index += 1;
        } else {
            diff.push(DiffLine {
                kind: LineKind::Added,
                before: None,
                after: Some(after_index + 1),
                text: display_line(after[after_index]),
            });
            after_index += 1;
        }
    }
    diff
}

/// Keep line-ending differences visible in the serialized/UI text.
fn display_line(line: &str) -> String {
    if let Some(content) = line.strip_suffix("\r\n") {
        format!("{content}␍␊")
    } else if let Some(content) = line.strip_suffix('\n') {
        format!("{content}␊")
    } else if let Some(content) = line.strip_suffix('\r') {
        format!("{content}␍")
    } else {
        line.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vault;
    use std::fs;
    use tempfile::TempDir;

    fn test_vault() -> (TempDir, Vault) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("protected");
        fs::create_dir(&root).unwrap();
        let location = temp.path().join("vault");
        let vault = Vault::create(&location, &root).unwrap();
        (temp, vault)
    }

    fn write_blob(vault: &Vault, hash: &str, contents: &[u8]) {
        let path = vault.location().join("blobs").join(hash);
        fs::write(path, contents).unwrap();
    }

    fn record_for(contents: &[u8]) -> FileRecord {
        FileRecord {
            hash: blake3::hash(contents).to_hex().to_string(),
            bytes: contents.len() as u64,
        }
    }

    #[test]
    fn lcs_reports_stable_lines_and_one_based_positions() {
        let diff = diff_lines(&["α\n", "keep\n", "old"], &["α\n", "keep\n", "new"]);
        assert_eq!(diff.len(), 4);
        assert_eq!(diff[0].kind, LineKind::Equal);
        assert_eq!(diff[0].before, Some(1));
        assert_eq!(diff[0].after, Some(1));
        assert_eq!(diff[1].kind, LineKind::Equal);
        assert_eq!(diff[1].before, Some(2));
        assert_eq!(diff[1].after, Some(2));
        assert_eq!(diff[2].kind, LineKind::Removed);
        assert_eq!(diff[2].before, Some(3));
        assert_eq!(diff[3].kind, LineKind::Added);
        assert_eq!(diff[3].after, Some(3));
    }

    #[test]
    fn line_ending_changes_are_reported_and_visible() {
        let diff = diff_lines(&["café\r\n"], &["café\n"]);
        assert_eq!(diff.len(), 2);
        assert_eq!(diff[0].kind, LineKind::Removed);
        assert_eq!(diff[0].text, "café␍␊");
        assert_eq!(diff[1].kind, LineKind::Added);
        assert_eq!(diff[1].text, "café␊");

        let no_final_newline = diff_lines(&["end"], &["end\n"]);
        assert_eq!(no_final_newline[0].kind, LineKind::Removed);
        assert_eq!(no_final_newline[0].text, "end");
        assert_eq!(no_final_newline[1].kind, LineKind::Added);
        assert_eq!(no_final_newline[1].text, "end␊");

        let old_macos = diff_lines(&["old\r"], &["old\n"]);
        assert_eq!(old_macos[0].text, "old␍");
        assert_eq!(old_macos[1].text, "old␊");
    }

    #[test]
    fn preview_rejects_binary_and_invalid_utf8_after_integrity_check() {
        let (_temp, vault) = test_vault();
        for bytes in [b"a\0b".as_slice(), &[0xff, 0xfe]] {
            let record = record_for(bytes);
            write_blob(&vault, &record.hash, bytes);
            assert!(matches!(
                preview(&vault, Some(&record), None).unwrap(),
                ContentPreview::Unavailable(_)
            ));
        }
    }

    #[test]
    fn preview_enforces_byte_and_line_caps() {
        let (_temp, vault) = test_vault();
        let large = vec![b'x'; MAX_PREVIEW_BYTES as usize + 1];
        let large_record = record_for(&large);
        write_blob(&vault, &large_record.hash, &large);
        assert!(matches!(
            preview(&vault, Some(&large_record), None).unwrap(),
            ContentPreview::Unavailable(_)
        ));

        let many_lines = format!("{}\n", "x\n".repeat(MAX_PREVIEW_LINES));
        let many_record = record_for(many_lines.as_bytes());
        write_blob(&vault, &many_record.hash, many_lines.as_bytes());
        assert!(matches!(
            preview(&vault, Some(&many_record), None).unwrap(),
            ContentPreview::Unavailable(_)
        ));
    }

    #[test]
    fn preview_checks_blob_integrity_and_rejects_unsafe_object_names() {
        let (_temp, vault) = test_vault();
        let record = record_for(b"good");
        write_blob(&vault, &record.hash, b"evil");
        assert!(preview(&vault, Some(&record), None).is_err());

        write_blob(&vault, &record.hash, b"bad");
        assert!(preview(&vault, Some(&record), None).is_err());

        let unsafe_record = FileRecord {
            hash: "../../outside".into(),
            bytes: 1,
        };
        assert!(preview(&vault, Some(&unsafe_record), None).is_err());
    }

    #[test]
    fn preview_distinguishes_added_content_from_an_absent_side() {
        let (_temp, vault) = test_vault();
        let record = record_for("こんにちは\nsecond".as_bytes());
        write_blob(&vault, &record.hash, "こんにちは\nsecond".as_bytes());
        let ContentPreview::Text(diff) = preview(&vault, None, Some(&record)).unwrap() else {
            panic!("expected a text diff");
        };
        assert_eq!(diff.len(), 2);
        assert!(diff.iter().all(|line| line.kind == LineKind::Added));
        assert_eq!(diff[0].after, Some(1));
        assert_eq!(diff[0].text, "こんにちは␊");
        assert_eq!(diff[1].text, "second");
    }
}
