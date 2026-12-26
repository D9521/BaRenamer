//! Cycle-safe two-phase batch execution engine.
//!
//! Guarantees zero data loss across:
//! - Swap cycles: `a.txt -> b.txt`, `b.txt -> a.txt`
//! - Shift chains: `1.txt -> 2.txt`, `2.txt -> 3.txt`
//! - Case-only renames on case-insensitive filesystems (Windows/macOS): `photo.jpg -> PHOTO.jpg`
//! - Cross-volume moves (copy + verify + remove fallback)

mod fs_ops;
mod planner;

pub(crate) use crate::core::util::normalized_path_key;
pub use fs_ops::{execute_plan, execute_plan_cancellable};
pub use planner::plan_execution;

use crate::core::collision::effective_target_dir;
use crate::core::error::CoreError;
use crate::core::model::{BatchMode, DirPool, FileEntry, PreviewResult};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// One concrete filesystem operation in a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchOperation {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub is_dir: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_modified_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_modified_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_created_secs: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_created_secs: Option<i64>,
}

impl BatchOperation {
    /// Creates a path-only batch operation without timestamp modifications.
    #[must_use]
    pub fn new(src: PathBuf, dst: PathBuf, is_dir: bool) -> Self {
        Self {
            src,
            dst,
            is_dir,
            old_modified_secs: None,
            new_modified_secs: None,
            old_created_secs: None,
            new_created_secs: None,
        }
    }

    #[inline]
    #[must_use]
    pub fn has_timestamp_change(&self) -> bool {
        self.new_modified_secs.is_some() || self.new_created_secs.is_some()
    }
}

/// One atomic step in a planned execution sequence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionStep {
    /// Direct rename or move (`src -> dst`) when destination is not blocked.
    DirectRename {
        op_index: usize,
        from: PathBuf,
        to: PathBuf,
    },
    /// Phase 1A: move cycle / case-only participant to a unique same-directory temp name.
    ToTemp {
        op_index: usize,
        from: PathBuf,
        temp: PathBuf,
    },
    /// Phase 2: finalize temp name to the true destination.
    FromTemp {
        op_index: usize,
        temp: PathBuf,
        to: PathBuf,
    },
    /// Copy file or directory (`src -> dst`).
    Copy {
        op_index: usize,
        from: PathBuf,
        to: PathBuf,
        is_dir: bool,
    },
    /// In-place timestamp update (`src == dst`) without moving or renaming.
    SetTimestamp { op_index: usize, path: PathBuf },
}

/// Complete cycle-safe execution plan produced prior to touching disk.
#[derive(Debug, Clone)]
pub struct ExecutionPlan {
    pub mode: BatchMode,
    pub operations: Vec<BatchOperation>,
    pub steps: Vec<ExecutionStep>,
    pub used_two_phase: bool,
}

/// Summary of an executed batch (or rollback).
#[derive(Debug, Clone, Default)]
pub struct ExecutionReport {
    pub succeeded: Vec<BatchOperation>,
    pub failed: Vec<(BatchOperation, String)>,
    pub used_two_phase: bool,
    pub cancelled: bool,
}

/// Builds a list of actionable `BatchOperation`s from entries and validated previews.
///
/// # Errors
/// Returns `CoreError::UnresolvedConflicts` if any preview row is in an error state, or
/// `CoreError::InvalidTargetDir` if a Copy/Move target directory is empty.
pub fn collect_operations(
    entries: &[FileEntry],
    dirs: &DirPool,
    previews: &[PreviewResult],
    mode: BatchMode,
    target_dir: Option<&Path>,
) -> Result<Vec<BatchOperation>, CoreError> {
    let error_count = previews.iter().filter(|p| p.status.is_error()).count();
    if error_count > 0 {
        return Err(CoreError::UnresolvedConflicts { count: error_count });
    }

    if mode != BatchMode::Rename
        && let Some(td) = target_dir
        && td.as_os_str().is_empty()
    {
        return Err(CoreError::InvalidTargetDir(td.to_path_buf()));
    }

    let mut ops = Vec::new();
    for (entry, prev) in entries.iter().zip(previews.iter()) {
        if !entry.is_enabled() || !prev.status.is_actionable() {
            continue;
        }
        let has_ts = prev.has_timestamp_change();
        let new_name = match prev.new_name.as_deref() {
            Some(n) => n,
            None if has_ts => &entry.name,
            None => continue,
        };
        let src_dir = dirs.get(entry.dir_id).unwrap_or_else(|| Path::new(""));
        let dst_dir = if mode != BatchMode::Rename
            && let Some(dyn_dir) = prev.target_dir()
        {
            Path::new(dyn_dir)
        } else {
            effective_target_dir(mode, src_dir, target_dir)
        };
        let src = src_dir.join(&*entry.name);
        let dst = dst_dir.join(new_name);
        if src == dst && !has_ts {
            continue;
        }
        ops.push(BatchOperation {
            src,
            dst,
            is_dir: entry.is_dir(),
            old_modified_secs: prev.new_modified_secs().map(|_| entry.modified_secs),
            new_modified_secs: prev.new_modified_secs(),
            old_created_secs: prev.new_created_secs().map(|_| entry.created_secs),
            new_created_secs: prev.new_created_secs(),
        });
    }
    Ok(ops)
}
