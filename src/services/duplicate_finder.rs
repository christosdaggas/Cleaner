use gio::prelude::*;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::hash::Hasher;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;
use thiserror::Error;
use walkdir::WalkDir;

const SAMPLE_BYTES: usize = 64 * 1024;
const HASH_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_SKIPPED_ENTRIES: usize = 100;
const MAX_PROGRESS_PERIOD: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateScanStage {
    Collecting,
    Sampling,
    Hashing,
    Comparing,
}

#[derive(Debug, Clone)]
pub struct DuplicateScanProgress {
    pub stage: DuplicateScanStage,
    pub files_seen: u64,
    pub directories_seen: u64,
    pub processed: u64,
    pub total: u64,
    pub current_path: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy)]
pub struct DuplicateScanOptions {
    pub minimum_size: u64,
    pub stay_on_filesystem: bool,
}

impl Default for DuplicateScanOptions {
    fn default() -> Self {
        Self {
            minimum_size: 1024 * 1024,
            stay_on_filesystem: true,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DuplicateFile {
    pub path: PathBuf,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone)]
pub struct DuplicateGroup {
    /// The keeper is always first; the remaining entries are copies.
    pub files: Vec<DuplicateFile>,
    pub wasted_bytes: u64,
}

impl DuplicateGroup {
    pub fn reclamation_bytes(&self) -> u64 {
        self.files
            .first()
            .map(|keeper| {
                keeper
                    .size
                    .saturating_mul(self.files.len().saturating_sub(1) as u64)
            })
            .unwrap_or(0)
    }

    pub fn refresh_wasted_bytes(&mut self) {
        self.wasted_bytes = self.reclamation_bytes();
    }
}

#[derive(Debug, Clone, Default)]
pub struct DuplicateScanResult {
    pub roots: Vec<PathBuf>,
    pub groups: Vec<DuplicateGroup>,
    pub files_scanned: u64,
    pub candidate_files: u64,
    pub skipped: Vec<String>,
}

impl DuplicateScanResult {
    pub fn total_wasted_bytes(&self) -> u64 {
        self.groups.iter().map(|group| group.wasted_bytes).sum()
    }

    pub fn duplicate_file_count(&self) -> usize {
        self.groups
            .iter()
            .map(|group| group.files.len().saturating_sub(1))
            .sum()
    }

    pub fn trash_targets(&self, selected: impl Fn(&Path) -> bool) -> Vec<DuplicateTrashTarget> {
        let mut targets = Vec::new();
        for group in &self.groups {
            if let Some((keeper, copies)) = group.files.split_first() {
                for copy in copies.iter().filter(|file| selected(&file.path)) {
                    targets.push(DuplicateTrashTarget {
                        copy: copy.clone(),
                        keeper: keeper.clone(),
                    });
                }
            }
        }
        targets
    }
}

#[derive(Debug, Error)]
pub enum DuplicateScanError {
    #[error("The duplicate scan was cancelled")]
    Cancelled,
    #[error("No readable folders were selected")]
    NoRoots,
}

#[derive(Debug, Clone)]
pub struct DuplicateTrashTarget {
    pub copy: DuplicateFile,
    keeper: DuplicateFile,
}

#[derive(Debug, Default)]
pub struct DuplicateTrashResult {
    pub moved: Vec<(PathBuf, u64)>,
    pub failed: Vec<(PathBuf, String)>,
}

impl DuplicateTrashResult {
    pub fn bytes_moved(&self) -> u64 {
        self.moved.iter().map(|(_, size)| *size).sum()
    }
}

pub fn find_duplicates(
    roots: &[PathBuf],
    options: DuplicateScanOptions,
    cancelled: Arc<AtomicBool>,
    mut progress: impl FnMut(DuplicateScanProgress) + Send,
) -> Result<DuplicateScanResult, DuplicateScanError> {
    let mut skipped = Vec::new();
    let trash = data_trash();
    let roots = canonical_roots(roots, trash.as_deref(), &mut skipped);
    if roots.is_empty() {
        return Err(DuplicateScanError::NoRoots);
    }

    let mut hard_links = HashSet::new();
    let mut by_size: HashMap<u64, Vec<DuplicateFile>> = HashMap::new();
    let mut files_scanned = 0u64;
    let mut directories_seen = 0u64;

    for root in &roots {
        let walker = WalkDir::new(root)
            .follow_links(false)
            .same_file_system(options.stay_on_filesystem)
            .max_open(32)
            .into_iter()
            .filter_entry(|entry| {
                !entry.file_type().is_dir() || !is_trash_dir(entry.path(), trash.as_deref())
            });

        for entry in walker {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DuplicateScanError::Cancelled);
            }

            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    push_skipped(&mut skipped, error.to_string());
                    continue;
                }
            };

