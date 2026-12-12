//! Persistent JSONL Undo Journal with 30-day / 50-batch retention,
//! pre-rollback safety checks, and cycle-safe partial or full restoration.

use crate::core::collision::{normalize_dir_key, normalize_name_key};
use crate::core::error::CoreError;
use crate::core::executor::{BatchOperation, ExecutionReport, execute_plan, plan_execution};
use crate::core::model::BatchMode;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_BATCHES: usize = 50;
pub const DEFAULT_RETENTION_DAYS: u64 = 30;
const JOURNAL_VERSION: u32 = 1;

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
    pub fn default_location() -> Self {
        let root_dir = ProjectDirs::from("com", "BaRenamer", "BaRenamer")
            .map(|p| p.data_local_dir().join("undo"))
            .unwrap_or_else(|| PathBuf::from(".barenamer_undo"));
        Self::with_dir(root_dir)
    }

    /// Creates an `UndoStore` using a custom directory (ideal for tests).
    pub fn with_dir(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
            max_batches: DEFAULT_MAX_BATCHES,
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }

    pub fn with_limits(mut self, max_batches: usize, retention_days: u64) -> Self {
        self.max_batches = max_batches;
        self.retention_days = retention_days;
        self
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Persists a completed batch to a compact JSONL file and prunes expired batches.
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
        let timestamp_unix = now.as_secs() as i64;
        let nanos = now.subsec_nanos();
        let batch_id = format!("{timestamp_unix}_{nanos:09}");
        let file_path = self.root_dir.join(format!("{batch_id}.jsonl"));

        let header = UndoBatchHeader {
            version: JOURNAL_VERSION,
            batch_id,
            timestamp_unix,
            mode,
            item_count: succeeded_ops.len(),
        };

        let file = File::create(&file_path).map_err(|e| CoreError::io(&file_path, e))?;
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

    /// Lists all recorded batches sorted newest-first (reads only line 1 header per file).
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
            if let Ok(file) = File::open(&path) {
                let mut reader = BufReader::new(file);
                let mut first_line = String::new();
                if reader.read_line(&mut first_line).is_ok()
                    && let Ok(header) = serde_json::from_str::<UndoBatchHeader>(&first_line)
                {
                    headers.push(header);
                }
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
    pub fn load_batch(&self, batch_id: &str) -> Result<UndoBatch, CoreError> {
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
    pub fn check_undo(
        &self,
        batch: &UndoBatch,
        selected_indices: &[usize],
    ) -> Vec<(usize, UndoItemCheck)> {
        let selected_set: HashSet<usize> = selected_indices.iter().copied().collect();

        // Paths that will be vacated during this rollback (their current location is `op.dst`).
        let mut vacating_current: HashSet<(String, String)> = HashSet::new();
        if batch.header.mode != BatchMode::Copy {
            for &idx in &selected_set {
                if let Some(op) = batch.operations.get(idx)
                    && op.dst.exists()
                {
                    vacating_current.insert(norm_path_tuple(&op.dst));
                }
            }
        }

        let mut checks = Vec::with_capacity(selected_indices.len());
        for &idx in selected_indices {
            let Some(op) = batch.operations.get(idx) else {
                continue;
            };
            if !op.dst.exists() {
                checks.push((idx, UndoItemCheck::MissingCurrentFile));
                continue;
            }
            if batch.header.mode == BatchMode::Copy {
                // Undo of Copy deletes the copied destination file.
                checks.push((idx, UndoItemCheck::Ready));
                continue;
            }
            let src_key = norm_path_tuple(&op.src);
            if op.src.exists() && !vacating_current.contains(&src_key) {
                checks.push((idx, UndoItemCheck::TargetAlreadyExists));
            } else {
                checks.push((idx, UndoItemCheck::Ready));
            }
        }
        checks
    }

    /// Safely rolls back selected items (or all items if `selected_indices` covers all)
    /// using the cycle-safe two-phase execution planner.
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

        let mut report = ExecutionReport::default();
        let mut rollback_ops = Vec::new();
        let mut copy_delete_ops = Vec::new();

        for (idx, check) in checks {
            let Some(orig) = batch.operations.get(idx) else {
                continue;
            };
            match check {
                UndoItemCheck::Ready => {
                    if batch.header.mode == BatchMode::Copy {
                        copy_delete_ops.push(orig.clone());
                    } else {
                        // Reverse direction: current `dst` -> original `src`.
                        rollback_ops.push(BatchOperation {
                            src: orig.dst.clone(),
                            dst: orig.src.clone(),
                            is_dir: orig.is_dir,
                        });
                    }
                }
                UndoItemCheck::MissingCurrentFile => {
                    report
                        .failed
                        .push((orig.clone(), "檔案已不存在，無法還原".to_string()));
                }
                UndoItemCheck::TargetAlreadyExists => {
                    report
                        .failed
                        .push((orig.clone(), "原始位置已被其他檔案佔用，為避免覆寫已跳過".to_string()));
                }
            }
        }

        if batch.header.mode == BatchMode::Copy {
            let total = copy_delete_ops.len();
            for (i, op) in copy_delete_ops.into_iter().enumerate() {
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
        } else if !rollback_ops.is_empty() {
            let plan = plan_execution(batch.header.mode, rollback_ops);
            let exec_report = execute_plan(&plan, on_progress);
            report.used_two_phase = exec_report.used_two_phase;
            report.succeeded.extend(exec_report.succeeded);
            report.failed.extend(exec_report.failed);
        }

        // If every item in the batch was selected and rolled back cleanly, remove the journal file.
        if selected_indices.len() == batch.operations.len() && report.failed.is_empty() {
            let _ = fs::remove_file(&batch.file_path);
        }

        Ok(report)
    }

    /// Removes every persisted undo journal file from `root_dir`.
    pub fn clear_all(&self) -> Result<(), CoreError> {
        if !self.root_dir.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&self.root_dir).map_err(|e| CoreError::io(&self.root_dir, e))? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }

    fn prune_old_batches(&self) -> Result<(), CoreError> {
        let mut headers = self.list_batches()?;
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let cutoff = now_secs.saturating_sub((self.retention_days * 86_400) as i64);

        for (idx, header) in headers.drain(..).enumerate() {
            if idx >= self.max_batches || header.timestamp_unix < cutoff {
                let path = self.root_dir.join(format!("{}.jsonl", header.batch_id));
                let _ = fs::remove_file(path);
            }
        }
        Ok(())
    }
}

fn norm_path_tuple(path: &Path) -> (String, String) {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    (normalize_dir_key(parent), normalize_name_key(&name))
}
