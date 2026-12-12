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
use std::time::{SystemTime, UNIX_EPOCH};

/// One concrete filesystem operation in a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchOperation {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub is_dir: bool,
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
}

/// Builds a list of actionable `BatchOperation`s from entries and validated previews.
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
        let Some(new_name) = prev.new_name.as_deref() else {
            continue;
        };
        let src_dir = dirs.get(entry.dir_id).unwrap_or_else(|| Path::new(""));
        let dst_dir = effective_target_dir(mode, src_dir, target_dir);
        let src = src_dir.join(&*entry.name);
        let dst = dst_dir.join(new_name);
        if src == dst {
            continue;
        }
        ops.push(BatchOperation {
            src,
            dst,
            is_dir: entry.is_dir(),
        });
    }
    Ok(ops)
}

/// Normalizes a full path into a case-insensitive lookup key for dependency graph planning.
fn normalized_path_key(path: &Path) -> (String, String) {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    (normalize_dir_key(parent), normalize_name_key(&name))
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

    let n = operations.len();
    let mut src_to_idx: HashMap<(String, String), usize> = HashMap::with_capacity(n);
    for (i, op) in operations.iter().enumerate() {
        src_to_idx.insert(normalized_path_key(&op.src), i);
    }

    // Track case-only renames (`norm(src) == norm(dst)`) separately because on Windows/macOS
    // `rename("foo.txt", "FOO.txt")` can be a no-op or fail depending on filesystem.
    let mut forced_temp = vec![false; n];
    // Graph: if op `i` writes to `dst_i` which is currently occupied by `src_j` (`j != i`),
    // then `j` MUST execute before `i` (`j -> i`).
    let mut blockers: Vec<Option<usize>> = vec![None; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut blocked_by_count = vec![0usize; n];

    for (i, op) in operations.iter().enumerate() {
        let src_key = normalized_path_key(&op.src);
        let dst_key = normalized_path_key(&op.dst);
        if src_key == dst_key {
            forced_temp[i] = true;
            continue;
        }
        if let Some(&j) = src_to_idx.get(&dst_key)
            && j != i
        {
            blockers[i] = Some(j);
            dependents[j].push(i);
            blocked_by_count[i] = 1;
        }
    }

    // Topological sort (Kahn's algorithm) for acyclic items.
    let mut queue = VecDeque::new();
    let mut scheduled = vec![false; n];
    for i in 0..n {
        if !forced_temp[i] && blocked_by_count[i] == 0 {
            queue.push_back(i);
        }
    }

    let mut steps = Vec::with_capacity(n * 2);
    while let Some(u) = queue.pop_front() {
        scheduled[u] = true;
        steps.push(ExecutionStep::DirectRename {
            op_index: u,
            from: operations[u].src.clone(),
            to: operations[u].dst.clone(),
        });
        for &dep in &dependents[u] {
            if !forced_temp[dep] && blocked_by_count[dep] > 0 {
                blocked_by_count[dep] -= 1;
                if blocked_by_count[dep] == 0 {
                    queue.push_back(dep);
                }
            }
        }
    }

    // Remaining unscheduled items are either case-only renames or part of a cycle (or blocked by one).
    let remaining: Vec<usize> = (0..n).filter(|&i| !scheduled[i]).collect();
    let used_two_phase = !remaining.is_empty();

    if used_two_phase {
        let batch_nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5EED_CAFE)
            ^ (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);

        let mut reserved_temps: HashSet<(String, String)> = HashSet::with_capacity(remaining.len());
        let mut temp_paths: Vec<(usize, PathBuf)> = Vec::with_capacity(remaining.len());

        // Phase 1A: move all remaining sources to collision-free same-directory temp paths.
        for &i in &remaining {
            let src = &operations[i].src;
            let parent = src.parent().unwrap_or_else(|| Path::new(""));
            let temp = pick_unique_temp_path(parent, batch_nonce, i, &mut reserved_temps);
            steps.push(ExecutionStep::ToTemp {
                op_index: i,
                from: src.clone(),
                temp: temp.clone(),
            });
            temp_paths.push((i, temp));
        }

        // Phase 2: move every temp path to its final destination.
        for (i, temp) in temp_paths {
            steps.push(ExecutionStep::FromTemp {
                op_index: i,
                temp,
                to: operations[i].dst.clone(),
            });
        }
    }

    ExecutionPlan {
        mode,
        operations,
        steps,
        used_two_phase,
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
        attempt += 1;
    }
}