            let path = entry.path();
            let metadata = match fs::symlink_metadata(path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    push_skipped(&mut skipped, format!("{}: {error}", path.display()));
                    continue;
                }
            };

            if metadata.file_type().is_symlink() {
                continue;
            }

            if metadata.is_file() {
                let identity = (metadata.dev(), metadata.ino());
                if metadata.nlink() > 1 && !hard_links.insert(identity) {
                    continue;
                }

                files_scanned += 1;
                let size = metadata.len();
                if size > 0 && size >= options.minimum_size {
                    by_size.entry(size).or_default().push(DuplicateFile {
                        path: path.to_path_buf(),
                        size,
                        modified: metadata.modified().ok(),
                        device: metadata.dev(),
                        inode: metadata.ino(),
                    });
                }

                if files_scanned.is_multiple_of(MAX_PROGRESS_PERIOD) {
                    progress(DuplicateScanProgress {
                        stage: DuplicateScanStage::Collecting,
                        files_seen: files_scanned,
                        directories_seen,
                        processed: 0,
                        total: 0,
                        current_path: Some(path.to_path_buf()),
                    });
                }
                continue;
            }

            if metadata.is_dir() {
                directories_seen += 1;
            }
        }
    }

    progress(DuplicateScanProgress {
        stage: DuplicateScanStage::Collecting,
        files_seen: files_scanned,
        directories_seen,
        processed: 0,
        total: 0,
        current_path: None,
    });

    let mut candidate_groups: Vec<Vec<DuplicateFile>> = by_size
        .into_values()
        .filter(|files| files.len() > 1)
        .collect();
    candidate_groups.sort_by(|left, right| {
        right[0]
            .size
            .cmp(&left[0].size)
            .then_with(|| left[0].path.cmp(&right[0].path))
    });

    let candidate_count: u64 = candidate_groups
        .iter()
        .map(|group| group.len() as u64)
        .sum();
    // Reserve one step per candidate for each pass. Credit eliminated files
    // for the passes they skip, keeping the denominator fixed throughout.
    let total = 3 * candidate_count;
    let mut report = |stage, processed, path: Option<&Path>| {
        progress(DuplicateScanProgress {
            stage,
            files_seen: files_scanned,
            directories_seen,
            processed,
            total,
            current_path: path.map(Path::to_path_buf),
        });
    };
    let mut sampled: HashMap<(u64, u64), Vec<DuplicateFile>> = HashMap::new();
    let mut processed = 0u64;

    for group in candidate_groups {
        for file in group {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DuplicateScanError::Cancelled);
            }
            processed += 1;
            let file_path = file.path.clone();
            match sample_signature(&file.path, &cancelled) {
                Ok(signature) => sampled
                    .entry((file.size, signature))
                    .or_default()
                    .push(file),
                Err(_) if cancelled.load(Ordering::Relaxed) => {
                    return Err(DuplicateScanError::Cancelled);
                }
                Err(error) => {
                    push_skipped(&mut skipped, format!("{}: {error}", file.path.display()))
                }
            }
            if processed.is_multiple_of(MAX_PROGRESS_PERIOD) || processed == candidate_count {
                report(DuplicateScanStage::Sampling, processed, Some(&file_path));
            }
        }
    }

    let full_candidates: Vec<Vec<DuplicateFile>> = sampled
        .into_values()
        .filter(|files| files.len() > 1)
        .collect();
    let full_candidate_count: u64 = full_candidates.iter().map(|files| files.len() as u64).sum();
    processed += candidate_count - full_candidate_count;
    let mut fully_hashed: HashMap<(u64, u64), Vec<DuplicateFile>> = HashMap::new();

    if full_candidate_count > 0 {
        report(DuplicateScanStage::Hashing, processed, None);
    }
    for bucket in full_candidates {
        for file in bucket {
            if cancelled.load(Ordering::Relaxed) {
                return Err(DuplicateScanError::Cancelled);
            }
            processed += 1;
            let file_path = file.path.clone();
            match full_signature(&file.path, &cancelled) {
                Ok(signature) => fully_hashed
                    .entry((file.size, signature))
                    .or_default()
                    .push(file),
                Err(_) if cancelled.load(Ordering::Relaxed) => {
                    return Err(DuplicateScanError::Cancelled);
                }
                Err(error) => {
                    push_skipped(&mut skipped, format!("{}: {error}", file.path.display()))
                }
            }
            if processed.is_multiple_of(MAX_PROGRESS_PERIOD) {
                report(DuplicateScanStage::Hashing, processed, Some(&file_path));
            }
        }
    }

    fully_hashed.retain(|_, files| files.len() > 1);
    processed = total
        - fully_hashed
            .values()
            .map(|files| files.len() as u64)
            .sum::<u64>();
    let mut groups = Vec::new();
    if !fully_hashed.is_empty() {
        report(DuplicateScanStage::Comparing, processed, None);
    }
    for bucket in fully_hashed.into_values() {
        let classes = partition_by_content(bucket, &cancelled, &mut skipped, |path| {
            if processed.is_multiple_of(MAX_PROGRESS_PERIOD) {
                report(DuplicateScanStage::Comparing, processed, Some(path));
            }
            processed += 1;
        })?;
        for mut class in classes {
            if class.len() < 2 {
                continue;
            }
            order_group(&mut class, &roots);
            let wasted_bytes = class[0]
                .size
                .saturating_mul(class.len().saturating_sub(1) as u64);
            groups.push(DuplicateGroup {
                files: class,
                wasted_bytes,
            });
        }
    }

    groups.sort_by(|left, right| {
        right
            .wasted_bytes
            .cmp(&left.wasted_bytes)
            .then_with(|| left.files[0].path.cmp(&right.files[0].path))
    });

    if cancelled.load(Ordering::Relaxed) {
        return Err(DuplicateScanError::Cancelled);
    }
    if total > 0 {
        report(DuplicateScanStage::Comparing, total, None);
    }
    Ok(DuplicateScanResult {
        roots,
        groups,
        files_scanned,
        candidate_files: candidate_count,
        skipped,
    })
}

