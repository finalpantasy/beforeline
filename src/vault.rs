use crate::model::{FileRecord, Snapshot, SnapshotSummary};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

const MANIFEST_VERSION: u32 = 1;
const IO_BUFFER_SIZE: usize = 128 * 1024;
const CAPTURE_ATTEMPTS: usize = 2;

#[derive(Clone, Debug)]
pub struct Vault {
    location: PathBuf,
    root: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Manifest {
    version: u32,
    root: PathBuf,
    snapshots: Vec<ManifestSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ManifestSnapshot {
    id: String,
    captured_ms: u64,
}

struct TempPath(PathBuf);

impl Drop for TempPath {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    is_file: bool,
    is_dir: bool,
    is_reparse_point: bool,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    mtime: i64,
    #[cfg(unix)]
    mtime_nsec: i64,
    #[cfg(unix)]
    ctime: i64,
    #[cfg(unix)]
    ctime_nsec: i64,
    #[cfg(windows)]
    creation_time: u64,
    #[cfg(windows)]
    last_write_time: u64,
    #[cfg(windows)]
    file_attributes: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScannedFile {
    path: PathBuf,
    stamp: FileStamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TreeScan {
    root: PathBuf,
    files: BTreeMap<String, ScannedFile>,
    directories: BTreeSet<String>,
    directory_stamps: BTreeMap<String, FileStamp>,
    warnings: Vec<String>,
}

struct StagedBlob {
    record: FileRecord,
    temporary: Option<TempPath>,
}

enum CaptureFailure {
    Concurrent(String),
    Other(anyhow::Error),
}

impl From<anyhow::Error> for CaptureFailure {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

impl Vault {
    pub fn create(vault_dir: &Path, watched_root: &Path) -> Result<Self> {
        let root = canonical_watched_root(watched_root)?;
        let location = canonical_candidate(vault_dir)?;
        ensure!(
            !paths_overlap(&root, &location),
            "The vault and watched folder cannot contain one another. Choose a vault outside the watched folder."
        );

        match fs::symlink_metadata(&location) {
            Ok(metadata) => {
                ensure!(
                    metadata.is_dir() && !is_reparse_point(&metadata),
                    "Vault location must be a real directory, not a file or link: {}",
                    location.display()
                );
                ensure!(
                    fs::read_dir(&location)
                        .with_context(|| format!("read vault location {}", location.display()))?
                        .next()
                        .is_none(),
                    "Vault location is not empty; refusing to overwrite existing data: {}",
                    location.display()
                );
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("inspect vault location {}", location.display()));
            }
        }

        fs::create_dir_all(&location)
            .with_context(|| format!("create vault directory {}", location.display()))?;
        let actual_location = fs::canonicalize(&location)
            .with_context(|| format!("resolve vault directory {}", location.display()))?;
        ensure!(
            same_path(&location, &actual_location),
            "Vault location changed while it was being created."
        );
        ensure!(
            !paths_overlap(&root, &actual_location),
            "The vault and watched folder cannot contain one another. Choose a vault outside the watched folder."
        );

        fs::create_dir(actual_location.join("blobs")).context("create vault blob directory")?;
        fs::create_dir(actual_location.join("snapshots"))
            .context("create vault snapshot directory")?;

        let lock_path = actual_location.join("lock");
        let lock_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&lock_path)
            .context("create vault lock file")?;
        lock_file.sync_all().context("sync vault lock file")?;
        drop(lock_file);

        let vault = Self {
            location: actual_location,
            root,
        };
        let manifest = Manifest {
            version: MANIFEST_VERSION,
            root: vault.root.clone(),
            snapshots: Vec::new(),
        };
        let temporary = write_json_temp(&vault.location, &manifest)?;
        publish_no_replace(&temporary, &vault.manifest_path())
            .context("publish initial vault manifest")?;
        sync_directory(&vault.location)?;
        if let Some(parent) = vault.location.parent() {
            sync_directory(parent)?;
        }
        Ok(vault)
    }

    pub fn open(vault_dir: &Path) -> Result<Self> {
        let location = canonical_existing_directory(vault_dir, "vault")?;
        let vault = Self {
            location,
            root: PathBuf::new(),
        };
        vault.validate_storage_directories()?;
        let manifest = vault.read_manifest()?;
        ensure!(
            !paths_overlap(&manifest.root, &vault.location),
            "The recorded watched folder overlaps the vault location."
        );
        Ok(Self {
            location: vault.location,
            root: manifest.root,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn location(&self) -> &Path {
        &self.location
    }

    pub fn checkpoint(&self, label: &str, force: bool) -> Result<Option<SnapshotSummary>> {
        self.validate_storage_directories()?;
        let _lock = self.acquire_lock()?;
        let manifest = self.read_manifest()?;
        ensure!(
            same_path(&manifest.root, &self.root),
            "The vault's recorded watched folder changed after it was opened."
        );
        validate_current_root(&self.root)?;
        ensure!(
            !paths_overlap(&self.root, &self.location),
            "The watched folder and vault cannot contain one another."
        );

        let mut last_failure = String::new();
        for attempt in 0..CAPTURE_ATTEMPTS {
            match self.capture_attempt(label) {
                Ok((snapshot, staged_blobs)) => {
                    let previous = manifest
                        .snapshots
                        .last()
                        .map(|entry| self.read_indexed_snapshot(entry, &manifest))
                        .transpose()?;
                    if !force
                        && previous.as_ref().is_some_and(|previous| {
                            previous.files == snapshot.files
                                && previous.directories == snapshot.directories
                                && previous.warnings == snapshot.warnings
                        })
                    {
                        return Ok(None);
                    }

                    self.publish_blobs(staged_blobs)?;
                    let summary = snapshot.summary();
                    self.publish_snapshot(&snapshot)?;
                    let mut updated = manifest.clone();
                    updated.snapshots.push(ManifestSnapshot {
                        id: snapshot.id.clone(),
                        captured_ms: snapshot.captured_ms,
                    });
                    self.publish_manifest(&updated)?;
                    return Ok(Some(summary));
                }
                Err(CaptureFailure::Concurrent(reason)) => {
                    last_failure = reason;
                    if attempt + 1 < CAPTURE_ATTEMPTS {
                        continue;
                    }
                }
                Err(CaptureFailure::Other(error)) => return Err(error),
            }
        }
        bail!(
            "The watched folder kept changing during checkpoint capture; no snapshot was published. {last_failure}"
        )
    }

    pub fn history(&self) -> Result<Vec<SnapshotSummary>> {
        self.validate_storage_directories()?;
        let manifest = self.read_manifest()?;
        let mut summaries = manifest
            .snapshots
            .iter()
            .map(|entry| {
                self.read_indexed_snapshot(entry, &manifest)
                    .map(|snapshot| snapshot.summary())
            })
            .collect::<Result<Vec<_>>>()?;
        summaries.sort_by(|a, b| {
            b.captured_ms
                .cmp(&a.captured_ms)
                .then_with(|| a.id.cmp(&b.id))
        });
        Ok(summaries)
    }

    pub fn snapshot(&self, id: &str) -> Result<Snapshot> {
        validate_snapshot_id(id)?;
        self.validate_storage_directories()?;
        let manifest = self.read_manifest()?;
        let entry = manifest
            .snapshots
            .iter()
            .find(|entry| entry.id == id)
            .with_context(|| format!("snapshot not found: {id}"))?;
        self.read_indexed_snapshot(entry, &manifest)
    }

    pub(crate) fn snapshot_ids(&self) -> Result<Vec<String>> {
        Ok(self
            .read_manifest()?
            .snapshots
            .into_iter()
            .rev()
            .map(|entry| entry.id)
            .collect())
    }

    pub fn blob_path(&self, hash: &str) -> Result<PathBuf> {
        validate_hash(hash)?;
        self.validate_storage_directories()?;
        let path = self.blobs_path().join(hash);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("inspect blob {}", path.display()))?;
        ensure!(
            metadata.is_file() && !is_reparse_point(&metadata),
            "Blob path is not a regular file: {}",
            path.display()
        );
        Ok(path)
    }

    fn capture_attempt(
        &self,
        label: &str,
    ) -> std::result::Result<(Snapshot, Vec<StagedBlob>), CaptureFailure> {
        validate_current_root(&self.root).map_err(CaptureFailure::Other)?;
        let first_scan = scan_tree(&self.root)?;
        let mut staged = Vec::with_capacity(first_scan.files.len());
        let mut files = BTreeMap::new();
        for (relative, scanned) in &first_scan.files {
            let blob = stage_file(scanned, &first_scan, &self.blobs_path())?;
            files.insert(relative.clone(), blob.record.clone());
            staged.push(blob);
        }

        let second_scan = scan_tree(&self.root)?;
        validate_current_root(&self.root).map_err(CaptureFailure::Other)?;
        if first_scan != second_scan {
            return Err(CaptureFailure::Concurrent(
                "The folder contents or file metadata changed between scans.".to_owned(),
            ));
        }

        let captured_ms = next_timestamp(
            self.read_manifest()
                .map_err(CaptureFailure::Other)?
                .snapshots
                .last()
                .map(|entry| entry.captured_ms),
        )
        .map_err(CaptureFailure::Other)?;
        let snapshot = Snapshot {
            id: Uuid::new_v4().to_string(),
            captured_ms,
            label: label.to_owned(),
            files,
            directories: first_scan.directories,
            warnings: first_scan.warnings,
        };
        validate_snapshot(&snapshot).map_err(CaptureFailure::Other)?;
        Ok((snapshot, staged))
    }

    fn publish_blobs(&self, staged: Vec<StagedBlob>) -> Result<()> {
        let directory = self.blobs_path();
        self.validate_storage_directories()?;
        let mut published_any = false;
        for blob in staged {
            let destination = directory.join(&blob.record.hash);
            match fs::symlink_metadata(&destination) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_file() && !is_reparse_point(&metadata),
                        "Existing blob destination is not a regular file: {}",
                        destination.display()
                    );
                    verify_blob_file(&destination, &blob.record.hash, blob.record.bytes)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let temporary = blob.temporary.as_ref().with_context(|| {
                        format!(
                            "Previously stored blob disappeared: {}",
                            destination.display()
                        )
                    })?;
                    match publish_new_file(&temporary.0, &destination) {
                        Ok(()) => published_any = true,
                        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                            let metadata = fs::symlink_metadata(&destination)
                                .context("inspect concurrently published blob")?;
                            ensure!(
                                metadata.is_file() && !is_reparse_point(&metadata),
                                "Existing blob destination is not a regular file: {}",
                                destination.display()
                            );
                            verify_blob_file(&destination, &blob.record.hash, blob.record.bytes)?;
                        }
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!("atomically publish blob {}", destination.display())
                            });
                        }
                    }
                }
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("inspect blob destination {}", destination.display())
                    });
                }
            }
        }
        if published_any {
            sync_directory(&directory)?;
        }
        Ok(())
    }

    fn publish_snapshot(&self, snapshot: &Snapshot) -> Result<()> {
        let directory = self.snapshots_path();
        self.validate_storage_directories()?;
        let temporary = write_json_temp(&directory, snapshot)?;
        let destination = self.snapshot_path(&snapshot.id);
        publish_no_replace(&temporary, &destination)
            .with_context(|| format!("publish snapshot {}", snapshot.id))?;
        sync_directory(&directory)
    }

    fn publish_manifest(&self, manifest: &Manifest) -> Result<()> {
        let destination = self.manifest_path();
        let temporary = write_json_temp(&self.location, manifest)?;
        let metadata =
            fs::symlink_metadata(&destination).context("inspect current vault manifest")?;
        ensure!(
            metadata.is_file() && !is_reparse_point(&metadata),
            "Manifest path is not a regular file."
        );
        atomic_replace(&temporary.0, &destination).context("atomically replace vault manifest")?;
        sync_directory(&self.location)
    }

    fn read_manifest(&self) -> Result<Manifest> {
        self.validate_storage_directories()?;
        let path = self.manifest_path();
        let file = open_regular_file(&path).context("open vault manifest")?;
        let manifest: Manifest = serde_json::from_reader(file).context("parse vault manifest")?;
        validate_manifest(&manifest)?;
        ensure!(
            !paths_overlap(&manifest.root, &self.location),
            "The recorded watched folder overlaps the vault location."
        );
        Ok(manifest)
    }

    fn read_indexed_snapshot(
        &self,
        entry: &ManifestSnapshot,
        manifest: &Manifest,
    ) -> Result<Snapshot> {
        let path = self.snapshot_path(&entry.id);
        let file =
            open_regular_file(&path).with_context(|| format!("open snapshot {}", entry.id))?;
        let snapshot: Snapshot = serde_json::from_reader(file)
            .with_context(|| format!("parse snapshot {}", entry.id))?;
        validate_snapshot(&snapshot)?;
        ensure!(
            snapshot.id == entry.id && snapshot.captured_ms == entry.captured_ms,
            "Snapshot {} does not match its manifest entry.",
            entry.id
        );
        ensure!(
            same_path(&manifest.root, &self.root) || self.root.as_os_str().is_empty(),
            "Snapshot belongs to a different watched folder."
        );
        Ok(snapshot)
    }

    fn acquire_lock(&self) -> Result<File> {
        self.validate_storage_directories()?;
        let path = self.location.join("lock");
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            ensure!(
                metadata.is_file() && !is_reparse_point(&metadata),
                "Vault lock path is not a regular file."
            );
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true);
        set_nofollow(&mut options);
        let file = options.open(&path).context("open vault lock file")?;
        let metadata = file.metadata().context("inspect vault lock file")?;
        ensure!(
            metadata.is_file() && !is_reparse_point(&metadata),
            "Vault lock path is not a regular file."
        );
        file.lock().context("lock vault for checkpoint")?;
        Ok(file)
    }

    fn validate_storage_directories(&self) -> Result<()> {
        validate_real_directory(&self.location, "vault")?;
        let canonical = fs::canonicalize(&self.location)
            .with_context(|| format!("resolve vault directory {}", self.location.display()))?;
        ensure!(
            same_path(&canonical, &self.location),
            "Vault location changed after it was opened."
        );
        validate_real_directory(&self.blobs_path(), "blob")?;
        validate_real_directory(&self.snapshots_path(), "snapshot")?;
        Ok(())
    }

    fn blobs_path(&self) -> PathBuf {
        self.location.join("blobs")
    }

    fn snapshots_path(&self) -> PathBuf {
        self.location.join("snapshots")
    }

    fn manifest_path(&self) -> PathBuf {
        self.location.join("manifest.json")
    }

    fn snapshot_path(&self, id: &str) -> PathBuf {
        self.snapshots_path().join(format!("{id}.json"))
    }
}

