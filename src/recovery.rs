use crate::{FileRecord, Snapshot, Vault};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};
use tempfile::Builder;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Added,
    Removed,
    Modified,
    Moved,
}

#[derive(Clone, Debug, Serialize)]
pub struct Change {
    pub kind: ChangeKind,
    pub path: String,
    pub before_path: Option<String>,
    pub before: Option<FileRecord>,
    pub after: Option<FileRecord>,
}

pub fn compare(before: &Snapshot, after: &Snapshot) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut removed_by_content: BTreeMap<(String, u64), Vec<(String, FileRecord)>> =
        BTreeMap::new();
    let mut added_by_content: BTreeMap<(String, u64), Vec<(String, FileRecord)>> = BTreeMap::new();
    let before_counts = content_counts(&before.files);
    let after_counts = content_counts(&after.files);

    for (path, old_record) in &before.files {
        match after.files.get(path) {
            Some(new_record) if new_record != old_record => changes.push(Change {
                kind: ChangeKind::Modified,
                path: path.clone(),
                before_path: None,
                before: Some(old_record.clone()),
                after: Some(new_record.clone()),
            }),
            Some(_) => {}
            None => removed_by_content
                .entry((old_record.hash.clone(), old_record.bytes))
                .or_default()
                .push((path.clone(), old_record.clone())),
        }
    }

    for (path, new_record) in &after.files {
        if !before.files.contains_key(path) {
            added_by_content
                .entry((new_record.hash.clone(), new_record.bytes))
                .or_default()
                .push((path.clone(), new_record.clone()));
        }
    }

    let mut unmatched_added = added_by_content;
    for (content, old_files) in removed_by_content {
        let new_files = unmatched_added.remove(&content).unwrap_or_default();
        let unambiguous = before_counts.get(&content) == Some(&1)
            && after_counts.get(&content) == Some(&1)
            && old_files.len() == 1
            && new_files.len() == 1;
        if unambiguous {
            let (old_path, old_record) = &old_files[0];
            let (new_path, new_record) = &new_files[0];
            changes.push(Change {
                kind: ChangeKind::Moved,
                path: new_path.clone(),
                before_path: Some(old_path.clone()),
                before: Some(old_record.clone()),
                after: Some(new_record.clone()),
            });
        } else {
            for (path, record) in old_files {
                changes.push(Change {
                    kind: ChangeKind::Removed,
                    path,
                    before_path: None,
                    before: Some(record),
                    after: None,
                });
            }
            for (path, record) in new_files {
                changes.push(Change {
                    kind: ChangeKind::Added,
                    path,
                    before_path: None,
                    before: None,
                    after: Some(record),
                });
            }
        }
    }

    for new_files in unmatched_added.into_values() {
        for (path, record) in new_files {
            changes.push(Change {
                kind: ChangeKind::Added,
                path,
                before_path: None,
                before: None,
                after: Some(record),
            });
        }
    }

    changes.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| change_rank(left.kind).cmp(&change_rank(right.kind)))
            .then_with(|| left.before_path.cmp(&right.before_path))
    });
    changes
}

fn content_counts(files: &BTreeMap<String, FileRecord>) -> BTreeMap<(String, u64), usize> {
    let mut counts = BTreeMap::new();
    for record in files.values() {
        *counts
            .entry((record.hash.clone(), record.bytes))
            .or_insert(0) += 1;
    }
    counts
}