pub fn move_duplicates_to_trash(
    roots: &[PathBuf],
    targets: &[DuplicateTrashTarget],
) -> DuplicateTrashResult {
    let mut result = DuplicateTrashResult::default();
    let canonical_roots = canonical_roots(roots, data_trash().as_deref(), &mut Vec::new());

    for target in targets {
        let copy = &target.copy;
        if let Err(reason) = validate_pair(&canonical_roots, target) {
            result.failed.push((copy.path.clone(), reason));
            continue;
        }

        let file = gio::File::for_path(&copy.path);
        match file.trash(None::<&gio::Cancellable>) {
            Ok(()) => result.moved.push((copy.path.clone(), copy.size)),
            Err(error) => result.failed.push((copy.path.clone(), error.to_string())),
        }
    }

    result
}

fn data_trash() -> Option<PathBuf> {
    let trash = dirs::data_local_dir()?.join("Trash");
    Some(fs::canonicalize(&trash).unwrap_or(trash))
}

fn is_trash_dir(path: &Path, data_trash: Option<&Path>) -> bool {
    // Both the home Trash and the two freedesktop layouts on other volumes.
    Some(path) == data_trash
        || path.ends_with(".local/share/Trash")
        || path.ends_with(".Trash")
        || path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix(".Trash-"))
            .is_some_and(|uid| uid.parse::<u32>().is_ok())
}