fn canonical_watched_root(path: &Path) -> Result<PathBuf> {
    let absolute = normalize_absolute(path)?;
    let metadata = fs::symlink_metadata(&absolute)
        .with_context(|| format!("inspect watched folder {}", absolute.display()))?;
    ensure!(
        metadata.is_dir() && !is_reparse_point(&metadata),
        "Watched folder must be a real directory, not a file or link: {}",
        absolute.display()
    );
    fs::canonicalize(&absolute)
        .with_context(|| format!("resolve watched folder {}", absolute.display()))
}

fn canonical_candidate(path: &Path) -> Result<PathBuf> {
    let absolute = normalize_absolute(path)?;
    let mut cursor = absolute.clone();
    let mut suffix = Vec::new();
    loop {
        match fs::symlink_metadata(&cursor) {
            Ok(metadata) => {
                if cursor == absolute {
                    ensure!(
                        !is_reparse_point(&metadata),
                        "Vault location cannot be a symbolic link or reparse point: {}",
                        absolute.display()
                    );
                }
                let mut canonical = fs::canonicalize(&cursor)
                    .with_context(|| format!("resolve existing path {}", cursor.display()))?;
                for component in suffix.iter().rev() {
                    canonical.push(component);
                }
                return normalize_absolute(&canonical);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = cursor.file_name().with_context(|| {
                    format!("cannot resolve a path above {}", absolute.display())
                })?;
                suffix.push(name.to_os_string());
                ensure!(cursor.pop(), "cannot resolve path {}", absolute.display());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("inspect path {}", cursor.display()));
            }
        }
    }
}

