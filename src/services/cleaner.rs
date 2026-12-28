use crate::models::{BrowserType, CleanError, CleanResult, FileEntry, ScanResult};
use crate::services::SecurityAuditor;
use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tracing::{debug, info, warn};

const ALREADY_REMOVED_REASON: &str = "Already removed before cleanup reached it";

#[derive(Debug, Clone, Copy)]
pub struct CleanOptions {
    pub max_files_per_operation: usize,
    pub max_size_per_operation: u64,
}

impl Default for CleanOptions {
    fn default() -> Self {
        Self {
            max_files_per_operation: usize::MAX,
            max_size_per_operation: u64::MAX,
        }
    }
}

pub struct Cleaner {
    security: SecurityAuditor,
    cancelled: Arc<AtomicBool>,
    options: CleanOptions,
}

impl Cleaner {
    pub fn new() -> Self {
        Self::with_options(CleanOptions::default())
    }

    pub fn with_options(options: CleanOptions) -> Self {
        Self::with_options_and_cancellation(options, Arc::new(AtomicBool::new(false)))
    }

    pub fn with_options_and_cancellation(
        options: CleanOptions,
        cancelled: Arc<AtomicBool>,
    ) -> Self {
        // Directory symlinks are deliberately never traversed. Keeping this
        // field false also protects users with an older config that enabled
        // the removed unsafe option.
        let security = SecurityAuditor::new();

        Self {
            security,
            cancelled,
            options,
        }
    }

    #[cfg(test)]
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    pub fn validate_operation(&self, scan_result: &ScanResult) -> Result<(), String> {
        if scan_result.file_count > self.options.max_files_per_operation {
            return Err(format!(
                "Cleanup blocked by safety limit: {} files found, limit is {}.",
                scan_result.file_count, self.options.max_files_per_operation
            ));
        }

        if scan_result.total_size > self.options.max_size_per_operation {
            return Err(format!(
                "Cleanup blocked by safety limit: {} selected, limit is {} per operation. Raise the limit in Settings → Safety.",
                scan_result.formatted_size(),
                bytesize::ByteSize(self.options.max_size_per_operation)
            ));
        }

        Ok(())
    }

    #[cfg(test)]
    pub fn dry_run(&self, scan_result: &ScanResult) -> CleanResult {
        let mut result = CleanResult::new();

        if let Err(reason) = self.validate_operation(scan_result) {
            result.blocked(reason);
            return result;
        }

        for file in &scan_result.files {
            if self.is_cancelled() {
                result.cancelled = true;
                break;
            }

            let audit = self.security.audit_for_deletion(&file.path);
            if audit.is_safe {
                result.add_deleted_file(file.path.clone(), file.size);
            } else {
                for v in audit.violations {
                    result.add_skipped(file.path.clone(), v.to_string());
                }
            }
        }

        for dir in &scan_result.directories {
            if self.is_cancelled() {
                result.cancelled = true;
                break;
            }

            let audit = self.security.audit_for_deletion(&dir.path);
            if audit.is_safe {
                result.add_deleted_directory(dir.path.clone());
            } else {
                for v in audit.violations {
                    result.add_skipped(dir.path.clone(), v.to_string());
                }
            }
        }

        result
    }

    /// Build the (browser, base-path) lookup table once. Each entry's path
    /// comes from `cache_dir()`/`home_dir()` which both perform syscalls,
    /// so this is intentionally computed once per cleanup rather than per
    /// file.
    fn browser_path_table() -> Vec<(BrowserType, PathBuf)> {
        let mut paths = Vec::new();
        for browser in BrowserType::all() {
            for root in browser
                .cache_roots()
                .into_iter()
                .chain(browser.config_roots())
            {
                paths.push((*browser, root));
            }
        }
        paths
    }

    /// Check if a path belongs to a browser directory using a precomputed
    /// (browser, base-path) lookup table.
    fn browser_for_path(table: &[(BrowserType, PathBuf)], path: &Path) -> Option<BrowserType> {
        table
            .iter()
            .find(|(_, base)| path.starts_with(base))
            .map(|(browser, _)| *browser)
    }

