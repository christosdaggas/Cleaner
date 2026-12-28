use std::collections::HashMap;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub path: PathBuf,
    pub size: u64,
    pub is_directory: bool,
    pub is_symlink: bool,
    identity: (u64, u64),
    modified: (i64, i64),
}

impl FileEntry {
    pub fn from_metadata(path: PathBuf, metadata: &Metadata) -> Self {
        Self {
            path,
            size: if metadata.is_file() {
                metadata.len()
            } else {
                0
            },
            is_directory: metadata.is_dir(),
            is_symlink: metadata.is_symlink(),
            identity: (metadata.dev(), metadata.ino()),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
        }
    }

    pub fn matches_metadata(&self, metadata: &Metadata) -> bool {
        // Removing the scanned children changes their parent's timestamps.
        !self.is_symlink
            && self.identity == (metadata.dev(), metadata.ino())
            && if self.is_directory {
                metadata.is_dir()
            } else {
                metadata.is_file()
                    && self.size == metadata.len()
                    && self.modified == (metadata.mtime(), metadata.mtime_nsec())
            }
    }

    #[cfg(test)]
    pub fn for_test(path: PathBuf) -> Self {
        let metadata = std::fs::symlink_metadata(&path).unwrap();
        Self::from_metadata(path, &metadata)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScanResult {
    pub files: Vec<FileEntry>,
    pub directories: Vec<FileEntry>,
    /// Restore metadata must outlive the corresponding item in Trash.
    pub trash_items: HashMap<PathBuf, PathBuf>,
    pub total_size: u64,
    pub file_count: usize,
    pub dir_count: usize,
    pub skipped: Vec<(PathBuf, String)>,
    pub security_violations: Vec<String>,
    pub errors: Vec<String>,
    pub cancelled: bool,
}

impl ScanResult {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_file(&mut self, entry: FileEntry) {
        self.total_size += entry.size;
        self.file_count += 1;
        self.files.push(entry);
    }

    pub fn add_directory(&mut self, entry: FileEntry) {
        self.dir_count += 1;
        self.directories.push(entry);
    }

    pub fn add_skipped(&mut self, path: PathBuf, reason: impl Into<String>) {
        self.skipped.push((path, reason.into()));
    }

    pub fn add_security_violation(&mut self, violation: impl Into<String>) {
        self.security_violations.push(violation.into());
    }

    pub fn add_error(&mut self, error: impl Into<String>) {
        self.errors.push(error.into());
    }

    pub fn merge(&mut self, other: ScanResult) {
        let mut seen_files: std::collections::HashSet<PathBuf> =
            self.files.iter().map(|entry| entry.path.clone()).collect();
        for file in other.files {
            if seen_files.insert(file.path.clone()) {
                self.add_file(file);
            }
        }

        let mut seen_directories: std::collections::HashSet<PathBuf> = self
            .directories
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        for directory in other.directories {
            if seen_directories.insert(directory.path.clone()) {
                self.add_directory(directory);
            }
        }
        self.trash_items.extend(other.trash_items);
        self.skipped.extend(other.skipped);
        self.security_violations.extend(other.security_violations);
        self.errors.extend(other.errors);
        self.cancelled |= other.cancelled;
    }

    pub fn has_security_violations(&self) -> bool {
        !self.security_violations.is_empty()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.directories.is_empty()
    }

    pub fn formatted_size(&self) -> String {
        bytesize::ByteSize(self.total_size).to_string()
    }
}

#[derive(Debug, Error)]
pub enum CleanError {
    #[error("Permission denied: {0}")]
    PermissionDenied(PathBuf),

    #[error("Security violation: {0}")]
    SecurityViolation(String),

    #[error("IO error: {0}")]
    IoError(#[from] std::io::Error),

    #[error("Directory not empty: {0}")]
    DirectoryNotEmpty(PathBuf),

    #[error("Already removed: {0}")]
    AlreadyRemoved(PathBuf),
}

#[derive(Debug, Clone, Default)]
pub struct CleanResult {
    pub deleted_files: Vec<PathBuf>,
    pub deleted_directories: Vec<PathBuf>,
    pub bytes_freed: u64,
    pub failed: Vec<(PathBuf, String)>,
    pub skipped: Vec<(PathBuf, String)>,
    pub cancelled: bool,
    pub blocked_reason: Option<String>,
}

impl CleanResult {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_deleted_file(&mut self, path: PathBuf, size: u64) {
        self.bytes_freed += size;
        self.deleted_files.push(path);
    }

    pub fn add_deleted_directory(&mut self, path: PathBuf) {
        self.deleted_directories.push(path);
    }

    pub fn add_failed(&mut self, path: PathBuf, reason: impl Into<String>) {
        self.failed.push((path, reason.into()));
    }

    pub fn add_skipped(&mut self, path: PathBuf, reason: impl Into<String>) {
        self.skipped.push((path, reason.into()));
    }

    pub fn files_deleted_count(&self) -> usize {
        self.deleted_files.len()
    }

    pub fn failed_count(&self) -> usize {
        self.failed.len()
    }

    pub fn blocked(&mut self, reason: impl Into<String>) {
        self.blocked_reason = Some(reason.into());
    }

    #[cfg(test)]
    pub fn is_blocked(&self) -> bool {
        self.blocked_reason.is_some()
    }

    pub fn formatted_bytes_freed(&self) -> String {
        bytesize::ByteSize(self.bytes_freed).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_deduplicates_paths_and_totals() {
        let file = tempfile::NamedTempFile::new().unwrap();
        file.as_file().set_len(1_000).unwrap();
        let entry = FileEntry::for_test(file.path().to_path_buf());
        let mut first = ScanResult::new();
        first.add_file(entry.clone());
        let mut second = ScanResult::new();
        second.add_file(entry);

        first.merge(second);

        assert_eq!(first.file_count, 1);
        assert_eq!(first.total_size, 1_000);
        assert_eq!(first.files.len(), 1);
    }

    #[test]
    fn merge_propagates_cancellation() {
        let mut first = ScanResult::new();
        let mut second = ScanResult::new();
        second.cancelled = true;
        first.merge(second);
        assert!(first.cancelled);
    }
}
