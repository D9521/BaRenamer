//! Filesystem execution of planned steps, timestamp writes, and cross-volume safe copy/move.

use super::{BatchOperation, ExecutionPlan, ExecutionReport, ExecutionStep};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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
            execute_direct_rename(operations.get(*op_index), from, to, report);
        }
        ExecutionStep::ToTemp {
            op_index,
            from,
            temp,
        } => {
            execute_to_temp(
                *op_index,
                operations.get(*op_index),
                from,
                temp,
                failed_temp_ops,
                report,
            );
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
            execute_copy(operations.get(*op_index), from, to, *is_dir, report);
        }
        ExecutionStep::SetTimestamp { op_index, path } => {
            execute_set_timestamp(operations.get(*op_index), path, report);
        }
    }
}

fn execute_direct_rename(
    op: Option<&BatchOperation>,
    from: &Path,
    to: &Path,
    report: &mut ExecutionReport,
) {
    let Some(op) = op else { return };
    match rename_or_move_safe(from, to, op.is_dir) {
        Ok(()) => finish_path_op_with_timestamps(op, to, "移動／重新命名", report),
        Err(e) => report.failed.push((op.clone(), e.to_string())),
    }
}

fn execute_to_temp(
    op_index: usize,
    op: Option<&BatchOperation>,
    from: &Path,
    temp: &Path,
    failed_temp_ops: &mut HashSet<usize>,
    report: &mut ExecutionReport,
) {
    let Some(op) = op else { return };
    if let Err(e) = std::fs::rename(from, temp) {
        failed_temp_ops.insert(op_index);
        report.failed.push((op.clone(), e.to_string()));
    }
}

fn execute_copy(
    op: Option<&BatchOperation>,
    from: &Path,
    to: &Path,
    is_dir: bool,
    report: &mut ExecutionReport,
) {
    let Some(op) = op else { return };
    match copy_safe(from, to, is_dir) {
        Ok(()) => finish_path_op_with_timestamps(op, to, "複製", report),
        Err(e) => report.failed.push((op.clone(), e.to_string())),
    }
}

fn execute_set_timestamp(op: Option<&BatchOperation>, path: &Path, report: &mut ExecutionReport) {
    let Some(op) = op else { return };
    match apply_op_timestamps(path, op) {
        Ok(()) => report.succeeded.push(op.clone()),
        Err(e) => report.failed.push((op.clone(), e.to_string())),
    }
}

fn execute_from_temp(op: &BatchOperation, temp: &Path, to: &Path, report: &mut ExecutionReport) {
    if let Err(e) = rename_or_move_safe(temp, to, op.is_dir) {
        // Best-effort rollback only when `temp` still exists and original path is unoccupied
        // so another succeeded operation's destination is never overwritten.
        if temp.exists() && !op.src.exists() {
            drop(std::fs::rename(temp, &op.src));
        }
        report.failed.push((op.clone(), e.to_string()));
        return;
    }
    finish_path_op_with_timestamps(op, to, "移動／重新命名", report);
}

fn finish_path_op_with_timestamps(
    op: &BatchOperation,
    dst_path: &Path,
    action_label: &str,
    report: &mut ExecutionReport,
) {
    match apply_op_timestamps(dst_path, op) {
        Ok(()) => report.succeeded.push(op.clone()),
        Err(e) => {
            // Path mutation already succeeded on disk; record the path-only change in `succeeded`
            // so the undo journal stays synchronized with actual filesystem state.
            report.succeeded.push(BatchOperation::new(
                op.src.clone(),
                op.dst.clone(),
                op.is_dir,
            ));
            report.failed.push((
                op.clone(),
                format!("檔案已{action_label}，但套用時間戳失敗：{e}"),
            ));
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

fn is_cross_device_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        // Windows ERROR_NOT_SAME_DEVICE = 17
        err.raw_os_error() == Some(17)
    }
    #[cfg(unix)]
    {
        // POSIX EXDEV = 18
        err.raw_os_error() == Some(18)
    }
    #[cfg(not(any(windows, unix)))]
    {
        let _ = err;
        false
    }
}

fn rename_or_move_safe(from: &Path, to: &Path, is_dir: bool) -> std::io::Result<()> {
    ensure_parent_dir(to)?;
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(err) if is_cross_device_error(&err) => {
            // Cross-device move fallback: refuse directories containing symlinks so
            // `remove_dir_all(from)` can never silently drop uncopied links.
            if is_dir {
                copy_dir_recursive(from, to, true)?;
                std::fs::remove_dir_all(from)?;
            } else {
                std::fs::copy(from, to)?;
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
        copy_dir_recursive(from, to, false)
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

fn copy_dir_recursive(src: &Path, dst: &Path, reject_symlinks: bool) -> std::io::Result<()> {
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
        copy_dir_children(&cur_src, &cur_dst, reject_symlinks, &mut stack)?;
    }
    Ok(())
}

fn copy_dir_children(
    cur_src: &Path,
    cur_dst: &Path,
    reject_symlinks: bool,
    stack: &mut Vec<(PathBuf, PathBuf)>,
) -> std::io::Result<()> {
    for entry in std::fs::read_dir(cur_src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            if reject_symlinks {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::Unsupported,
                    "跨磁碟移動不支援包含符號連結的資料夾，已中止以防資料遺失",
                ));
            }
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
    Ok(())
}