    pub fn clean(&self, scan_result: &ScanResult) -> CleanResult {
        let mut result = CleanResult::new();

        if let Err(reason) = self.validate_operation(scan_result) {
            result.blocked(reason);
            warn!(
                "{}",
                result
                    .blocked_reason
                    .as_deref()
                    .unwrap_or("Cleanup blocked")
            );
            return result;
        }

        if self.is_cancelled() {
            result.cancelled = true;
            return result;
        }

        info!(
            "Starting cleanup: {} files, {} directories, {} total",
            scan_result.file_count,
            scan_result.dir_count,
            scan_result.formatted_size()
        );

        // Precompute browser detection state once instead of rescanning /proc
        // and rebuilding base paths for every file. Without this, a cleanup of
        // N files runs N * 9 directory walks of /proc, which freezes the UI
        // for large scan results.
        let browser_table = Self::browser_path_table();
        let running_browsers: HashSet<BrowserType> = BrowserType::running_browsers();
        let mut trash_info = Vec::new();

        for file in &scan_result.files {
            if self.is_cancelled() {
                result.cancelled = true;
                warn!("Cleanup cancelled by user");
                break;
            }

            // Re-check if the browser is running to prevent SQLite corruption (TOCTOU mitigation)
            if let Some(browser) = Self::browser_for_path(&browser_table, &file.path) {
                if running_browsers.contains(&browser) {
                    result.add_skipped(
                        file.path.clone(),
                        format!(
                            "{} is currently running — close it before cleaning to avoid data corruption",
                            browser.display_name()
                        ),
                    );
                    continue;
                }
            }

            if let Some(item) = scan_result.trash_items.get(&file.path) {
                trash_info.push((file, item));
            } else {
                self.clean_file(file, &mut result);
            }
        }

        let mut dirs: Vec<&FileEntry> = scan_result.directories.iter().collect();
        dirs.sort_by_key(|entry| std::cmp::Reverse(entry.path.components().count()));

        for dir in dirs {
            if self.is_cancelled() {
                result.cancelled = true;
                break;
            }

            match self.delete_directory(dir) {
                Ok(()) => {
                    result.add_deleted_directory(dir.path.clone());
                    debug!("Deleted directory: {}", dir.path.display());
                }
                Err(e) => {
                    if matches!(e, CleanError::DirectoryNotEmpty(_)) {
                        result.add_skipped(
                            dir.path.clone(),
                            "Directory was preserved because it is not empty",
                        );
                    } else if matches!(e, CleanError::AlreadyRemoved(_)) {
                        result.add_skipped(dir.path.clone(), ALREADY_REMOVED_REASON);
                    } else {
                        result.add_failed(dir.path.clone(), e.to_string());
                        warn!("Failed to delete directory {}: {}", dir.path.display(), e);
                    }
                }
            }
        }

        // A skipped child, a new file or a failed removal can leave a
        // trashed folder in place. Keep its restore information in that case.
        for (info, item) in trash_info {
            if self.is_cancelled() {
                result.cancelled = true;
                break;
            }
            if matches!(fs::symlink_metadata(item), Err(e) if e.kind() == ErrorKind::NotFound) {
                self.clean_file(info, &mut result);
            } else {
                result.add_skipped(
                    info.path.clone(),
                    "Restore information kept for an item still in Trash",
                );
            }
        }

        info!(
            "Cleanup complete: {} files deleted, {} freed, {} failed",
            result.files_deleted_count(),
            result.formatted_bytes_freed(),
            result.failed_count()
        );

        result
    }

    /// A scanned entry can disappear before cleanup reaches it, for example
    /// when a running application prunes its own cache. That is not a
    /// failure, so it is reported separately from real errors.
    fn ensure_present(path: &Path) -> Result<(), CleanError> {
        match fs::symlink_metadata(path) {
            Err(error) if error.kind() == ErrorKind::NotFound => {
                Err(CleanError::AlreadyRemoved(path.to_path_buf()))
            }
            _ => Ok(()),
        }
    }

    fn removal_error(path: &Path, error: std::io::Error) -> CleanError {
        match error.kind() {
            ErrorKind::NotFound => CleanError::AlreadyRemoved(path.to_path_buf()),
            ErrorKind::PermissionDenied => CleanError::PermissionDenied(path.to_path_buf()),
            _ => CleanError::IoError(error),
        }
    }