fn canonical_existing_directory(path: &Path, description: &str) -> Result<PathBuf> {
    let absolute = normalize_absolute(path)?;
    validate_real_directory(&absolute, description)?;
    fs::canonicalize(&absolute)
        .with_context(|| format!("resolve {description} directory {}", absolute.display()))
}

fn normalize_absolute(path: &Path) -> Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => normalized.push(prefix.as_os_str()),
            Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                let _ = normalized.pop();
            }
            Component::Normal(name) => normalized.push(name),
        }
    }
    ensure!(
        normalized.is_absolute(),
        "Expected an absolute path: {}",
        path.display()
    );
    Ok(normalized)
}

fn paths_overlap(left: &Path, right: &Path) -> bool {
    let left = path_components(left);
    let right = path_components(right);
    left.starts_with(&right) || right.starts_with(&left)
}

fn same_path(left: &Path, right: &Path) -> bool {
    path_components(left) == path_components(right)
}

fn path_components(path: &Path) -> Vec<String> {
    path.components()
        .map(|component| {
            let value = component.as_os_str().to_string_lossy().into_owned();
            if cfg!(windows) {
                value.to_lowercase()
            } else {
                value
            }
        })
        .collect()
}

fn validate_real_directory(path: &Path, description: &str) -> Result<()> {
    let metadata = fs::symlink_metadata(path)
        .with_context(|| format!("inspect {description} directory {}", path.display()))?;
    ensure!(
        metadata.is_dir() && !is_reparse_point(&metadata),
        "{} path is not a real directory: {}",
        description,
        path.display()
    );
    Ok(())
}