fn canonical_roots(
    roots: &[PathBuf],
    trash: Option<&Path>,
    skipped: &mut Vec<String>,
) -> Vec<PathBuf> {
    let mut unique: Vec<PathBuf> = Vec::new();
    for root in roots {
        let root = match fs::canonicalize(root) {
            Ok(path) => path,
            Err(error) => {
                push_skipped(skipped, format!("{}: {error}", root.display()));
                continue;
            }
        };
        if !root.is_dir() || root.ancestors().any(|path| is_trash_dir(path, trash)) {
            push_skipped(
                skipped,
                format!("{}: not a scannable folder", root.display()),
            );
            continue;
        }
        if unique
            .iter()
            .any(|existing| root == *existing || root.starts_with(existing))
        {
            continue;
        }
        unique.retain(|existing| !existing.starts_with(&root));
        unique.push(root);
    }
    unique
}

fn validate_pair(roots: &[PathBuf], target: &DuplicateTrashTarget) -> Result<(), String> {
    let DuplicateTrashTarget { keeper, copy } = target;
    if (keeper.device, keeper.inode) == (copy.device, copy.inode) {
        return Err("The kept file and selected copy must be separate files".to_string());
    }
    let check_keeper = || {
        validate_target(roots, keeper).map_err(|reason| {
            format!(
                "Cannot verify the kept file {}: {reason}",
                keeper.path.display()
            )
        })
    };
    check_keeper()?;
    validate_target(roots, copy)?;
    if !files_equal(&keeper.path, &copy.path, &AtomicBool::new(false))
        .map_err(|error| format!("Could not compare the two files again: {error}"))?
    {
        return Err("The files no longer match. Scan again before moving copies.".to_string());
    }
    // Comparing a large pair can take time. Recheck both paths afterwards.
    check_keeper()?;
    validate_target(roots, copy)
}

fn validate_target(canonical_roots: &[PathBuf], target: &DuplicateFile) -> Result<(), String> {
    if canonical_roots.is_empty()
        || !canonical_roots
            .iter()
            .any(|root| target.path.starts_with(root))
    {
        return Err("The file is outside the folders that were scanned".to_string());
    }
    if canonical_roots.iter().any(|root| root == &target.path) {
        return Err("A scanned folder cannot be moved to Trash".to_string());
    }

    let canonical_target = fs::canonicalize(&target.path)
        .map_err(|error| format!("Could not re-check the selected file: {error}"))?;
    if canonical_target != target.path
        || !canonical_roots
            .iter()
            .any(|root| canonical_target.starts_with(root))
    {
        return Err("The selected path changed after the scan; scan again first".to_string());
    }

    let metadata = fs::symlink_metadata(&target.path)
        .map_err(|error| format!("Could not re-check the selected file: {error}"))?;
    if metadata.file_type().is_symlink() {
        return Err("Symbolic links cannot be moved by the duplicate finder".to_string());
    }
    if !metadata.is_file() {
        return Err("Only regular files can be moved by the duplicate finder".to_string());
    }
    if metadata.uid() != unsafe { libc::getuid() } {
        return Err("The selected file is not owned by the current user".to_string());
    }
    if metadata.dev() != target.device || metadata.ino() != target.inode {
        return Err("The selected file changed after the scan; scan again first".to_string());
    }
    if metadata.len() != target.size || metadata.modified().ok() != target.modified {
        return Err("The selected file changed after the scan; scan again first".to_string());
    }
    Ok(())
}

