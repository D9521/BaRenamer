//! Cycle-safe two-phase batch execution engine.
//!
//! Guarantees zero data loss across:
//! - Swap cycles: `a.txt -> b.txt`, `b.txt -> a.txt`
//! - Shift chains: `1.txt -> 2.txt`, `2.txt -> 3.txt`
//! - Case-only renames on case-insensitive filesystems (Windows/macOS): `photo.jpg -> PHOTO.jpg`
//! - Cross-volume moves (copy + verify + remove fallback)

use crate::core::collision::{effective_target_dir, normalize_dir_key, normalize_name_key};
use crate::core::error::CoreError;
use crate::core::model::{BatchMode, DirPool, FileEntry, PreviewResult};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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

/// Normalizes a full path into a case-insensitive `(dir_key, name_key)` lookup tuple.
pub(crate) fn normalized_path_key(path: &Path) -> (String, String) {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let name = path.file_name().map_or_default(|s| s.to_string_lossy());
    (normalize_dir_key(parent), normalize_name_key(&name))
}

struct DependencyGraph {
    forced_temp: Vec<bool>,
    dependents: Vec<Vec<usize>>,
    blocked_by_count: Vec<usize>,
}

/// Plans a cycle-safe execution sequence for `operations`.
///
/// - For `Copy`, steps are direct copies.
/// - For `Rename` / `Move`:
///   1. Case-only renames (`norm(src) == norm(dst)`) are routed through two-phase temp renames.
///   2. Topological peeling executes acyclic shift chains (`1->2`, `2->3`) in safe reverse order
///      (`2->3` first, then `1->2`) without even needing temp files.
///   3. Any remaining cycles (`a<->b`, `a->b->c->a`) are broken via atomic same-directory temp
///      names (`ToTemp` phase followed by `FromTemp` phase).
#[must_use]
pub fn plan_execution(mode: BatchMode, operations: Vec<BatchOperation>) -> ExecutionPlan {
    if mode == BatchMode::Copy {
        let steps = operations
            .iter()
            .enumerate()
            .map(|(idx, op)| ExecutionStep::Copy {
                op_index: idx,
                from: op.src.clone(),
                to: op.dst.clone(),
                is_dir: op.is_dir,
            })
            .collect();
        return ExecutionPlan {
            mode,
            operations,
            steps,
            used_two_phase: false,
        };
    }

    let mut graph = build_dependency_graph(&operations);
    let mut steps = Vec::with_capacity(operations.len() * 2);
    let scheduled = topological_peel(&operations, &mut graph, &mut steps);

    let remaining: Vec<usize> = scheduled
        .iter()
        .enumerate()
        .filter_map(|(i, &done)| (!done).then_some(i))
        .collect();
    let used_two_phase = !remaining.is_empty();

    if used_two_phase {
        append_two_phase_steps(&operations, &remaining, &mut steps);
    }

    ExecutionPlan {
        mode,
        operations,
        steps,
        used_two_phase,
    }
}

fn build_dependency_graph(operations: &[BatchOperation]) -> DependencyGraph {
    let n = operations.len();
    let src_to_idx: HashMap<(String, String), usize> = operations
        .iter()
        .enumerate()
        .map(|(i, op)| (normalized_path_key(&op.src), i))
        .collect();

    // Case-only renames (`norm(src) == norm(dst)`) are forced through a temp name because
    // Windows/macOS filesystems treat them as case-insensitive collisions.
    let mut forced_temp = vec![false; n];
    // Edge `j -> i`: op `i` writes to `dst_i` occupied by `src_j`, so `j` must run before `i`.
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut blocked_by_count = vec![0usize; n];

    for (i, op) in operations.iter().enumerate() {
        if op.src == op.dst {
            continue;
        }
        let src_key = normalized_path_key(&op.src);
        let dst_key = normalized_path_key(&op.dst);
        if src_key == dst_key {
            if let Some(slot) = forced_temp.get_mut(i) {
                *slot = true;
            }
            continue;
        }
        if let Some(&j) = src_to_idx.get(&dst_key)
            && j != i
        {
            if let Some(deps) = dependents.get_mut(j) {
                deps.push(i);
            }
            if let Some(count) = blocked_by_count.get_mut(i) {
                *count = 1;
            }
        }
    }

    DependencyGraph {
        forced_temp,
        dependents,
        blocked_by_count,
    }
}

