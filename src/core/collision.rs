//! Cross-platform filename validation, intra-batch & disk collision detection,
//! and conflict resolution (`Fail`, `AppendNumber`, `Ignore`).
//!
//! Uses compact `u32` directory keys so 50,000 files incur zero per-file directory string
//! allocations during collision detection.

use crate::core::config::IllegalCharPolicy;
use crate::core::model::{
    BatchMode, ConflictPolicy, DirPool, ErrorCode, FileEntry, PreviewResult, PreviewStats,
    RowStatus, split_stem_ext,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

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

/// Sanitizes illegal Windows filename characters according to `policy`.
/// Returns `Some(cleaned)` if modified, or `None` if untouched.
pub fn sanitize_illegal_chars(
    name: &str,
    policy: IllegalCharPolicy,
    replacement: &str,
) -> Option<String> {
    if policy == IllegalCharPolicy::Fail {
        return None;
    }
    let has_illegal = name.chars().any(is_illegal_filename_char);
    if !has_illegal {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if is_illegal_filename_char(ch) {
            if policy == IllegalCharPolicy::Replace {
                for rch in replacement.chars() {
                    if !is_illegal_filename_char(rch) {
                        out.push(rch);
                    }
                }
            }
        } else {
            out.push(ch);
        }
    }
    let trimmed = out.trim_end_matches(['.', ' ']).to_string();
    Some(trimmed)
}

#[inline]
fn is_illegal_filename_char(ch: char) -> bool {
    matches!(
        ch,
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1F'
    )
}

/// Formats a numbered collision-resolution candidate using `CollisionOptions`.
pub fn format_conflict_name(stem: &str, ext: &str, counter: usize, opts: &CollisionOptions) -> String {
    let pad = opts.conflict_pad.max(1);
    let num = if pad > 1 {
        format!("{counter:0pad$}")
    } else {
        counter.to_string()
    };
    let numbered_stem = if opts.conflict_sep == "()" {
        format!("{stem} ({num})")
    } else {
        format!("{stem}{}{num}", opts.conflict_sep)
    };
    if ext.is_empty() {
        numbered_stem
    } else {
        format!("{numbered_stem}.{ext}")
    }
}

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validates a filename against Windows & cross-platform filesystem rules.
pub fn validate_filename(name: &str) -> ErrorCode {
    if name.is_empty() || name.trim().is_empty() {
        return ErrorCode::EmptyName;
    }
    if name.len() > 255 {
        return ErrorCode::NameTooLong;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return ErrorCode::TrailingDotOrSpace;
    }
    for ch in name.chars() {
        if matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1F'
        ) {
            return ErrorCode::IllegalChar;
        }
    }
    let base = name.split('.').next().unwrap_or(name);
    if WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| base.eq_ignore_ascii_case(reserved))
    {
        return ErrorCode::ReservedWindowsName;
    }
    ErrorCode::None
}

/// Normalizes a path for case-insensitive comparison on Windows (and exact on Unix).
#[inline]
pub fn normalize_dir_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        trimmed.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

/// Normalizes a filename for collision keying (case-insensitive to be safe on Windows/macOS).
#[inline]
pub fn normalize_name_key(name: &str) -> String {
    if name.is_ascii() {
        name.to_ascii_lowercase()
    } else {
        name.to_lowercase()
    }
}

/// Compact directory key mapper: maps `DirPool` IDs (plus an optional override `target_dir`)
/// into deduplicated normalized `u32` IDs ONCE before iterating over 50,000 files.
struct CompactDirMap {
    /// Maps original `dir_id` -> canonical normalized `u32` ID.
    canonical_for_dir_id: Vec<u32>,
    /// Canonical `u32` ID for the explicit `target_dir` override (if any).
    target_override_id: Option<u32>,
    /// Canonical `u32` ID -> actual filesystem `PathBuf` (for batch `read_dir`).
    paths: Vec<PathBuf>,
}