    fn verify_entry(&self, entry: &FileEntry) -> Result<(), CleanError> {
        let path = &entry.path;
        Self::ensure_present(path)?;

        let audit = self.security.audit_for_deletion(path);
        if !audit.is_safe {
            let violation = audit
                .violations
                .into_iter()
                .next()
                .map(|v| v.to_string())
                .unwrap_or_else(|| "Unknown security violation".to_string());
            return Err(CleanError::SecurityViolation(violation));
        }

        let metadata = self.security.verify_before_deletion(path).map_err(|e| {
            // The entry may have vanished after the presence check above.
            Self::ensure_present(path)
                .err()
                .unwrap_or_else(|| CleanError::SecurityViolation(e.to_string()))
        })?;

        if !entry.matches_metadata(&metadata) {
            return Err(CleanError::SecurityViolation(
                "Item changed since the scan; scan again before cleaning".to_string(),
            ));
        }
        Ok(())
    }

    fn clean_file(&self, file: &FileEntry, result: &mut CleanResult) {
        let removal = self.verify_entry(file).and_then(|()| {
            fs::remove_file(&file.path).map_err(|e| Self::removal_error(&file.path, e))
        });
        match removal {
            Ok(()) => {
                result.add_deleted_file(file.path.clone(), file.size);
                debug!("Deleted file: {}", file.path.display());
            }
            Err(CleanError::AlreadyRemoved(_)) => {
                result.add_skipped(file.path.clone(), ALREADY_REMOVED_REASON);
                debug!("Already removed: {}", file.path.display());
            }
            Err(e) => {
                result.add_failed(file.path.clone(), e.to_string());
                warn!("Failed to delete {}: {}", file.path.display(), e);
            }
        }
    }

    fn delete_directory(&self, dir: &FileEntry) -> Result<(), CleanError> {
        self.verify_entry(dir)?;
        let path = &dir.path;
        let is_empty = path
            .read_dir()
            .map(|mut d| d.next().is_none())
            .unwrap_or(false);

        if !is_empty {
            return Err(CleanError::DirectoryNotEmpty(path.to_path_buf()));
        }

        fs::remove_dir(path).map_err(|e| Self::removal_error(path, e))?;

        Ok(())
    }
}

impl Default for Cleaner {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::io::Write;
    use tempfile::TempDir;

    fn setup_test_dir() -> TempDir {
        let dir = TempDir::new().unwrap();

        let file1 = dir.path().join("test1.txt");
        let mut f = File::create(&file1).unwrap();
        f.write_all(b"test content 1").unwrap();

        let file2 = dir.path().join("test2.log");
        let mut f = File::create(&file2).unwrap();
        f.write_all(b"test content 2 longer").unwrap();

        let subdir = dir.path().join("subdir");
        fs::create_dir(&subdir).unwrap();

        let file3 = subdir.join("nested.txt");
        let mut f = File::create(&file3).unwrap();
        f.write_all(b"nested content").unwrap();

        dir
    }

    #[test]
    fn test_dry_run_no_deletion() {
        let dir = setup_test_dir();
        let cleaner = Cleaner::new();

        let mut scan = ScanResult::new();
        let file = dir.path().join("test1.txt");
        scan.add_file(FileEntry::for_test(file.clone()));

        let result = cleaner.dry_run(&scan);

        assert!(file.exists());
        assert_eq!(result.files_deleted_count(), 1);
    }

    #[test]
    fn test_clean_deletes_files() {
        let dir = setup_test_dir();
        let cleaner = Cleaner::new();

        let mut scan = ScanResult::new();
        let file = dir.path().join("test1.txt");
        scan.add_file(FileEntry::for_test(file.clone()));

        let result = cleaner.clean(&scan);
        assert_eq!(result.files_deleted_count(), 1);
        assert!(!file.exists());
    }