fn validate_current_root(root: &Path) -> Result<()> {
    validate_real_directory(root, "watched folder")?;
    let canonical = fs::canonicalize(root)
        .with_context(|| format!("resolve watched folder {}", root.display()))?;
    ensure!(
        same_path(&canonical, root),
        "Watched folder path now resolves somewhere else; refusing to follow it."
    );
    Ok(())
}

fn scan_tree(root: &Path) -> std::result::Result<TreeScan, CaptureFailure> {
    validate_current_root(root).map_err(CaptureFailure::Other)?;
    let root_metadata = fs::symlink_metadata(root)
        .map_err(|error| map_capture_io(error, "inspect watched folder"))?;
    let root_stamp = file_stamp(&root_metadata);
    let mut files = BTreeMap::new();
    let mut directories = BTreeSet::new();
    let mut directory_stamps = BTreeMap::new();
    let mut warnings = Vec::new();
    directory_stamps.insert(String::new(), root_stamp.clone());
    let mut pending = vec![(root.to_path_buf(), String::new(), root_stamp)];

    while let Some((directory_path, _relative_directory, expected_stamp)) = pending.pop() {
        let before_metadata = fs::symlink_metadata(&directory_path)
            .map_err(|error| map_capture_io(error, "inspect a folder during scan"))?;
        if is_reparse_point(&before_metadata) || !before_metadata.is_dir() {
            return Err(CaptureFailure::Concurrent(format!(
                "Folder changed while scanning: {}",
                display_relative(root, &directory_path)
            )));
        }
        let before_stamp = file_stamp(&before_metadata);
        if before_stamp != expected_stamp {
            return Err(CaptureFailure::Concurrent(format!(
                "Folder metadata changed while scanning: {}",
                display_relative(root, &directory_path)
            )));
        }

        let entries = fs::read_dir(&directory_path)
            .map_err(|error| map_capture_io(error, "read a folder during scan"))?;
        for entry in entries {
            let entry = entry.map_err(|error| map_capture_io(error, "read a folder entry"))?;
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path)
                .map_err(|error| map_capture_io(error, "inspect a folder entry"))?;
            let display_path = display_relative(root, &path);

            if is_reparse_point(&metadata) {
                warnings.push(format!(
                    "Skipped symbolic link or reparse point: {display_path}"
                ));
                continue;
            }
            let Some(relative) = portable_relative_path(root, &path) else {
                warnings.push(format!(
                    "Skipped a path with a non-portable or invalid UTF-8 component: {display_path}"
                ));
                continue;
            };

            if metadata.is_dir() {
                directories.insert(relative.clone());
                let stamp = file_stamp(&metadata);
                directory_stamps.insert(relative.clone(), stamp.clone());
                pending.push((path, relative, stamp));
            } else if metadata.is_file() {
                files.insert(
                    relative,
                    ScannedFile {
                        path,
                        stamp: file_stamp(&metadata),
                    },
                );
            } else {
                warnings.push(format!("Skipped a non-file system entry: {display_path}"));
            }
        }

        let after_metadata = fs::symlink_metadata(&directory_path)
            .map_err(|error| map_capture_io(error, "recheck a folder after scan"))?;
        if is_reparse_point(&after_metadata)
            || !after_metadata.is_dir()
            || file_stamp(&after_metadata) != before_stamp
        {
            return Err(CaptureFailure::Concurrent(format!(
                "Folder changed while scanning: {}",
                display_relative(root, &directory_path)
            )));
        }
    }

    warnings.sort();
    warnings.dedup();
    Ok(TreeScan {
        root: root.to_path_buf(),
        files,
        directories,
        directory_stamps,
        warnings,
    })
}

