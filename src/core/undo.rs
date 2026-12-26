//! Persistent JSONL Undo Journal with 30-day / 50-batch retention,
//! pre-rollback safety checks, and cycle-safe partial or full restoration.

use crate::core::config::{StorageLayout, UNDO_DIR_NAME};
use crate::core::error::CoreError;
use crate::core::executor::{
    BatchOperation, ExecutionReport, execute_plan, normalized_path_key, plan_execution,
};
use crate::core::model::BatchMode;
use crate::core::util::remove_file_best_effort;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_BATCHES: usize = 50;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_HEADER_BYTES: usize = 16 * 1024;
const MAX_JOURNAL_LINE_BYTES: usize = 64 * 1024;
const MAX_JOURNAL_FILE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_PREALLOC_OPS: usize = 65_536;
const MAX_JOURNAL_OPS: usize = 500_000;

static BATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Metadata header written as line 1 of every `.jsonl` batch undo journal.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoBatchHeader {
    pub version: u32,
    pub batch_id: String,
    pub timestamp_unix: i64,
    pub mode: BatchMode,
    pub item_count: usize,
}

/// Full loaded batch record (header + operations).
#[derive(Debug, Clone)]
pub struct UndoBatch {
    pub header: UndoBatchHeader,
    pub operations: Vec<BatchOperation>,
    pub file_path: PathBuf,
}

/// Pre-flight check result for one item before undo execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UndoItemCheck {
    Ready,
    MissingCurrentFile,
    TargetAlreadyExists,
}

/// Manages undo journal files inside a dedicated directory.
#[derive(Debug, Clone)]
pub struct UndoStore {
    root_dir: PathBuf,
    max_batches: usize,
    retention_days: u64,
}

impl UndoStore {
    /// Creates an `UndoStore` rooted at the default OS app data directory
    /// (`%LOCALAPPDATA%\BaRenamer\undo` on Windows).
    #[must_use]
    pub fn default_location() -> Self {
        Self::with_dir(StorageLayout::standard_data_dir_default().join(UNDO_DIR_NAME))
    }

    /// Creates an `UndoStore` using a custom directory (ideal for tests).
    #[must_use]
    pub fn with_dir(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            max_batches: DEFAULT_MAX_BATCHES,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }

    #[must_use]
    pub fn with_limits(mut self, max_batches: usize, retention_days: u64) -> Self {
        self.max_batches = max_batches;
        self.retention_days = retention_days;
        self
    }

    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Persists a completed batch to a compact JSONL file and prunes expired batches.
    ///
    /// # Errors
    /// Returns `CoreError` if creating, serializing, or writing the journal file fails.
    pub fn record_batch(
        &self,
        mode: BatchMode,
        succeeded_ops: &[BatchOperation],
    ) -> Result<Option<UndoBatchHeader>, CoreError> {
        if succeeded_ops.is_empty() {
            return Ok(None);
        }
        fs::create_dir_all(&self.root_dir).map_err(|e| CoreError::io(&self.root_dir, e))?;

        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let timestamp_unix = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
        let nanos = now.subsec_nanos();
        let (batch_id, file_path, file) = self.create_unique_journal_file(timestamp_unix, nanos)?;

        let header = UndoBatchHeader {
            version: JOURNAL_VERSION,
            batch_id,
            timestamp_unix,
            mode,
            item_count: succeeded_ops.len(),
        };

        let mut writer = BufWriter::new(file);
        serde_json::to_writer(&mut writer, &header)?;
        writer
            .write_all(b"\n")
            .map_err(|e| CoreError::io(&file_path, e))?;
        for op in succeeded_ops {
            serde_json::to_writer(&mut writer, op)?;
            writer
                .write_all(b"\n")
                .map_err(|e| CoreError::io(&file_path, e))?;
        }
        writer.flush().map_err(|e| CoreError::io(&file_path, e))?;

        self.prune_old_batches()?;
        Ok(Some(header))
    }