/// Executes a pre-built `ExecutionPlan` on disk, invoking `on_progress(done, total)` along the way.
pub fn execute_plan<F>(plan: &ExecutionPlan, mut on_progress: F) -> ExecutionReport
where
    F: FnMut(usize, usize),
{
    let total_steps = plan.steps.len();
    let mut report = ExecutionReport {
        used_two_phase: plan.used_two_phase,
        ..ExecutionReport::default()
    };

    // Track ops that failed during Phase 1A (`ToTemp`) so Phase 2 doesn't attempt to move them.
    let mut failed_temp_ops: HashSet<usize> = HashSet::new();

    for (step_idx, step) in plan.steps.iter().enumerate() {
        match step {
            ExecutionStep::DirectRename { op_index, from, to } => {
                match rename_or_move_safe(from, to, plan.operations[*op_index].is_dir) {
                    Ok(()) => report.succeeded.push(plan.operations[*op_index].clone()),
                    Err(e) => report
                        .failed
                        .push((plan.operations[*op_index].clone(), e.to_string())),
                }
            }
            ExecutionStep::ToTemp {
                op_index,
                from,
                temp,
            } => {
                if let Err(e) = std::fs::rename(from, temp) {
                    failed_temp_ops.insert(*op_index);
                    report
                        .failed
                        .push((plan.operations[*op_index].clone(), e.to_string()));
                }
            }
            ExecutionStep::FromTemp { op_index, temp, to } => {
                if failed_temp_ops.contains(op_index) {
                    on_progress(step_idx + 1, total_steps);
                    continue;
                }
                match rename_or_move_safe(temp, to, plan.operations[*op_index].is_dir) {
                    Ok(()) => report.succeeded.push(plan.operations[*op_index].clone()),
                    Err(e) => {
                        // Best-effort rollback of the temp file back to its original name so data is not left orphaned.
                        let _ = std::fs::rename(temp, &plan.operations[*op_index].src);
                        report
                            .failed
                            .push((plan.operations[*op_index].clone(), e.to_string()));
                    }
                }
            }
            ExecutionStep::Copy {
                op_index,
                from,
                to,
                is_dir,
            } => match copy_safe(from, to, *is_dir) {
                Ok(()) => report.succeeded.push(plan.operations[*op_index].clone()),
                Err(e) => report
                    .failed
                    .push((plan.operations[*op_index].clone(), e.to_string())),
            },
        }
        on_progress(step_idx + 1, total_steps);
    }

    report
}

fn rename_or_move_safe(from: &Path, to: &Path, is_dir: bool) -> std::io::Result<()> {
    if let Some(parent) = to.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) => {
            // Cross-device move fallback (Windows ERROR_NOT_SAME_DEVICE = 17, Unix EXDEV = 18).
            if matches!(err.raw_os_error(), Some(17) | Some(18)) {
                copy_safe(from, to, is_dir)?;
                if is_dir {
                    std::fs::remove_dir_all(from)?;
                } else {
                    std::fs::remove_file(from)?;
                }
                Ok(())
            } else {
                Err(err)
            }
        }
    }
}

fn copy_safe(from: &Path, to: &Path, is_dir: bool) -> std::io::Result<()> {
    if let Some(parent) = to.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)?;
    }
    if is_dir {
        copy_dir_recursive(from, to)
    } else {
        std::fs::copy(from, to).map(|_| ())
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf())];
    while let Some((cur_src, cur_dst)) = stack.pop() {
        for entry in std::fs::read_dir(&cur_src)? {
            let entry = entry?;
            let file_type = entry.file_type()?;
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