fn stage_file(
    scanned: &ScannedFile,
    scan: &TreeScan,
    blob_directory: &Path,
) -> std::result::Result<StagedBlob, CaptureFailure> {
    let expected = &scanned.stamp;
    let before_path = fs::symlink_metadata(&scanned.path)
        .map_err(|error| map_capture_io(error, "recheck a file before reading"))?;
    if is_reparse_point(&before_path)
        || !before_path.is_file()
        || file_stamp(&before_path) != *expected
    {
        return Err(CaptureFailure::Concurrent(format!(
            "File changed before it could be read: {}",
            scanned.path.display()
        )));
    }

    let mut source = open_read_nofollow(&scanned.path)
        .map_err(|error| map_capture_io(error, "open a file for checkpoint"))?;
    let opened_metadata = source
        .metadata()
        .map_err(|error| map_capture_io(error, "inspect an opened file"))?;
    if is_reparse_point(&opened_metadata)
        || !opened_metadata.is_file()
        || file_stamp(&opened_metadata) != *expected
    {
        return Err(CaptureFailure::Concurrent(format!(
            "File changed before it could be read: {}",
            scanned.path.display()
        )));
    }

    let (first_hash, bytes) = hash_reader(&mut source)
        .map_err(|error| map_capture_io(error, "read a file for checkpoint"))?;
    let destination = blob_directory.join(&first_hash);
    let mut staged = match fs::symlink_metadata(&destination) {
        Ok(metadata)
            if metadata.is_file() && !is_reparse_point(&metadata) && metadata.len() == bytes =>
        {
            None
        }
        Ok(_) => return Err(anyhow!("Stored blob is invalid: {}", destination.display()).into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Some(create_temp_file(blob_directory)?)
        }
        Err(error) => return Err(anyhow!(error).context("inspect existing blob").into()),
    };

    source.seek(SeekFrom::Start(0)).map_err(|error| {
        CaptureFailure::Other(anyhow!(error).context("rewind source file for consistency check"))
    })?;
    let second_pass = match &mut staged {
        Some((_, file)) => hash_and_copy(&mut source, file),
        None => hash_reader(&mut source),
    };
    let (second_hash, second_bytes) = second_pass
        .map_err(|error| map_capture_io(error, "recheck file contents and stage new data"))?;
    let after_open_metadata = source
        .metadata()
        .map_err(|error| map_capture_io(error, "recheck an opened file"))?;
    let after_path_metadata = fs::symlink_metadata(&scanned.path)
        .map_err(|error| map_capture_io(error, "recheck a file after reading"))?;
    if is_reparse_point(&after_open_metadata)
        || is_reparse_point(&after_path_metadata)
        || file_stamp(&after_open_metadata) != *expected
        || file_stamp(&after_path_metadata) != *expected
        || first_hash != second_hash
        || bytes != expected.len
        || bytes != second_bytes
    {
        return Err(CaptureFailure::Concurrent(format!(
            "File changed while it was being read: {}",
            scanned.path.display()
        )));
    }

    let relative = portable_relative_path(&scan.root, &scanned.path).ok_or_else(|| {
        CaptureFailure::Other(anyhow!(
            "scanned file path became invalid: {}",
            scanned.path.display()
        ))
    })?;
    let expected_directory_stamp = scan
        .directory_stamps
        .get(&parent_relative(&relative))
        .or_else(|| scan.directory_stamps.get(""));
    if let Some(expected_directory_stamp) = expected_directory_stamp {
        let parent = scanned.path.parent().unwrap_or(Path::new("."));
        let parent_metadata = fs::symlink_metadata(parent)
            .map_err(|error| map_capture_io(error, "recheck the parent folder after reading"))?;
        if is_reparse_point(&parent_metadata)
            || file_stamp(&parent_metadata) != *expected_directory_stamp
        {
            return Err(CaptureFailure::Concurrent(format!(
                "Parent folder changed while reading: {}",
                display_relative(&scan.root, parent)
            )));
        }
    }

    let temporary = if let Some((temporary, file)) = staged {
        file.sync_all()
            .map_err(|error| anyhow!(error).context("sync staged blob"))?;
        Some(temporary)
    } else {
        None
    };
    Ok(StagedBlob {
        record: FileRecord {
            hash: first_hash,
            bytes,
        },
        temporary,
    })
}