impl CompactDirMap {
    fn build(dirs: &DirPool, mode: BatchMode, target_dir: Option<&Path>) -> Self {
        let mut norm_to_id: HashMap<String, u32> = HashMap::with_capacity(dirs.len() + 1);
        let mut paths: Vec<PathBuf> = Vec::with_capacity(dirs.len() + 1);
        let mut canonical_for_dir_id: Vec<u32> = Vec::with_capacity(dirs.len());

        let mut intern = |p: &Path| -> u32 {
            let key = normalize_dir_key(p);
            if let Some(&id) = norm_to_id.get(&key) {
                return id;
            }
            let id = paths.len() as u32;
            norm_to_id.insert(key, id);
            paths.push(p.to_path_buf());
            id
        };

        for id in 0..dirs.len() as u32 {
            let p = dirs.get(id).unwrap_or_else(|| Path::new(""));
            let canon = intern(p);
            canonical_for_dir_id.push(canon);
        }

        let target_override_id = match (mode, target_dir) {
            (BatchMode::Copy | BatchMode::Move, Some(td)) => Some(intern(td)),
            _ => None,
        };

        Self {
            canonical_for_dir_id,
            target_override_id,
            paths,
        }
    }

    #[inline]
    fn src_id(&self, dir_id: u32) -> u32 {
        self.canonical_for_dir_id
            .get(dir_id as usize)
            .copied()
            .unwrap_or(u32::MAX)
    }