    fn create_unique_journal_file(
        &self,
        timestamp_unix: i64,
        nanos: u32,
    ) -> Result<(String, PathBuf, File), CoreError> {
        loop {
            let seq = BATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let batch_id = format!("{timestamp_unix}_{nanos:09}_{seq:04}");
            let file_path = self.root_dir.join(format!("{batch_id}.jsonl"));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&file_path)
            {
                Ok(file) => return Ok((batch_id, file_path, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(CoreError::io(&file_path, e)),
            }
        }
    }

    /// Lists all recorded batches sorted newest-first (reads only line 1 header per file).
    ///
    /// # Errors
    /// Returns `CoreError::Io` if reading `root_dir` fails.
    pub fn list_batches(&self) -> Result<Vec<UndoBatchHeader>, CoreError> {
        Ok(self
            .list_batch_entries()?
            .into_iter()
            .map(|(header, _)| header)
            .collect())
    }

    fn list_batch_entries(&self) -> Result<Vec<(UndoBatchHeader, PathBuf)>, CoreError> {
        if !self.root_dir.exists() {
            return Ok(Vec::new());
        }
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.root_dir).map_err(|e| CoreError::io(&self.root_dir, e))? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(header) = read_journal_header(&path) {
                entries.push((header, path));
            }
        }
        entries.sort_by(|(a, _), (b, _)| {
            b.timestamp_unix
                .cmp(&a.timestamp_unix)
                .then_with(|| b.batch_id.cmp(&a.batch_id))
        });
        Ok(entries)
    }

    /// Loads a full batch journal by `batch_id`.
    ///
    /// # Errors
    /// Returns `CoreError::InvalidUndoBatch` if `batch_id` is invalid, missing, oversized, or malformed,
    /// or `CoreError::Io`/`Json` on read/parse failure.
    pub fn load_batch(&self, batch_id: &str) -> Result<UndoBatch, CoreError> {
        if !is_valid_batch_id(batch_id) {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }
        let file_path = self.root_dir.join(format!("{batch_id}.jsonl"));
        if !file_path.exists() {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }
        let file = File::open(&file_path).map_err(|e| CoreError::io(&file_path, e))?;
        if let Ok(meta) = file.metadata()
            && meta.len() > MAX_JOURNAL_FILE_BYTES
        {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }

        let mut reader = BufReader::new(file.take(MAX_JOURNAL_FILE_BYTES.saturating_add(1)));
        let Some(first) = read_bounded_line(&mut reader, MAX_JOURNAL_HEADER_BYTES)
            .map_err(|e| CoreError::io(&file_path, e))?
        else {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        };
        let header: UndoBatchHeader = serde_json::from_str(&first)?;
        if !is_valid_batch_id(&header.batch_id) {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }

        let mut operations = Vec::with_capacity(header.item_count.min(MAX_PREALLOC_OPS));
        while let Some(line) = read_bounded_line(&mut reader, MAX_JOURNAL_LINE_BYTES)
            .map_err(|e| CoreError::io(&file_path, e))?
        {
            if line.trim().is_empty() {
                continue;
            }
            if operations.len() >= MAX_JOURNAL_OPS {
                return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
            }
            let op: BatchOperation = serde_json::from_str(&line)?;
            operations.push(op);
        }

        Ok(UndoBatch {
            header,
            operations,
            file_path,
        })
    }

    /// Pre-checks selected operations in `batch` before performing rollback.
    #[must_use]
    pub fn check_undo(
        &self,
        batch: &UndoBatch,
        selected_indices: &[usize],
    ) -> Vec<(usize, UndoItemCheck)> {
        let unique_indices = dedup_valid_indices(selected_indices, batch.operations.len());
        if batch.header.mode == BatchMode::Copy {
            return check_copy_undo(batch, &unique_indices);
        }

        let mut vacating = collect_undo_vacating_state(batch, &unique_indices);

        let mut statuses = Vec::with_capacity(unique_indices.len());
        let mut stalled_queue = VecDeque::new();
        for (pos, &idx) in unique_indices.iter().enumerate() {
            let Some(op) = batch.operations.get(idx) else {
                statuses.push(UndoItemCheck::MissingCurrentFile);
                continue;
            };
            let dst_exists = vacating.dst_exists_flags.get(pos).copied().unwrap_or(false);
            let status = initial_undo_status(op, dst_exists, &vacating.vacating_counts);
            if status == UndoItemCheck::TargetAlreadyExists {
                stalled_queue.push_back(pos);
            }
            statuses.push(status);
        }

        propagate_stalled_undo(
            batch,
            &unique_indices,
            &mut statuses,
            &mut vacating.vacating_counts,
            &vacating.src_waiters,
            &mut stalled_queue,
        );

        unique_indices.into_iter().zip(statuses).collect()
    }

    /// Safely rolls back selected items (or all items if `selected_indices` covers all)
    /// using the cycle-safe two-phase execution planner.
    ///
    /// # Errors
    /// Currently infallible after check; returns `Result` for API consistency with `UndoStore`.
    pub fn execute_undo<F>(
        &self,
        batch: &UndoBatch,
        selected_indices: &[usize],
        mut on_progress: F,
    ) -> Result<ExecutionReport, CoreError>
    where
        F: FnMut(usize, usize),
    {
        let checks = self.check_undo(batch, selected_indices);
        let unique_selected_count = checks.len();
        let (mut report, rollback_ops, copy_delete_ops) = partition_undo_checks(batch, checks);

        if batch.header.mode == BatchMode::Copy {
            execute_copy_deletions(copy_delete_ops, &mut report, &mut on_progress);
        } else if !rollback_ops.is_empty() {
            let plan = plan_execution(batch.header.mode, rollback_ops);
            let exec_report = execute_plan(&plan, on_progress);
            report.used_two_phase = exec_report.used_two_phase;
            report.succeeded.extend(exec_report.succeeded);
            report.failed.extend(exec_report.failed);
        }

        // Only remove the journal when every distinct operation in the batch rolled back cleanly.
        if unique_selected_count == batch.operations.len() && report.failed.is_empty() {
            remove_file_best_effort(&batch.file_path);
        }

        Ok(report)
    }

    /// Removes every persisted undo journal file from `root_dir`.
    ///
    /// # Errors
    /// Returns `CoreError::Io` if reading `root_dir` fails.
    pub fn clear_all(&self) -> Result<(), CoreError> {
        if !self.root_dir.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&self.root_dir).map_err(|e| CoreError::io(&self.root_dir, e))? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                remove_file_best_effort(&path);
            }
        }
        Ok(())
    }

    fn prune_old_batches(&self) -> Result<(), CoreError> {
        let mut entries = self.list_batch_entries()?;
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0);
        let retention_secs =
            i64::try_from(self.retention_days.saturating_mul(86_400)).unwrap_or(i64::MAX);
        let cutoff = now_secs.saturating_sub(retention_secs);

        for (idx, (header, file_path)) in entries.drain(..).enumerate() {
            if idx >= self.max_batches || header.timestamp_unix < cutoff {
                // Delete the actual scanned file path inside `root_dir`, never joining untrusted JSON fields.
                remove_file_best_effort(&file_path);
            }
        }
        Ok(())
    }
}