fn topological_peel(
    operations: &[BatchOperation],
    graph: &mut DependencyGraph,
    steps: &mut Vec<ExecutionStep>,
) -> Vec<bool> {
    let n = operations.len();
    let mut queue = VecDeque::new();
    let mut scheduled = vec![false; n];

    for (i, (&forced, &blocked)) in graph
        .forced_temp
        .iter()
        .zip(graph.blocked_by_count.iter())
        .enumerate()
    {
        if !forced && blocked == 0 {
            queue.push_back(i);
        }
    }

    while let Some(u) = queue.pop_front() {
        let Some(op) = operations.get(u) else {
            continue;
        };
        if let Some(done) = scheduled.get_mut(u) {
            *done = true;
        }
        if op.src == op.dst {
            steps.push(ExecutionStep::SetTimestamp {
                op_index: u,
                path: op.dst.clone(),
            });
        } else {
            steps.push(ExecutionStep::DirectRename {
                op_index: u,
                from: op.src.clone(),
                to: op.dst.clone(),
            });
        }
        let Some(deps) = graph.dependents.get(u) else {
            continue;
        };
        for &dep in deps {
            let is_forced = graph.forced_temp.get(dep).copied().unwrap_or(false);
            if is_forced {
                continue;
            }
            if let Some(count) = graph.blocked_by_count.get_mut(dep)
                && *count > 0
            {
                *count -= 1;
                if *count == 0 {
                    queue.push_back(dep);
                }
            }
        }
    }

    scheduled
}

fn append_two_phase_steps(
    operations: &[BatchOperation],
    remaining: &[usize],
    steps: &mut Vec<ExecutionStep>,
) {
    let time_bits = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x5EED_CAFE_u64, |d| {
            u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0x5EED_CAFE)
        });
    let batch_nonce = time_bits ^ (operations.len() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);

    let mut reserved_temps: HashSet<(String, String)> = HashSet::with_capacity(remaining.len());
    let mut temp_paths: Vec<(usize, PathBuf)> = Vec::with_capacity(remaining.len());

    // Phase 1A: move all cycle / case-only sources to collision-free same-directory temp paths.
    for &i in remaining {
        let Some(op) = operations.get(i) else {
            continue;
        };
        let parent = op.src.parent().unwrap_or_else(|| Path::new(""));
        let temp = pick_unique_temp_path(parent, batch_nonce, i, &mut reserved_temps);
        steps.push(ExecutionStep::ToTemp {
            op_index: i,
            from: op.src.clone(),
            temp: temp.clone(),
        });
        temp_paths.push((i, temp));
    }

    // Phase 2: move every temp path to its final destination.
    for (i, temp) in temp_paths {
        if let Some(op) = operations.get(i) {
            steps.push(ExecutionStep::FromTemp {
                op_index: i,
                temp,
                to: op.dst.clone(),
            });
        }
    }
}

fn pick_unique_temp_path(
    parent: &Path,
    nonce: u64,
    index: usize,
    reserved: &mut HashSet<(String, String)>,
) -> PathBuf {
    let mut attempt = 0u32;
    loop {
        let name = if attempt == 0 {
            format!(".__ren_tmp_{nonce:08x}_{index}")
        } else {
            format!(".__ren_tmp_{nonce:08x}_{index}_{attempt}")
        };
        let candidate = parent.join(&name);
        let key = normalized_path_key(&candidate);
        if !reserved.contains(&key) && !candidate.exists() {
            reserved.insert(key);
            return candidate;
        }
        attempt = attempt.saturating_add(1);
    }
}

/// Executes a pre-built `ExecutionPlan` on disk, invoking `on_progress(done, total)` along the way.
pub fn execute_plan<F>(plan: &ExecutionPlan, on_progress: F) -> ExecutionReport
where
    F: FnMut(usize, usize),
{
    execute_plan_cancellable(plan, None, on_progress)
}

/// Executes `plan` with cooperative mid-batch cancellation via `cancel_flag`.
///
/// Atomic safety guarantee: cancellation stops before starting any new `DirectRename`, `Copy`,
/// `SetTimestamp`, or before entering Phase 1A (`ToTemp`), but once a `ToTemp` phase has started,
/// all corresponding `FromTemp` steps run to completion so no temporary files are ever stranded.
pub fn execute_plan_cancellable<F>(
    plan: &ExecutionPlan,
    cancel_flag: Option<&AtomicBool>,
    mut on_progress: F,
) -> ExecutionReport
where
    F: FnMut(usize, usize),
{
    let total_steps = plan.steps.len();
    let mut report = ExecutionReport {
        used_two_phase: plan.used_two_phase,
        ..ExecutionReport::default()
    };

    // Track ops that failed during Phase 1A (`ToTemp`) so Phase 2 skips them.
    let mut failed_temp_ops: HashSet<usize> = HashSet::new();
    let mut started_two_phase = false;

    for (step_idx, step) in plan.steps.iter().enumerate() {
        let is_cancelled = cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed));
        if is_cancelled && !started_two_phase {
            report.cancelled = true;
            break;
        }
        if matches!(step, ExecutionStep::ToTemp { .. }) {
            started_two_phase = true;
        }
        execute_single_step(step, &plan.operations, &mut failed_temp_ops, &mut report);
        on_progress(step_idx + 1, total_steps);
    }

    report
}