    #[inline]
    fn dst_id(&self, dir_id: u32) -> u32 {
        self.target_override_id.unwrap_or_else(|| self.src_id(dir_id))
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
#[allow(clippy::too_many_arguments)]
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

    let dir_map = CompactDirMap::build(dirs, mode, target_dir);
    let n = entries.len();

    let mut vacating_sources: HashSet<(u32, String)> = HashSet::with_capacity(if check_disk { n } else { 0 });
    let mut fixed_batch_occupants: HashSet<(u32, String)> = HashSet::new();
    let mut dirs_to_scan: Vec<bool> = vec![false; dir_map.paths.len()];

    // Step 1: Validate syntax for candidate new names & determine active items.
    for (entry, prev) in entries.iter().zip(previews.iter_mut()) {
        let src_dir_id = dir_map.src_id(entry.dir_id);
        let dst_dir_id = dir_map.dst_id(entry.dir_id);

        if !entry.is_enabled() {
            prev.new_name = None;
            prev.status = RowStatus::Unchanged;
            prev.error = ErrorCode::None;
            fixed_batch_occupants.insert((src_dir_id, normalize_name_key(&entry.name)));
            continue;
        }

        let dir_changed = src_dir_id != dst_dir_id;
        let name_changed = prev.new_name.is_some();

        // For Copy/Move into a different directory, even unchanged filenames are actionable operations.
        let is_active = name_changed || (mode != BatchMode::Rename && dir_changed);
        if !is_active {
            prev.status = RowStatus::Unchanged;
            prev.error = ErrorCode::None;
            fixed_batch_occupants.insert((src_dir_id, normalize_name_key(&entry.name)));
            continue;
        }

        if prev.new_name.is_none() {
            prev.new_name = Some(entry.name.clone());
        }

        // Apply optional automatic illegal-character sanitization before validation.
        if opts.illegal_char_policy != IllegalCharPolicy::Fail
            && let Some(cur_name) = prev.new_name.as_deref()
            && let Some(cleaned) = sanitize_illegal_chars(
                cur_name,
                opts.illegal_char_policy,
                &opts.illegal_char_replacement,
            )
        {
            if cleaned.as_str() == &*entry.name && mode == BatchMode::Rename {
                prev.new_name = None;
                prev.status = RowStatus::Unchanged;
                prev.error = ErrorCode::None;
                fixed_batch_occupants.insert((src_dir_id, normalize_name_key(&entry.name)));
                continue;
            }
            prev.new_name = Some(cleaned.into_boxed_str());
        }

        let effective_name = prev.new_name.as_deref().unwrap_or(&entry.name);
        let err = validate_filename(effective_name);
        if err != ErrorCode::None {
            prev.status = RowStatus::InvalidName;
            prev.error = err;
            fixed_batch_occupants.insert((src_dir_id, normalize_name_key(&entry.name)));
            continue;
        }

        prev.status = RowStatus::Ready;
        prev.error = ErrorCode::None;

        if check_disk {
            if mode != BatchMode::Copy {
                vacating_sources.insert((src_dir_id, normalize_name_key(&entry.name)));
            }
            if let Some(slot) = dirs_to_scan.get_mut(dst_dir_id as usize) {
                *slot = true;
            }
        }
    }

    // Step 2: Batch-scan each unique target directory ONCE instead of 50,000 `Path::exists()` calls.
    let mut disk_existing: Vec<HashSet<String>> = Vec::new();
    if check_disk {
        disk_existing.resize_with(dir_map.paths.len(), HashSet::new);
        for (dir_idx, &should_scan) in dirs_to_scan.iter().enumerate() {
            if !should_scan {
                continue;
            }
            if let Ok(read_dir) = std::fs::read_dir(&dir_map.paths[dir_idx]) {
                let set = &mut disk_existing[dir_idx];
                for dir_entry in read_dir.flatten() {
                    if let Some(name) = dir_entry.file_name().to_str() {
                        set.insert(normalize_name_key(name));
                    }
                }
            }
        }
    }

    let is_disk_occupied = |dst_dir_id: u32, name_key: &str| -> bool {
        if !fixed_batch_occupants.is_empty()
            && fixed_batch_occupants.contains(&(dst_dir_id, name_key.to_string()))
        {
            return true;
        }
        if !check_disk {
            return false;
        }
        let exists_on_disk = disk_existing
            .get(dst_dir_id as usize)
            .is_some_and(|set| set.contains(name_key));
        exists_on_disk && !vacating_sources.contains(&(dst_dir_id, name_key.to_string()))
    };

    // Step 3: Detect & resolve intra-batch and disk collisions according to `ConflictPolicy`.
    let mut claimed: HashMap<(u32, String), usize> = HashMap::with_capacity(n);

    for idx in 0..n {
        if previews[idx].status != RowStatus::Ready {
            continue;
        }
        let entry = &entries[idx];
        let dst_dir_id = dir_map.dst_id(entry.dir_id);
        let candidate = previews[idx].new_name.as_deref().unwrap_or(&entry.name);
        let name_key = normalize_name_key(candidate);

        let disk_hit = is_disk_occupied(dst_dir_id, &name_key);
        let full_key = (dst_dir_id, name_key);
        let intra_hit = claimed.get(&full_key).copied();

        if intra_hit.is_none() && !disk_hit {
            claimed.insert(full_key, idx);
            continue;
        }

        match policy {
            ConflictPolicy::Fail => {
                if let Some(first_idx) = intra_hit {
                    previews[first_idx].status = RowStatus::ConflictIntra;
                    previews[first_idx].error = ErrorCode::IntraBatchCollision;
                    previews[idx].status = RowStatus::ConflictIntra;
                    previews[idx].error = ErrorCode::IntraBatchCollision;
                } else {
                    previews[idx].status = RowStatus::ConflictDisk;
                    previews[idx].error = ErrorCode::DiskCollision;
                }
            }
            ConflictPolicy::Ignore => {
                previews[idx].new_name = None;
                previews[idx].status = RowStatus::Skipped;
                previews[idx].error = if intra_hit.is_some() {
                    ErrorCode::IntraBatchCollision
                } else {
                    ErrorCode::DiskCollision
                };
            }
            ConflictPolicy::AppendNumber => {
                let candidate_owned = candidate.to_string();
                let (stem, ext) = split_stem_ext(&candidate_owned, entry.is_dir());
                let mut counter: usize = opts.conflict_start.max(1);
                loop {
                    let alt = format_conflict_name(stem, ext, counter, opts);
                    let alt_key = normalize_name_key(&alt);
                    let disk_taken = is_disk_occupied(dst_dir_id, &alt_key);
                    let alt_full = (dst_dir_id, alt_key);
                    if !disk_taken && !claimed.contains_key(&alt_full) {
                        let valid_err = validate_filename(&alt);
                        if valid_err != ErrorCode::None {
                            previews[idx].status = RowStatus::InvalidName;
                            previews[idx].error = valid_err;
                        } else {
                            claimed.insert(alt_full, idx);
                            previews[idx].new_name = Some(alt.into_boxed_str());
                            previews[idx].status = RowStatus::AutoResolved;
                            previews[idx].error = ErrorCode::None;
                        }
                        break;
                    }
                    counter += 1;
                }
            }
        }
    }

    // Step 4: Aggregate statistics.
    let mut stats = PreviewStats {
        total: n,
        ..PreviewStats::default()
    };
    for (entry, prev) in entries.iter().zip(previews.iter()) {
        if entry.is_enabled() {
            stats.enabled += 1;
        }
        match prev.status {
            RowStatus::Ready | RowStatus::AutoResolved => stats.changed += 1,
            RowStatus::ConflictIntra | RowStatus::ConflictDisk => stats.conflicts += 1,
            RowStatus::InvalidName => stats.errors += 1,
            RowStatus::Unchanged | RowStatus::Skipped => {}
        }
    }
    stats
}

#[inline]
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