fn partition_by_content(
    files: Vec<DuplicateFile>,
    cancelled: &AtomicBool,
    skipped: &mut Vec<String>,
    mut comparing: impl FnMut(&Path),
) -> Result<Vec<Vec<DuplicateFile>>, DuplicateScanError> {
    let mut classes: Vec<Vec<DuplicateFile>> = Vec::new();

    for file in files {
        if cancelled.load(Ordering::Relaxed) {
            return Err(DuplicateScanError::Cancelled);
        }
        comparing(&file.path);
        let mut matched = false;
        for class in &mut classes {
            match files_equal(&class[0].path, &file.path, cancelled) {
                Ok(true) => {
                    class.push(file.clone());
                    matched = true;
                    break;
                }
                Ok(false) => continue,
                Err(_) if cancelled.load(Ordering::Relaxed) => {
                    return Err(DuplicateScanError::Cancelled);
                }
                Err(error) => {
                    push_skipped(skipped, format!("{}: {error}", file.path.display()));
                    matched = true;
                    break;
                }
            }
        }
        if !matched {
            classes.push(vec![file]);
        }
    }

    Ok(classes)
}

fn order_group(files: &mut [DuplicateFile], roots: &[PathBuf]) {
    files.sort_by(|left, right| {
        root_index(&left.path, roots)
            .cmp(&root_index(&right.path, roots))
            .then_with(|| {
                left.path
                    .components()
                    .count()
                    .cmp(&right.path.components().count())
            })
            .then_with(|| {
                left.modified
                    .unwrap_or(SystemTime::UNIX_EPOCH)
                    .cmp(&right.modified.unwrap_or(SystemTime::UNIX_EPOCH))
            })
            .then_with(|| left.path.cmp(&right.path))
    });
}

fn root_index(path: &Path, roots: &[PathBuf]) -> usize {
    roots
        .iter()
        .position(|root| path.starts_with(root))
        .unwrap_or(usize::MAX)
}

fn sample_signature(path: &Path, cancelled: &AtomicBool) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    let mut buffer = vec![0u8; SAMPLE_BYTES];
    let mut hasher = DefaultHasher::new();

    let read = fill_buffer(&mut file, &mut buffer, cancelled)?;
    hasher.write(&buffer[..read]);

    if length > SAMPLE_BYTES as u64 {
        file.seek(SeekFrom::End(-(SAMPLE_BYTES as i64)))?;
        let read = fill_buffer(&mut file, &mut buffer, cancelled)?;
        hasher.write(&buffer[..read]);
    }

    Ok(hasher.finish())
}

fn full_signature(path: &Path, cancelled: &AtomicBool) -> io::Result<u64> {
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    let mut hasher = DefaultHasher::new();

    loop {
        let read = fill_buffer(&mut file, &mut buffer, cancelled)?;
        if read == 0 {
            break;
        }
        hasher.write(&buffer[..read]);
    }

    Ok(hasher.finish())
}

fn files_equal(first: &Path, second: &Path, cancelled: &AtomicBool) -> io::Result<bool> {
    let mut first = File::open(first)?;
    let mut second = File::open(second)?;
    if first.metadata()?.len() != second.metadata()?.len() {
        return Ok(false);
    }

    let mut first_buffer = vec![0u8; HASH_BUFFER_BYTES];
    let mut second_buffer = vec![0u8; HASH_BUFFER_BYTES];

    loop {
        let first_read = fill_buffer(&mut first, &mut first_buffer, cancelled)?;
        let second_read = fill_buffer(&mut second, &mut second_buffer, cancelled)?;
        if first_read != second_read || first_buffer[..first_read] != second_buffer[..second_read] {
            return Ok(false);
        }
        if first_read == 0 {
            return Ok(true);
        }
    }
}

fn fill_buffer(file: &mut File, buffer: &mut [u8], cancelled: &AtomicBool) -> io::Result<usize> {
    let mut total = 0;
    while total < buffer.len() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        match file.read(&mut buffer[total..])? {
            0 => break,
            read => total += read,
        }
    }
    Ok(total)
}