fn partition_undo_checks(
    batch: &UndoBatch,
    checks: Vec<(usize, UndoItemCheck)>,
) -> (ExecutionReport, Vec<BatchOperation>, Vec<BatchOperation>) {
    let mut report = ExecutionReport::default();
    let mut rollback_ops = Vec::new();
    let mut copy_delete_ops = Vec::new();

    for (idx, check) in checks {
        let Some(orig) = batch.operations.get(idx) else {
            continue;
        };
        match check {
            UndoItemCheck::Ready if batch.header.mode == BatchMode::Copy => {
                copy_delete_ops.push(orig.clone());
            }
            UndoItemCheck::Ready => rollback_ops.push(reverse_operation(orig)),
            UndoItemCheck::MissingCurrentFile => {
                report
                    .failed
                    .push((orig.clone(), "檔案已不存在，無法還原".to_string()));
            }
            UndoItemCheck::TargetAlreadyExists => {
                report.failed.push((
                    orig.clone(),
                    "原始位置已被其他檔案佔用，為避免覆寫已跳過".to_string(),
                ));
            }
        }
    }
    (report, rollback_ops, copy_delete_ops)
}

fn reverse_operation(orig: &BatchOperation) -> BatchOperation {
    BatchOperation {
        src: orig.dst.clone(),
        dst: orig.src.clone(),
        is_dir: orig.is_dir,
        old_modified_secs: orig.new_modified_secs,
        new_modified_secs: orig.old_modified_secs,
        old_created_secs: orig.new_created_secs,
        new_created_secs: orig.old_created_secs,
    }
}

fn check_copy_undo(batch: &UndoBatch, unique_indices: &[usize]) -> Vec<(usize, UndoItemCheck)> {
    unique_indices
        .iter()
        .filter_map(|&idx| {
            let op = batch.operations.get(idx)?;
            let status = if op.dst.exists() {
                UndoItemCheck::Ready
            } else {
                UndoItemCheck::MissingCurrentFile
            };
            Some((idx, status))
        })
        .collect()
}

type PathKey = (String, String);

struct UndoVacatingState {
    vacating_counts: HashMap<PathKey, usize>,
    src_waiters: HashMap<PathKey, Vec<usize>>,
    dst_exists_flags: Vec<bool>,
}