fn parent_relative(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| parent.to_owned())
        .unwrap_or_default()
}

fn hash_reader(reader: &mut impl Read) -> io::Result<(String, u64)> {
    hash_and_copy(reader, &mut io::sink())
}

fn hash_and_copy(reader: &mut impl Read, writer: &mut impl Write) -> io::Result<(String, u64)> {
    let mut hasher = blake3::Hasher::new();
    let mut bytes = 0u64;
    let mut buffer = [0u8; IO_BUFFER_SIZE];
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        writer.write_all(&buffer[..read])?;
        hasher.update(&buffer[..read]);
        bytes = bytes
            .checked_add(read as u64)
            .ok_or_else(|| io::Error::other("file size overflow"))?;
    }
    Ok((hasher.finalize().to_hex().to_string(), bytes))
}

fn verify_blob_file(path: &Path, expected_hash: &str, expected_bytes: u64) -> Result<()> {
    let file = open_regular_file(path)
        .with_context(|| format!("open existing blob {}", path.display()))?;
    let metadata = file.metadata().context("inspect existing blob")?;
    ensure!(
        metadata.len() == expected_bytes,
        "Existing blob has the wrong size: {}",
        path.display()
    );
    let (actual_hash, actual_bytes) = hash_reader(&mut &file)?;
    ensure!(
        actual_bytes == expected_bytes && actual_hash == expected_hash,
        "Existing blob failed its content hash check: {}",
        path.display()
    );
    Ok(())
}