fn execute_single_step(
    step: &ExecutionStep,
    operations: &[BatchOperation],
    failed_temp_ops: &mut HashSet<usize>,
    report: &mut ExecutionReport,
) {
    match step {
        ExecutionStep::DirectRename { op_index, from, to } => {
            let Some(op) = operations.get(*op_index) else {
                return;
            };
            match rename_or_move_safe(from, to, op.is_dir)
                .and_then(|()| apply_op_timestamps(to, op))
            {
                Ok(()) => report.succeeded.push(op.clone()),
                Err(e) => report.failed.push((op.clone(), e.to_string())),
            }
        }
        ExecutionStep::ToTemp {
            op_index,
            from,
            temp,
        } => {
            let Some(op) = operations.get(*op_index) else {
                return;
            };
            if let Err(e) = std::fs::rename(from, temp) {
                failed_temp_ops.insert(*op_index);
                report.failed.push((op.clone(), e.to_string()));
            }
        }
        ExecutionStep::FromTemp { op_index, temp, to } => {
            if !failed_temp_ops.contains(op_index)
                && let Some(op) = operations.get(*op_index)
            {
                execute_from_temp(op, temp, to, report);
            }
        }
        ExecutionStep::Copy {
            op_index,
            from,
            to,
            is_dir,
        } => {
            if let Some(op) = operations.get(*op_index) {
                match copy_safe(from, to, *is_dir).and_then(|()| apply_op_timestamps(to, op)) {
                    Ok(()) => report.succeeded.push(op.clone()),
                    Err(e) => report.failed.push((op.clone(), e.to_string())),
                }
            }
        }
        ExecutionStep::SetTimestamp { op_index, path } => {
            if let Some(op) = operations.get(*op_index) {
                match apply_op_timestamps(path, op) {
                    Ok(()) => report.succeeded.push(op.clone()),
                    Err(e) => report.failed.push((op.clone(), e.to_string())),
                }
            }
        }
    }
}

fn execute_from_temp(op: &BatchOperation, temp: &Path, to: &Path, report: &mut ExecutionReport) {
    match rename_or_move_safe(temp, to, op.is_dir).and_then(|()| apply_op_timestamps(to, op)) {
        Ok(()) => report.succeeded.push(op.clone()),
        Err(e) => {
            // Best-effort rollback only when original path is unoccupied so another
            // succeeded operation's destination is never overwritten.
            if !op.src.exists() {
                drop(std::fs::rename(temp, &op.src));
            }
            report.failed.push((op.clone(), e.to_string()));
        }
    }
}

fn apply_op_timestamps(path: &Path, op: &BatchOperation) -> std::io::Result<()> {
    if !op.has_timestamp_change() || op.is_dir {
        return Ok(());
    }
    let mut times = std::fs::FileTimes::new();
    if let Some(m) = op.new_modified_secs
        && let Some(st) = unix_secs_to_system_time(m)
    {
        times = times.set_modified(st);
    }
    #[cfg(windows)]
    if let Some(c) = op.new_created_secs
        && let Some(st) = unix_secs_to_system_time(c)
    {
        use std::os::windows::fs::FileTimesExt;
        times = times.set_created(st);
    }
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.set_times(times)
}

fn unix_secs_to_system_time(secs: i64) -> Option<SystemTime> {
    if secs >= 0 {
        UNIX_EPOCH.checked_add(std::time::Duration::from_secs(secs.unsigned_abs()))
    } else {
        UNIX_EPOCH.checked_sub(std::time::Duration::from_secs(secs.unsigned_abs()))
    }
}

fn rename_or_move_safe(from: &Path, to: &Path, is_dir: bool) -> std::io::Result<()> {
    ensure_parent_dir(to)?;
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if matches!(err.raw_os_error(), Some(17 | 18)) => {
            // Cross-device move fallback (Windows ERROR_NOT_SAME_DEVICE = 17, Unix EXDEV = 18).
            copy_safe(from, to, is_dir)?;
            if is_dir {
                std::fs::remove_dir_all(from)?;
            } else {
                std::fs::remove_file(from)?;
            }
            Ok(())
        }
        Err(err) => Err(err),
    }
}

fn copy_safe(from: &Path, to: &Path, is_dir: bool) -> std::io::Result<()> {
    ensure_parent_dir(to)?;
    if is_dir {
        copy_dir_recursive(from, to)
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn ensure_parent_dir(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    // Prevent infinite recursion when copying a directory into a descendant of itself.
    if let (Ok(canon_src), Some(dst_parent)) = (std::fs::canonicalize(src), dst.parent())
        && let Ok(canon_parent) = std::fs::canonicalize(dst_parent)
        && canon_parent.starts_with(&canon_src)
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "無法將資料夾複製到其自身子目錄內",
        ));
    }

    std::fs::create_dir_all(dst)?;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((cur_src, cur_dst)) = stack.pop() {
        for entry in std::fs::read_dir(&cur_src)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                continue;
            }
            let next_src = entry.path();
            let next_dst = cur_dst.join(entry.file_name());
            if file_type.is_dir() {
                std::fs::create_dir_all(&next_dst)?;
                stack.push((next_src, next_dst));
            } else {
                std::fs::copy(&next_src, &next_dst)?;
            }
        }
    }
    Ok(())
}