fn collect_undo_vacating_state(batch: &UndoBatch, unique_indices: &[usize]) -> UndoVacatingState {
    let mut vacating_counts: HashMap<PathKey, usize> = HashMap::new();
    let mut src_waiters: HashMap<PathKey, Vec<usize>> = HashMap::new();
    let mut dst_exists_flags = Vec::with_capacity(unique_indices.len());

    for (pos, &idx) in unique_indices.iter().enumerate() {
        let Some(op) = batch.operations.get(idx) else {
            dst_exists_flags.push(false);
            continue;
        };
        let dst_exists = op.dst.exists();
        dst_exists_flags.push(dst_exists);
        if !dst_exists {
            continue;
        }
        let dst_key = normalized_path_key(&op.dst);
        let src_key = normalized_path_key(&op.src);
        *vacating_counts.entry(dst_key.clone()).or_insert(0) += 1;
        if src_key != dst_key {
            src_waiters.entry(src_key).or_default().push(pos);
        }
    }

    UndoVacatingState {
        vacating_counts,
        src_waiters,
        dst_exists_flags,
    }
}

fn initial_undo_status(
    op: &BatchOperation,
    dst_exists: bool,
    vacating_counts: &HashMap<PathKey, usize>,
) -> UndoItemCheck {
    if !dst_exists {
        return UndoItemCheck::MissingCurrentFile;
    }
    let src_key = normalized_path_key(&op.src);
    let dst_key = normalized_path_key(&op.dst);
    if op.src == op.dst || src_key == dst_key {
        return UndoItemCheck::Ready;
    }
    if op.src.exists() && !vacating_counts.contains_key(&src_key) {
        UndoItemCheck::TargetAlreadyExists
    } else {
        UndoItemCheck::Ready
    }
}

fn propagate_stalled_undo(
    batch: &UndoBatch,
    unique_indices: &[usize],
    statuses: &mut [UndoItemCheck],
    vacating_counts: &mut HashMap<PathKey, usize>,
    src_waiters: &HashMap<PathKey, Vec<usize>>,
    stalled_queue: &mut VecDeque<usize>,
) {
    while let Some(stalled_pos) = stalled_queue.pop_front() {
        let Some(op) = unique_indices
            .get(stalled_pos)
            .and_then(|&idx| batch.operations.get(idx))
        else {
            continue;
        };
        let dst_key = normalized_path_key(&op.dst);
        if !revoke_vacating_key(vacating_counts, &dst_key) {
            continue;
        }
        let Some(waiters) = src_waiters.get(&dst_key) else {
            continue;
        };
        for &waiter_pos in waiters {
            let Some(waiter_status) = statuses.get_mut(waiter_pos) else {
                continue;
            };
            if *waiter_status != UndoItemCheck::Ready {
                continue;
            }
            *waiter_status = UndoItemCheck::TargetAlreadyExists;
            stalled_queue.push_back(waiter_pos);
        }
    }
}

fn revoke_vacating_key(vacating_counts: &mut HashMap<PathKey, usize>, key: &PathKey) -> bool {
    let Some(count) = vacating_counts.get_mut(key) else {
        return false;
    };
    *count = count.saturating_sub(1);
    if *count == 0 {
        vacating_counts.remove(key);
        return true;
    }
    false
}

fn execute_copy_deletions<F>(
    ops: Vec<BatchOperation>,
    report: &mut ExecutionReport,
    on_progress: &mut F,
) where
    F: FnMut(usize, usize),
{
    let total = ops.len();
    for (i, op) in ops.into_iter().enumerate() {
        let res = if op.is_dir {
            fs::remove_dir_all(&op.dst)
        } else {
            fs::remove_file(&op.dst)
        };
        match res {
            Ok(()) => report.succeeded.push(op),
            Err(e) => report.failed.push((op, e.to_string())),
        }
        on_progress(i + 1, total);
    }
}

fn read_journal_header(path: &Path) -> Option<UndoBatchHeader> {
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let first_line = read_bounded_line(&mut reader, MAX_JOURNAL_HEADER_BYTES).ok()??;
    let header = serde_json::from_str::<UndoBatchHeader>(&first_line).ok()?;
    is_valid_batch_id(&header.batch_id).then_some(header)
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max_bytes: usize,
) -> std::io::Result<Option<String>> {
    let mut buf = Vec::new();
    let limit = u64::try_from(max_bytes.saturating_add(1)).unwrap_or(u64::MAX);
    let read = reader.take(limit).read_until(b'\n', &mut buf)?;
    if read == 0 {
        return Ok(None);
    }
    if buf.len() > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "撤銷日誌單行內容超過安全大小上限",
        ));
    }
    if buf.ends_with(b"\n") {
        buf.pop();
        if buf.ends_with(b"\r") {
            buf.pop();
        }
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn is_valid_batch_id(batch_id: &str) -> bool {
    !batch_id.is_empty()
        && batch_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn dedup_valid_indices(selected_indices: &[usize], len: usize) -> Vec<usize> {
    let mut seen = HashSet::with_capacity(selected_indices.len());
    selected_indices
        .iter()
        .copied()
        .filter(|&idx| idx < len && seen.insert(idx))
        .collect()
}