fn create_temp_file(directory: &Path) -> std::result::Result<(TempPath, File), CaptureFailure> {
    for _ in 0..4 {
        let path = directory.join(format!(".tmp-{}", Uuid::new_v4()));
        let mut options = OpenOptions::new();
        options.write(true).read(true).create_new(true);
        set_nofollow(&mut options);
        match options.open(&path) {
            Ok(file) => return Ok((TempPath(path), file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(CaptureFailure::Other(
                    anyhow!(error).context("create staged blob"),
                ));
            }
        }
    }
    Err(CaptureFailure::Other(anyhow!(
        "could not allocate a unique staged blob name"
    )))
}

fn write_json_temp<T: Serialize>(directory: &Path, value: &T) -> Result<TempPath> {
    for _ in 0..4 {
        let path = directory.join(format!(".tmp-{}.json", Uuid::new_v4()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let temporary = TempPath(path);
                serde_json::to_writer(&mut file, value).context("serialize vault data")?;
                file.sync_all().context("sync temporary vault data")?;
                return Ok(temporary);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error).context("create temporary vault data"),
        }
    }
    bail!("could not allocate a unique temporary vault file")
}

fn publish_no_replace(temporary: &TempPath, destination: &Path) -> Result<()> {
    publish_new_file(&temporary.0, destination).with_context(|| {
        format!(
            "publish {} without replacing existing data",
            destination.display()
        )
    })?;
    if let Some(parent) = destination.parent() {
        sync_directory(parent)?;
    }
    Ok(())
}

fn publish_new_file(temporary: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return move_file(temporary, destination, false);
    #[cfg(not(windows))]
    fs::hard_link(temporary, destination)
}

fn atomic_replace(temporary: &Path, destination: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return move_file(temporary, destination, true);
    #[cfg(not(windows))]
    fs::rename(temporary, destination)
}

#[cfg(windows)]
fn move_file(temporary: &Path, destination: &Path, replace: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const REPLACE_EXISTING: u32 = 0x0000_0001;
    const WRITE_THROUGH: u32 = 0x0000_0008;
    #[link(name = "Kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    let existing: Vec<_> = temporary.as_os_str().encode_wide().chain([0]).collect();
    let new: Vec<_> = destination.as_os_str().encode_wide().chain([0]).collect();
    let flags = if replace {
        WRITE_THROUGH | REPLACE_EXISTING
    } else {
        WRITE_THROUGH
    };
    // Both paths are sibling files on the same volume and the buffers are NUL-terminated.
    let ok = unsafe { MoveFileExW(existing.as_ptr(), new.as_ptr(), flags) };
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        File::open(path)
            .with_context(|| format!("open directory {} for durable sync", path.display()))?
            .sync_all()
            .with_context(|| format!("sync directory {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn open_regular_file(path: &Path) -> Result<File> {
    let metadata =
        fs::symlink_metadata(path).with_context(|| format!("inspect file {}", path.display()))?;
    ensure!(
        metadata.is_file() && !is_reparse_point(&metadata),
        "Path is not a regular file: {}",
        path.display()
    );
    let file = open_read_nofollow(path).with_context(|| format!("open file {}", path.display()))?;
    let opened_metadata = file.metadata().context("inspect opened file")?;
    ensure!(
        opened_metadata.is_file() && !is_reparse_point(&opened_metadata),
        "Opened path is not a regular file: {}",
        path.display()
    );
    Ok(file)
}

fn open_read_nofollow(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    set_nofollow(&mut options);
    options.open(path)
}

fn set_nofollow(options: &mut OpenOptions) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(any(target_os = "linux", target_os = "android"))]
        const O_NOFOLLOW: i32 = 0x0002_0000;
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        const O_NOFOLLOW: i32 = 0x0000_0100;
        #[cfg(not(any(
            target_os = "linux",
            target_os = "android",
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )))]
        const O_NOFOLLOW: i32 = 0;
        options.custom_flags(O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
}

