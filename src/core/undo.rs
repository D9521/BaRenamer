//! Persistent JSONL Undo Journal with 30-day / 50-batch retention,
//! pre-rollback safety checks, and cycle-safe partial or full restoration.

use crate::core::config::{StorageLayout, UNDO_DIR_NAME};
use crate::core::error::CoreError;
use crate::core::executor::{
    BatchOperation, ExecutionReport, execute_plan, normalized_path_key, plan_execution,
};
use crate::core::model::BatchMode;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_BATCHES: usize = 50;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
const JOURNAL_VERSION: u32 = 1;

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
        if !self.root_dir.exists() {
            return Ok(Vec::new());
        }
        let mut headers = Vec::new();
        for entry in fs::read_dir(&self.root_dir).map_err(|e| CoreError::io(&self.root_dir, e))? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
                continue;
            }
            if let Some(header) = read_journal_header(&path) {
                headers.push(header);
            }
        }
        headers.sort_by(|a, b| {
            b.timestamp_unix
                .cmp(&a.timestamp_unix)
                .then_with(|| b.batch_id.cmp(&a.batch_id))
        });
        Ok(headers)
    }

    /// Loads a full batch journal by `batch_id`.
    ///
    /// # Errors
    /// Returns `CoreError::InvalidUndoBatch` if `batch_id` is invalid or missing, or `CoreError::Io`/`Json` on read failure.
    pub fn load_batch(&self, batch_id: &str) -> Result<UndoBatch, CoreError> {
        if !is_valid_batch_id(batch_id) {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }
        let file_path = self.root_dir.join(format!("{batch_id}.jsonl"));
        if !file_path.exists() {
            return Err(CoreError::InvalidUndoBatch(batch_id.to_string()));
        }
        let file = File::open(&file_path).map_err(|e| CoreError::io(&file_path, e))?;
        let mut lines = BufReader::new(file).lines();

        let first = lines
            .next()
            .ok_or_else(|| CoreError::InvalidUndoBatch(batch_id.to_string()))?
            .map_err(|e| CoreError::io(&file_path, e))?;
        let header: UndoBatchHeader = serde_json::from_str(&first)?;

        let mut operations = Vec::with_capacity(header.item_count);
        for line in lines {
            let line = line.map_err(|e| CoreError::io(&file_path, e))?;
            if line.trim().is_empty() {
                continue;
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

        // Paths that will be vacated during this rollback (their current location is `op.dst`).
        let mut vacating_current: HashSet<(String, String)> = HashSet::new();
        if batch.header.mode != BatchMode::Copy {
            for &idx in &unique_indices {
                if let Some(op) = batch.operations.get(idx)
                    && op.dst.exists()
                {
                    vacating_current.insert(normalized_path_key(&op.dst));
                }
            }
        }

        let mut checks = Vec::with_capacity(unique_indices.len());
        for idx in unique_indices {
            let Some(op) = batch.operations.get(idx) else {
                continue;
            };
            let status = if !op.dst.exists() {
                UndoItemCheck::MissingCurrentFile
            } else if batch.header.mode == BatchMode::Copy || op.src == op.dst {
                UndoItemCheck::Ready
            } else if op.src.exists() && !vacating_current.contains(&normalized_path_key(&op.src)) {
                UndoItemCheck::TargetAlreadyExists
            } else {
                UndoItemCheck::Ready
            };
            checks.push((idx, status));
        }
        checks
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
                UndoItemCheck::Ready => {
                    // Reverse direction: current `dst` -> original `src` (+ restore original timestamps).
                    rollback_ops.push(BatchOperation {
                        src: orig.dst.clone(),
                        dst: orig.src.clone(),
                        is_dir: orig.is_dir,
                        old_modified_secs: orig.new_modified_secs,
                        new_modified_secs: orig.old_modified_secs,
                        old_created_secs: orig.new_created_secs,
                        new_created_secs: orig.old_created_secs,
                    });
                }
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
        let mut headers = self.list_batches()?;
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_secs()).ok())
            .unwrap_or(0);
        let retention_secs =
            i64::try_from(self.retention_days.saturating_mul(86_400)).unwrap_or(i64::MAX);
        let cutoff = now_secs.saturating_sub(retention_secs);

        for (idx, header) in headers.drain(..).enumerate() {
            if idx >= self.max_batches || header.timestamp_unix < cutoff {
                let path = self.root_dir.join(format!("{}.jsonl", header.batch_id));
                remove_file_best_effort(&path);
            }
        }
        Ok(())
    }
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
    let mut first_line = String::new();
    reader.read_line(&mut first_line).ok()?;
    serde_json::from_str::<UndoBatchHeader>(&first_line).ok()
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

fn remove_file_best_effort(path: &Path) {
    // Cleanup helper for already-completed or pruned journals; failure is non-fatal.
    drop(fs::remove_file(path));
}