fn push_skipped(skipped: &mut Vec<String>, message: String) {
    if skipped.len() < MAX_SKIPPED_ENTRIES {
        skipped.push(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn scan(root: &Path, minimum_size: u64) -> DuplicateScanResult {
        find_duplicates(
            &[root.to_path_buf()],
            DuplicateScanOptions {
                minimum_size,
                stay_on_filesystem: true,
            },
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .unwrap()
    }

    #[test]
    fn finds_identical_files_and_keeps_one_copy_per_group() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(directory.path().join("a.txt"), b"identical content").unwrap();
        fs::write(directory.path().join("b.txt"), b"identical content").unwrap();
        fs::write(nested.join("c.txt"), b"identical content").unwrap();
        fs::write(directory.path().join("unique.txt"), b"different content").unwrap();

        let result = scan(directory.path(), 0);

        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0].files.len(), 3);
        assert_eq!(
            result.groups[0].wasted_bytes,
            2 * b"identical content".len() as u64
        );
        assert_eq!(
            result.groups[0].files[0].path,
            directory.path().join("a.txt")
        );
        assert_eq!(result.duplicate_file_count(), 2);
        assert_eq!(result.files_scanned, 4);
    }

    #[test]
    fn ignores_same_size_files_with_different_content() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("first.bin"), b"aaaa").unwrap();
        fs::write(directory.path().join("second.bin"), b"bbbb").unwrap();

        let result = scan(directory.path(), 0);

        assert!(result.groups.is_empty());
        assert_eq!(result.files_scanned, 2);
    }

    #[test]
    fn ignores_empty_files_and_respects_the_minimum_size() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("empty-a"), b"").unwrap();
        fs::write(directory.path().join("empty-b"), b"").unwrap();
        fs::write(directory.path().join("small-a"), b"12345678").unwrap();
        fs::write(directory.path().join("small-b"), b"12345678").unwrap();

        let all = scan(directory.path(), 0);
        assert_eq!(all.groups.len(), 1);
        assert_eq!(all.groups[0].files.len(), 2);
        assert_eq!(all.files_scanned, 4);

        let filtered = scan(directory.path(), 64);
        assert!(filtered.groups.is_empty());
        assert_eq!(filtered.files_scanned, 4);
    }

    #[test]
    fn ignores_symlinks_and_duplicate_hard_links() {
        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("original.bin");
        let hard_link = directory.path().join("hard-link.bin");
        let symlink = directory.path().join("symlink.bin");
        fs::write(&original, b"data").unwrap();
        fs::hard_link(&original, &hard_link).unwrap();
        std::os::unix::fs::symlink(&original, &symlink).unwrap();

        let result = scan(directory.path(), 0);

        assert!(result.groups.is_empty());
        assert_eq!(result.files_scanned, 1);
    }

    #[test]
    fn progress_includes_verification_and_never_restarts() {
        let directory = tempfile::tempdir().unwrap();
        for i in 0..66 {
            fs::write(directory.path().join(i.to_string()), b"same").unwrap();
        }
        fs::write(directory.path().join("different"), b"diff").unwrap();
        let mut steps = Vec::new();
        find_duplicates(
            &[directory.path().to_path_buf()],
            DuplicateScanOptions {
                minimum_size: 0,
                ..Default::default()
            },
            Arc::new(AtomicBool::new(false)),
            |p| {
                if p.total > 0 {
                    steps.push((p.stage, p.processed, p.total))
                }
            },
        )
        .unwrap();
        let (_, done, total) = steps.pop().unwrap();
        assert_eq!(done, total);
        assert!(steps.iter().any(|s| s.0 == DuplicateScanStage::Comparing));
        assert!(steps.iter().all(|&(_, n, t)| n < total && t == total));
        assert!(steps.windows(2).all(|pair| pair[0].1 <= pair[1].1));
    }

    #[test]
    fn cancellation_stops_the_scan() {
        let directory = tempfile::tempdir().unwrap();
        fs::write(directory.path().join("a.bin"), b"data").unwrap();
        fs::write(directory.path().join("b.bin"), b"data").unwrap();

        let error = find_duplicates(
            &[directory.path().to_path_buf()],
            DuplicateScanOptions::default(),
            Arc::new(AtomicBool::new(true)),
            |_| {},
        )
        .unwrap_err();

        assert!(matches!(error, DuplicateScanError::Cancelled));
    }

    #[test]
    fn nested_roots_are_scanned_only_once() {
        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        fs::create_dir(&nested).unwrap();
        fs::write(nested.join("a.bin"), b"data").unwrap();
        fs::write(nested.join("b.bin"), b"data").unwrap();

        let result = find_duplicates(
            &[directory.path().to_path_buf(), nested.clone()],
            DuplicateScanOptions {
                minimum_size: 0,
                stay_on_filesystem: true,
            },
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .unwrap();

        assert_eq!(result.roots.len(), 1);
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.files_scanned, 2);
    }

    #[test]
    fn scan_prunes_trash_and_reports_missing_roots() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::write(root.join("live"), b"keep").unwrap();
        for folder in [
            ".local/share/Trash/files",
            ".Trash-1000/files",
            ".Trash/1000/files",
        ] {
            let trash = root.join(folder);
            fs::create_dir_all(&trash).unwrap();
            fs::write(trash.join("old"), b"keep").unwrap();
        }
        let result = find_duplicates(
            &[
                root.to_path_buf(),
                root.join("offline"),
                root.join(".Trash-1000/files"),
            ],
            DuplicateScanOptions {
                minimum_size: 0,
                ..Default::default()
            },
            Arc::new(AtomicBool::new(false)),
            |_| {},
        )
        .unwrap();
        assert!(result.groups.is_empty());
        assert_eq!(result.files_scanned, 1);
        assert!(result
            .skipped
            .iter()
            .any(|message| message.contains("offline")));
        assert!(result
            .skipped
            .iter()
            .any(|message| message.contains(".Trash-1000")));
    }

    #[test]
    fn trash_requires_a_distinct_live_identical_keeper() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["a", "b"] {
            fs::write(dir.path().join(name), b"same").unwrap();
        }
        let result = scan(dir.path(), 0);
        let mut targets = result.trash_targets(|_| true);
        assert_eq!(targets.len(), 1);
        let target = &mut targets[0];
        assert!(validate_pair(&result.roots, target).is_ok());
        fs::write(&target.copy.path, b"edit").unwrap();
        // Simulate an edit with the same timestamp as the scan.
        fs::File::open(&target.copy.path)
            .unwrap()
            .set_modified(target.copy.modified.unwrap())
            .unwrap();
        assert!(validate_pair(&result.roots, target).is_err());
        fs::write(&target.copy.path, b"same").unwrap();
        target.copy.modified = fs::metadata(&target.copy.path).unwrap().modified().ok();
        fs::remove_file(&target.keeper.path).unwrap();
        assert!(validate_pair(&result.roots, target).is_err());
        assert!(target.copy.path.exists());
    }

    #[test]
    fn trash_validation_rejects_paths_outside_the_scanned_roots() {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let file = root.join("copy.bin");
        fs::write(&file, b"data").unwrap();
        let metadata = fs::metadata(&file).unwrap();
        let target = DuplicateFile {
            path: file,
            modified: metadata.modified().ok(),
            size: metadata.len(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };

        assert!(validate_target(&[root], &target).is_ok());

        let outside = tempfile::tempdir().unwrap();
        assert!(validate_target(&[fs::canonicalize(outside.path()).unwrap()], &target).is_err());
    }

    #[test]
    fn trash_validation_rejects_changed_files() {
        let directory = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let file = root.join("copy.bin");
        let mut handle = fs::File::create(&file).unwrap();
        handle.write_all(b"original").unwrap();
        drop(handle);
        let metadata = fs::metadata(&file).unwrap();
        let target = DuplicateFile {
            path: file.clone(),
            modified: metadata.modified().ok(),
            size: metadata.len(),
            device: metadata.dev(),
            inode: metadata.ino(),
        };

        fs::write(&file, b"replacement").unwrap();

        assert!(validate_target(&[root], &target).is_err());
    }
}