fn file_stamp(metadata: &Metadata) -> FileStamp {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        FileStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
            is_reparse_point: is_reparse_point(metadata),
            dev: metadata.dev(),
            ino: metadata.ino(),
            mtime: metadata.mtime(),
            mtime_nsec: metadata.mtime_nsec(),
            ctime: metadata.ctime(),
            ctime_nsec: metadata.ctime_nsec(),
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        FileStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
            is_reparse_point: is_reparse_point(metadata),
            creation_time: metadata.creation_time(),
            last_write_time: metadata.last_write_time(),
            file_attributes: metadata.file_attributes(),
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        FileStamp {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            is_file: metadata.is_file(),
            is_dir: metadata.is_dir(),
            is_reparse_point: is_reparse_point(metadata),
        }
    }
}

fn is_reparse_point(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        return metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    #[cfg(not(windows))]
    false
}

fn map_capture_io(error: io::Error, action: &str) -> CaptureFailure {
    if error.kind() == io::ErrorKind::NotFound {
        CaptureFailure::Concurrent(format!("A path disappeared while attempting to {action}."))
    } else {
        CaptureFailure::Other(anyhow!(error).context(action.to_owned()))
    }
}

fn portable_relative_path(root: &Path, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return None;
        };
        let name = name.to_str()?;
        if !portable_component(name) {
            return None;
        }
        parts.push(name);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn portable_component(component: &str) -> bool {
    if component.is_empty()
        || component == "."
        || component == ".."
        || component.ends_with(['.', ' '])
        || component.chars().any(|character| {
            character.is_control()
                || matches!(
                    character,
                    '\\' | '/' | ':' | '<' | '>' | '"' | '|' | '?' | '*'
                )
        })
    {
        return false;
    }
    let stem = component
        .split('.')
        .next()
        .unwrap_or(component)
        .trim_end_matches(['.', ' ']);
    let uppercase = stem.to_ascii_uppercase();
    if matches!(uppercase.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return false;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(suffix) = uppercase.strip_prefix(prefix)
            && suffix.len() == 1
            && matches!(suffix.as_bytes()[0], b'1'..=b'9')
        {
            return false;
        }
    }
    true
}

fn display_relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn validate_hash(hash: &str) -> Result<()> {
    ensure!(
        hash.len() == 64
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Invalid BLAKE3 hash path."
    );
    Ok(())
}

fn validate_snapshot_id(id: &str) -> Result<()> {
    let parsed = Uuid::parse_str(id).context("invalid snapshot UUID")?;
    ensure!(
        parsed.to_string() == id,
        "Snapshot UUID must use its canonical lowercase form."
    );
    Ok(())
}

fn validate_snapshot(snapshot: &Snapshot) -> Result<()> {
    validate_snapshot_id(&snapshot.id)?;
    let mut all_paths = BTreeSet::new();
    for (path, record) in &snapshot.files {
        ensure!(
            valid_portable_relative(path),
            "Invalid snapshot file path: {path:?}"
        );
        validate_hash(&record.hash)?;
        ensure!(all_paths.insert(path), "Duplicate snapshot path: {path}");
    }
    for path in &snapshot.directories {
        ensure!(
            valid_portable_relative(path),
            "Invalid snapshot directory path: {path:?}"
        );
        ensure!(
            all_paths.insert(path),
            "Snapshot path is both a file and a directory: {path}"
        );
    }
    Ok(())
}

fn valid_portable_relative(path: &str) -> bool {
    if path.is_empty() || path.contains('\\') {
        return false;
    }
    path.split('/').all(portable_component)
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    ensure!(
        manifest.version == MANIFEST_VERSION,
        "Unsupported vault manifest version."
    );
    ensure!(
        manifest.root.is_absolute(),
        "Vault manifest contains a non-absolute watched folder path."
    );
    let normalized_root = normalize_absolute(&manifest.root)?;
    ensure!(
        same_path(&normalized_root, &manifest.root),
        "Vault manifest watched folder path is not normalized."
    );
    let mut ids = BTreeSet::new();
    let mut previous = None;
    for entry in &manifest.snapshots {
        validate_snapshot_id(&entry.id)?;
        ensure!(
            ids.insert(&entry.id),
            "Vault manifest contains a duplicate snapshot ID."
        );
        if let Some(previous_ms) = previous {
            ensure!(
                entry.captured_ms > previous_ms,
                "Vault snapshot timestamps are not strictly increasing."
            );
        }
        previous = Some(entry.captured_ms);
    }
    Ok(())
}

fn next_timestamp(previous: Option<u64>) -> Result<u64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64;
    match previous {
        Some(previous) => Ok(now.max(
            previous
                .checked_add(1)
                .context("checkpoint timestamp overflow")?,
        )),
        None => Ok(now),
    }
}