    #[test]
    fn trash_cleanup_removes_folders_but_keeps_metadata_for_surviving_items() {
        use crate::models::{SystemRule, SystemRuleType};
        let dir = tempfile::tempdir().unwrap();
        let files = dir.path().join("files");
        let info = dir.path().join("info");
        fs::create_dir(&info).unwrap();
        for name in ["empty", "nested", "changed"] {
            fs::create_dir_all(files.join(name)).unwrap();
            fs::write(info.join(format!("{name}.trashinfo")), b"restore").unwrap();
        }
        fs::create_dir(files.join("nested/subdir")).unwrap();
        fs::write(files.join("nested/subdir/data"), b"content").unwrap();
        let mut rule = SystemRule::new(SystemRuleType::Trash);
        rule.enabled = true;
        rule.custom_paths = Some(vec![info.clone(), files.clone()]);
        let mut scan = ScanResult::new();
        scan.merge(crate::services::Scanner::new().scan_system_rules(&[rule]));
        fs::write(files.join("changed/new"), b"preserve").unwrap();
        let result = Cleaner::new().clean(&scan);
        assert!(result.failed.is_empty());
        assert!(files.is_dir() && info.is_dir());
        for name in ["empty", "nested"] {
            assert!(!files.join(name).exists());
            assert!(!info.join(format!("{name}.trashinfo")).exists());
        }
        assert!(files.join("changed/new").exists());
        assert!(info.join("changed.trashinfo").exists());
    }

    #[test]
    fn changed_and_replaced_files_are_preserved_after_preview() {
        let dir = tempfile::tempdir().unwrap();
        let replaced = dir.path().join("replaced");
        let grown = dir.path().join("grown");
        fs::write(&replaced, b"old").unwrap();
        fs::write(&grown, b"old").unwrap();
        let scan = crate::services::Scanner::new().scan_directory(dir.path(), false);
        assert_eq!(scan.total_size, 6);
        fs::rename(&replaced, dir.path().join("original")).unwrap();
        fs::write(&replaced, b"new").unwrap();
        fs::write(&grown, b"now larger than the limit").unwrap();

        let result = Cleaner::with_options(CleanOptions {
            max_size_per_operation: 6,
            ..Default::default()
        })
        .clean(&scan);
        assert_eq!(result.failed_count(), 2);
        assert_eq!(result.bytes_freed, 0);
        assert_eq!(fs::read(&replaced).unwrap(), b"new");
        assert_eq!(fs::read(&grown).unwrap(), b"now larger than the limit");
    }

    #[test]
    fn test_cancellation() {
        let cleaner = Cleaner::new();
        cleaner.cancel();

        let scan = ScanResult::new();
        let result = cleaner.clean(&scan);

        assert!(result.cancelled);
    }

    #[test]
    fn files_removed_after_the_scan_are_skipped_not_failed() {
        let dir = setup_test_dir();
        let cleaner = Cleaner::new();

        let mut scan = ScanResult::new();
        let vanished = dir.path().join("test1.txt");
        scan.add_file(FileEntry::for_test(vanished.clone()));
        scan.add_file(FileEntry::for_test(dir.path().join("test2.log")));
        fs::remove_file(&vanished).unwrap();

        let result = cleaner.clean(&scan);
        assert!(
            result.failed.is_empty(),
            "unexpected failures: {:?}",
            result.failed
        );
        assert_eq!(result.files_deleted_count(), 1);
        assert_eq!(result.skipped.len(), 1);
        assert_eq!(result.skipped[0].0, vanished);
        assert_eq!(result.skipped[0].1, ALREADY_REMOVED_REASON);
    }

    #[test]
    fn directories_removed_after_the_scan_are_skipped_not_failed() {
        let dir = setup_test_dir();
        let cleaner = Cleaner::new();

        let gone = dir.path().join("gone");
        fs::create_dir(&gone).unwrap();
        let mut scan = ScanResult::new();
        scan.add_directory(FileEntry::for_test(gone.clone()));
        fs::remove_dir(&gone).unwrap();

        let result = cleaner.clean(&scan);
        assert!(
            result.failed.is_empty(),
            "unexpected failures: {:?}",
            result.failed
        );
        assert_eq!(
            result.skipped,
            vec![(gone, ALREADY_REMOVED_REASON.to_string())]
        );
    }

    #[test]
    fn cleanup_is_blocked_when_file_limit_is_exceeded() {
        let dir = setup_test_dir();
        let cleaner = Cleaner::with_options(CleanOptions {
            max_files_per_operation: 1,
            ..CleanOptions::default()
        });

        let mut scan = ScanResult::new();
        scan.add_file(FileEntry::for_test(dir.path().join("test1.txt")));
        scan.add_file(FileEntry::for_test(dir.path().join("test2.log")));

        let result = cleaner.clean(&scan);
        assert!(result.is_blocked());
        assert!(dir.path().join("test1.txt").exists());
    }
}