fn change_rank(kind: ChangeKind) -> u8 {
    match kind {
        ChangeKind::Added => 0,
        ChangeKind::Removed => 1,
        ChangeKind::Modified => 2,
        ChangeKind::Moved => 3,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RestoreSummary {
    pub path: PathBuf,
    pub files: usize,
    pub bytes: u64,
}

pub fn restore(
    vault: &Vault,
    snapshot: &Snapshot,
    parent: &Path,
    paths: &[String],
) -> Result<RestoreSummary> {
    let parent = fs::canonicalize(parent).context("canonicalize the recovery parent")?;
    if !fs::metadata(&parent)
        .context("inspect the recovery parent")?
        .is_dir()
    {
        bail!("the recovery parent is not a directory");
    }

    let rebound_root = match fs::canonicalize(vault.root()) {
        Ok(path) => Some(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("resolve the monitored folder"),
    };
    let vault_location =
        fs::canonicalize(vault.location()).context("canonicalize the vault location")?;
    if is_within(&parent, vault.root())
        || rebound_root
            .as_ref()
            .is_some_and(|root| is_within(&parent, root))
        || is_within(&parent, &vault_location)
    {
        bail!("the recovery parent must be outside the monitored root and vault");
    }

    let inventory = Inventory::validate(snapshot)?;
    let (selected_files, selected_directories) = inventory.select(paths)?;
    let file_count = selected_files.len();
    #[cfg(windows)]
    let _parent_guards = {
        let ancestors: Vec<_> = parent.ancestors().filter(|path| path.has_root()).collect();
        ancestors
            .into_iter()
            .rev()
            .map(verify_directory)
            .collect::<Result<Vec<_>>>()?
    };

    let temp_dir = Builder::new()
        .prefix("beforeline-recovery-")
        .tempdir_in(&parent)
        .context("create a unique recovery directory")?;
    let _staging_guard =
        verify_directory(temp_dir.path()).context("inspect the new recovery directory")?;

    let mut directories: Vec<_> = selected_directories.values().collect();
    directories.sort_by(|left, right| left.len().cmp(&right.len()).then_with(|| left.cmp(right)));
    for components in directories {
        ensure_directory_tree(temp_dir.path(), components)?;
    }

    let mut bytes = 0u64;
    for (relative_path, file) in selected_files {
        let destination = join_components(temp_dir.path(), &file.components);
        let destination_parent = destination
            .parent()
            .context("a validated recovery file has no parent")?;
        let _directory_guards = verify_directory_chain(temp_dir.path(), destination_parent)?;
        copy_verified_blob(vault, &file.record, &destination)
            .with_context(|| format!("restore {relative_path}"))?;
        bytes = bytes
            .checked_add(file.record.bytes)
            .context("the restored byte count overflowed")?;
    }

    let path = temp_dir.keep();
    Ok(RestoreSummary {
        path,
        files: file_count,
        bytes,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EntryKind {
    Directory,
    File,
}

struct FileEntry<'a> {
    record: &'a FileRecord,
    components: Vec<String>,
}

struct Inventory<'a> {
    files: BTreeMap<String, FileEntry<'a>>,
    explicit_directories: BTreeMap<String, Vec<String>>,
    directories: BTreeMap<String, Vec<String>>,
}

impl<'a> Inventory<'a> {
    fn validate(snapshot: &'a Snapshot) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut explicit_directories = BTreeMap::new();
        let mut tree: BTreeMap<Vec<String>, (Vec<String>, EntryKind)> = BTreeMap::new();

        for (raw_path, record) in &snapshot.files {
            validate_hash(&record.hash)?;
            let components = validate_relative_path(raw_path)?;
            let path = path_string(&components);
            if files
                .insert(path.clone(), FileEntry { record, components })
                .is_some()
            {
                bail!("the snapshot contains duplicate file paths after separator normalization");
            }
        }

        for raw_path in &snapshot.directories {
            let components = validate_relative_path(raw_path)?;
            let path = path_string(&components);
            if explicit_directories.insert(path, components).is_some() {
                bail!(
                    "the snapshot contains duplicate directory paths after separator normalization"
                );
            }
        }

        for components in explicit_directories.values() {
            insert_directory(&mut tree, components)?;
        }
        for file in files.values() {
            for depth in 1..file.components.len() {
                insert_directory(&mut tree, &file.components[..depth])?;
            }
        }
        for file in files.values() {
            insert_file(&mut tree, &file.components)?;
        }

        let directories = tree
            .into_iter()
            .filter_map(|(_, (components, kind))| {
                (kind == EntryKind::Directory).then(|| (path_string(&components), components))
            })
            .collect();

        Ok(Self {
            files,
            explicit_directories,
            directories,
        })
    }

    fn select(
        &self,
        paths: &[String],
    ) -> Result<(
        BTreeMap<String, FileEntry<'a>>,
        BTreeMap<String, Vec<String>>,
    )> {
        let mut selected_files = BTreeSet::new();
        let mut selected_directories = BTreeSet::new();

        if paths.is_empty() {
            selected_files.extend(self.files.keys().cloned());
            selected_directories.extend(self.directories.keys().cloned());
        } else {
            for raw_selection in paths {
                let components = validate_relative_path(raw_selection)
                    .context("validate a selected recovery path")?;
                let selection = path_string(&components);
                if self.files.contains_key(&selection) {
                    selected_files.insert(selection);
                } else if self.explicit_directories.contains_key(&selection) {
                    selected_directories.extend(self.directories.iter().filter_map(
                        |(path, directory_components)| {
                            components_start_with(directory_components, &components)
                                .then(|| path.clone())
                        },
                    ));
                    selected_files.extend(self.files.iter().filter_map(|(path, file)| {
                        components_start_with(&file.components, &components).then(|| path.clone())
                    }));
                } else {
                    bail!("selected path is not a snapshot file or directory: {raw_selection}");
                }
            }
        }

        for path in &selected_files {
            let file = self
                .files
                .get(path)
                .expect("selected paths come from the validated file inventory");
            for depth in 1..file.components.len() {
                selected_directories.insert(path_string(&file.components[..depth]));
            }
        }

        let files = selected_files
            .into_iter()
            .map(|path| {
                let entry = self
                    .files
                    .get(&path)
                    .expect("selected paths come from the validated file inventory");
                (
                    path,
                    FileEntry {
                        record: entry.record,
                        components: entry.components.clone(),
                    },
                )
            })
            .collect();
        let directories = selected_directories
            .into_iter()
            .map(|path| {
                let components = self
                    .directories
                    .get(&path)
                    .expect("selected paths come from the validated directory inventory")
                    .clone();
                (path, components)
            })
            .collect();
        Ok((files, directories))
    }
}

fn validate_hash(hash: &str) -> Result<()> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        bail!("snapshot contains an invalid BLAKE3 hash");
    }
    Ok(())
}

fn validate_relative_path(path: &str) -> Result<Vec<String>> {
    if path.is_empty() {
        bail!("a recovery path cannot be empty");
    }
    let components: Vec<String> = path.split(['/', '\\']).map(str::to_owned).collect();
    if components.iter().any(|component| component.is_empty()) {
        bail!("recovery paths must be relative and cannot contain empty components");
    }
    for component in &components {
        if component == "." || component == ".." {
            bail!("recovery paths cannot contain traversal components");
        }
        if component.chars().any(|character| {
            character.is_control() || matches!(character, '<' | '>' | ':' | '"' | '|' | '?' | '*')
        }) {
            bail!("recovery paths contain a character that is invalid on Windows");
        }
        if component.ends_with(' ') || component.ends_with('.') {
            bail!("recovery path components cannot end in a space or period");
        }
        if is_windows_reserved_name(component) {
            bail!("recovery paths cannot use reserved Windows device names");
        }
    }
    Ok(components)
}

fn is_windows_reserved_name(component: &str) -> bool {
    let stem = component
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(|character| character == ' ' || character == '.')
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ["COM", "LPT"].iter().any(|prefix| {
        stem.strip_prefix(*prefix).is_some_and(|number| {
            matches!(
                number,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    })
}

fn path_string(components: &[String]) -> String {
    components.join("/")
}

fn normalized_components(components: &[String]) -> Vec<String> {
    components
        .iter()
        .map(|component| component.to_lowercase())
        .collect()
}

fn insert_directory(
    tree: &mut BTreeMap<Vec<String>, (Vec<String>, EntryKind)>,
    components: &[String],
) -> Result<()> {
    for depth in 1..=components.len() {
        let prefix = components[..depth].to_vec();
        let key = normalized_components(&prefix);
        match tree.get(&key) {
            Some((existing, EntryKind::Directory)) if existing == &prefix => {}
            Some((existing, _)) if existing != &prefix => {
                bail!("snapshot paths differ only by Windows case folding");
            }
            Some((_, EntryKind::File)) => {
                bail!("a snapshot file is also used as a directory");
            }
            Some((_, EntryKind::Directory)) => {}
            None => {
                tree.insert(key, (prefix, EntryKind::Directory));
            }
        }
    }
    Ok(())
}

fn insert_file(
    tree: &mut BTreeMap<Vec<String>, (Vec<String>, EntryKind)>,
    components: &[String],
) -> Result<()> {
    let key = normalized_components(components);
    if let Some((existing, _)) = tree.get(&key) {
        if existing.as_slice() != components {
            bail!("snapshot paths differ only by Windows case folding");
        }
        bail!("a snapshot path is both a file and a directory, or names duplicate files");
    }
    tree.insert(key, (components.to_vec(), EntryKind::File));
    Ok(())
}

fn components_start_with(path: &[String], prefix: &[String]) -> bool {
    path.starts_with(prefix)
}

fn join_components(root: &Path, components: &[String]) -> PathBuf {
    let mut path = root.to_path_buf();
    for component in components {
        path.push(component);
    }
    path
}

fn ensure_directory_tree(root: &Path, components: &[String]) -> Result<()> {
    let mut guards = vec![verify_directory(root)?];
    let mut current = root.to_path_buf();
    for component in components {
        current.push(component);
        match fs::create_dir(&current) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(error).with_context(|| format!("create {}", current.display()));
            }
        }
        guards.push(
            verify_directory(&current)
                .with_context(|| format!("inspect recovery directory {}", current.display()))?,
        );
    }
    Ok(())
}

#[cfg(windows)]
type DirectoryGuard = File;
#[cfg(not(windows))]
type DirectoryGuard = ();

fn verify_directory(path: &Path) -> Result<DirectoryGuard> {
    #[cfg(windows)]
    let (metadata, guard) = {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_READ_ATTRIBUTES: u32 = 0x80;
        const FILE_SHARE_READ: u32 = 0x1;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        // Hold directory handles without write/delete sharing throughout the output write.
        let directory = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .with_context(|| format!("pin directory {}", path.display()))?;
        (directory.metadata()?, directory)
    };
    #[cfg(not(windows))]
    let (metadata, guard) = (
        fs::symlink_metadata(path).with_context(|| format!("inspect {}", path.display()))?,
        (),
    );
    if !metadata.file_type().is_dir() || is_reparse_point(&metadata) {
        bail!("recovery path is not a real directory: {}", path.display());
    }
    Ok(guard)
}

fn verify_directory_chain(root: &Path, directory: &Path) -> Result<Vec<DirectoryGuard>> {
    let relative = directory
        .strip_prefix(root)
        .context("locate the recovery subdirectory")?;
    let mut current = root.to_path_buf();
    let mut guards = vec![verify_directory(root)?];
    for component in relative.components() {
        match component {
            Component::Normal(name) => current.push(name),
            _ => bail!("a recovery directory contains an unexpected path component"),
        }
        guards.push(verify_directory(&current)?);
    }
    let canonical_root = fs::canonicalize(root).context("canonicalize the recovery directory")?;
    let canonical_directory =
        fs::canonicalize(directory).context("canonicalize a recovery subdirectory")?;
    if !is_within(&canonical_directory, &canonical_root) {
        bail!("a recovery directory resolves outside the owned recovery directory");
    }
    Ok(guards)
}

fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn is_within(candidate: &Path, root: &Path) -> bool {
    let candidate_components: Vec<_> = candidate.components().collect();
    let root_components: Vec<_> = root.components().collect();
    candidate_components.len() >= root_components.len()
        && candidate_components
            .iter()
            .zip(root_components.iter())
            .all(|(candidate, root)| path_components_equal(candidate, root))
}

fn path_components_equal(left: &Component<'_>, right: &Component<'_>) -> bool {
    #[cfg(windows)]
    {
        left.as_os_str().to_string_lossy().to_lowercase()
            == right.as_os_str().to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn copy_verified_blob(vault: &Vault, record: &FileRecord, destination: &Path) -> Result<()> {
    let blob_path = vault
        .blob_path(&record.hash)
        .context("locate the snapshot blob")?;
    let mut source = File::open(&blob_path)
        .with_context(|| format!("open snapshot blob {}", blob_path.display()))?;
    let mut destination_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .with_context(|| format!("create recovered file {}", destination.display()))?;

    let mut hasher = blake3::Hasher::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = source.read(&mut buffer).context("read snapshot blob")?;
        if read == 0 {
            break;
        }
        bytes = bytes
            .checked_add(read as u64)
            .context("snapshot blob byte count overflowed")?;
        if bytes > record.bytes {
            bail!("snapshot blob is longer than its recorded length");
        }
        hasher.update(&buffer[..read]);
        destination_file
            .write_all(&buffer[..read])
            .context("write recovered file")?;
    }
    destination_file.flush().context("flush recovered file")?;

    if bytes != record.bytes {
        bail!("snapshot blob length does not match its recorded length");
    }
    let actual_hash = hasher.finalize().to_hex().to_string();
    if actual_hash != record.hash {
        bail!("snapshot blob BLAKE3 hash does not match the snapshot");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(hash: &str, bytes: u64) -> FileRecord {
        FileRecord {
            hash: hash.to_owned(),
            bytes,
        }
    }

    fn snapshot(files: &[(&str, &str, u64)]) -> Snapshot {
        Snapshot {
            id: String::new(),
            captured_ms: 0,
            label: String::new(),
            files: files
                .iter()
                .map(|(path, hash, bytes)| ((*path).to_owned(), record(hash, *bytes)))
                .collect(),
            directories: BTreeSet::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn only_unique_content_matches_are_moves() {
        let before = snapshot(&[
            ("from", "a", 4),
            ("old/duplicate", "b", 3),
            ("keep", "b", 3),
            ("modified", "c", 2),
        ]);
        let after = snapshot(&[
            ("to", "a", 4),
            ("new/duplicate", "b", 3),
            ("keep", "b", 3),
            ("modified", "d", 2),
        ]);
        let changes = compare(&before, &after);

        assert_eq!(changes.len(), 4);
        assert_eq!(
            changes
                .iter()
                .filter(|change| change.kind == ChangeKind::Removed)
                .count(),
            1
        );
        assert_eq!(
            changes
                .iter()
                .filter(|change| change.kind == ChangeKind::Added)
                .count(),
            1
        );
        assert_eq!(
            changes
                .iter()
                .filter(|change| change.kind == ChangeKind::Modified)
                .count(),
            1
        );
        let moved: Vec<_> = changes
            .iter()
            .filter(|change| change.kind == ChangeKind::Moved)
            .collect();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].before_path.as_deref(), Some("from"));
        assert_eq!(moved[0].path, "to");
    }

    #[test]
    fn relative_path_validation_rejects_windows_escapes_and_aliases() {
        assert!(validate_relative_path("../outside").is_err());
        assert!(validate_relative_path("C:/outside").is_err());
        assert!(validate_relative_path("file.txt:stream").is_err());
        assert!(validate_relative_path("folder\\NUL.txt").is_err());
        assert!(validate_relative_path("trailing.").is_err());
        assert!(validate_relative_path("folder/*").is_err());
        assert_eq!(
            validate_relative_path("media\\images\\cover.png").unwrap(),
            vec![
                "media".to_owned(),
                "images".to_owned(),
                "cover.png".to_owned()
            ]
        );
    }

    #[test]
    fn selected_directory_includes_nested_files_and_empty_directories() {
        let valid_hash = "0".repeat(64);
        let mut snapshot = snapshot(&[("media/file.txt", &valid_hash, 1)]);
        snapshot.directories = [
            "media".to_owned(),
            "media/empty".to_owned(),
            "media/nested".to_owned(),
        ]
        .into_iter()
        .collect();
        let inventory = Inventory::validate(&snapshot).unwrap();
        let (files, directories) = inventory.select(&["media".to_owned()]).unwrap();

        assert_eq!(files.len(), 1);
        assert!(directories.contains_key("media"));
        assert!(directories.contains_key("media/empty"));
        assert!(directories.contains_key("media/nested"));
    }

    #[test]
    fn inventory_rejects_windows_case_collisions() {
        let valid_hash = "0".repeat(64);
        let snapshot = snapshot(&[
            ("Folder/first.txt", &valid_hash, 1),
            ("folder/second.txt", &valid_hash, 1),
        ]);

        assert!(Inventory::validate(&snapshot).is_err());
    }
}
