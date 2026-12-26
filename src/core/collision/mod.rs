//! Cross-platform filename validation, intra-batch & disk collision detection,
//! and conflict resolution (`Fail`, `AppendNumber`, `Ignore`).
//!
//! Uses compact `u32` directory keys so 50,000 files incur zero per-file directory string
//! allocations during collision detection.

mod occupancy;
mod resolver;
mod validate;

pub use validate::{
    format_conflict_name, normalize_dir_key, normalize_name_key, sanitize_illegal_chars,
    validate_filename,
};
pub(crate) use validate::{is_illegal_filename_char, is_windows_reserved_name};

use crate::core::config::IllegalCharPolicy;
use crate::core::model::{
    BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, PreviewStats,
};
use occupancy::{CompactDirMap, DirOccupancy, scan_target_dirs};
use resolver::{aggregate_stats, prepare_candidates, resolve_conflicts};
use std::path::Path;

/// Customizable collision numbering & illegal-character handling options (from `AppConfig`).
#[derive(Debug, Clone)]
pub struct CollisionOptions {
    /// Separator format: `"_"`, `"-"`, `" "`, or `"()"` (parenthesized style `stem (1).ext`).
    pub conflict_sep: String,
    pub conflict_start: usize,
    pub conflict_pad: usize,
    pub illegal_char_policy: IllegalCharPolicy,
    pub illegal_char_replacement: String,
}

impl Default for CollisionOptions {
    fn default() -> Self {
        Self {
            conflict_sep: "_".to_string(),
            conflict_start: 1,
            conflict_pad: 1,
            illegal_char_policy: IllegalCharPolicy::Fail,
            illegal_char_replacement: "_".to_string(),
        }
    }
}

/// Validates generated preview names, detects intra-batch & disk collisions,
/// applies `ConflictPolicy`, and returns aggregated `PreviewStats`.
pub fn resolve_collisions(
    entries: &[FileEntry],
    dirs: &DirPool,
    previews: &mut [PreviewResult],
    mode: BatchMode,
    target_dir: Option<&Path>,
    policy: ConflictPolicy,
    check_disk: bool,
) -> PreviewStats {
    resolve_collisions_with_options(
        entries,
        dirs,
        previews,
        mode,
        target_dir,
        policy,
        check_disk,
        &CollisionOptions::default(),
    )
}

/// Full collision resolution with customizable numbering format & illegal-character policy.
#[expect(
    clippy::too_many_arguments,
    reason = "public API signature preserved for existing callers and integration tests"
)]
pub fn resolve_collisions_with_options(
    entries: &[FileEntry],
    dirs: &DirPool,
    previews: &mut [PreviewResult],
    mode: BatchMode,
    target_dir: Option<&Path>,
    policy: ConflictPolicy,
    check_disk: bool,
    opts: &CollisionOptions,
) -> PreviewStats {
    debug_assert_eq!(entries.len(), previews.len());

    let dir_map = CompactDirMap::build(dirs, previews, mode, target_dir);
    let mut occupancy = DirOccupancy::new(dir_map.paths.len(), check_disk);
    let mut dirs_to_scan = vec![false; dir_map.paths.len()];

    prepare_candidates(
        entries,
        previews,
        &dir_map,
        mode,
        opts,
        &mut occupancy,
        &mut dirs_to_scan,
    );

    if check_disk {
        scan_target_dirs(&dir_map.paths, &dirs_to_scan, &mut occupancy.disk_existing);
    }

    resolve_conflicts(
        entries,
        previews,
        &dir_map,
        mode,
        policy,
        opts,
        &mut occupancy,
    );
    aggregate_stats(entries, previews)
}

#[inline]
#[must_use]
pub fn effective_target_dir<'a>(
    mode: BatchMode,
    src_dir: &'a Path,
    target_dir: Option<&'a Path>,
) -> &'a Path {
    match mode {
        BatchMode::Rename => src_dir,
        BatchMode::Copy | BatchMode::Move => target_dir.unwrap_or(src_dir),
    }
}
