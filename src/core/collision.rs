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
use std::collections::{HashMap, HashSet, VecDeque};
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
#[must_use]
pub fn sanitize_illegal_chars(
    name: &str,
    policy: IllegalCharPolicy,
    replacement: &str,
) -> Option<String> {
    if policy == IllegalCharPolicy::Fail || !name.chars().any(is_illegal_filename_char) {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if !is_illegal_filename_char(ch) {
            out.push(ch);
            continue;
        }
        if policy == IllegalCharPolicy::Replace {
            out.extend(
                replacement
                    .chars()
                    .filter(|&r| !is_illegal_filename_char(r)),
            );
        }
    }
    Some(out.trim_end_matches(['.', ' ']).to_string())
}

#[inline]
pub(crate) fn is_illegal_filename_char(ch: char) -> bool {
    matches!(
        ch,
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1F'
    )
}

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

#[inline]
pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    // Windows treats reserved names with trailing spaces before an extension (e.g. `"CON .txt"`) as reserved too.
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| base.eq_ignore_ascii_case(reserved))
}

/// Formats a numbered collision-resolution candidate using `CollisionOptions`.
#[must_use]
pub fn format_conflict_name(
    stem: &str,
    ext: &str,
    counter: usize,
    opts: &CollisionOptions,
) -> String {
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

/// Validates a filename against Windows & cross-platform filesystem rules.
#[must_use]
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
    if name.chars().any(is_illegal_filename_char) {
        return ErrorCode::IllegalChar;
    }
    if is_windows_reserved_name(name) {
        return ErrorCode::ReservedWindowsName;
    }
    ErrorCode::None
}

/// Normalizes a path for case-insensitive comparison on Windows (and exact on Unix).
#[inline]
#[must_use]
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
#[must_use]
pub fn normalize_name_key(name: &str) -> String {
    if name.is_ascii() {
        name.to_ascii_lowercase()
    } else {
        name.to_lowercase()
    }
}

/// Compact directory key mapper: maps `DirPool` IDs (plus optional static or per-entry dynamic
/// `target_dir`s) into deduplicated normalized `u32` IDs ONCE before iterating over 50,000 files.
struct CompactDirMap {
    canonical_for_dir_id: Vec<u32>,
    target_override_id: Option<u32>,
    per_entry_dst_id: Vec<Option<u32>>,
    paths: Vec<PathBuf>,
}

impl CompactDirMap {
    fn build(
        dirs: &DirPool,
        previews: &[PreviewResult],
        mode: BatchMode,
        target_dir: Option<&Path>,
    ) -> Self {
        let mut norm_to_id: HashMap<String, u32> = HashMap::with_capacity(dirs.len() + 1);
        let mut paths: Vec<PathBuf> = Vec::with_capacity(dirs.len() + 1);
        let mut canonical_for_dir_id: Vec<u32> = Vec::with_capacity(dirs.len());

        let mut intern = |p: &Path| -> u32 {
            let key = normalize_dir_key(p);
            if let Some(&id) = norm_to_id.get(&key) {
                return id;
            }
            let id = u32::try_from(paths.len()).unwrap_or(u32::MAX);
            norm_to_id.insert(key, id);
            paths.push(p.to_path_buf());
            id
        };

        for raw_id in 0..dirs.len() {
            let dir_id = u32::try_from(raw_id).unwrap_or(u32::MAX);
            let p = dirs.get(dir_id).unwrap_or_else(|| Path::new(""));
            canonical_for_dir_id.push(intern(p));
        }

        let target_override_id = match (mode, target_dir) {
            (BatchMode::Copy | BatchMode::Move, Some(td)) => Some(intern(td)),
            _ => None,
        };

        let has_dynamic =
            mode != BatchMode::Rename && previews.iter().any(|p| p.target_dir().is_some());
        let per_entry_dst_id = if has_dynamic {
            previews
                .iter()
                .map(|p| p.target_dir().map(|d| intern(Path::new(d))))
                .collect()
        } else {
            Vec::new()
        };

        Self {
            canonical_for_dir_id,
            target_override_id,
            per_entry_dst_id,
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
    fn dst_id(&self, entry_idx: usize, dir_id: u32) -> u32 {
        self.per_entry_dst_id
            .get(entry_idx)
            .copied()
            .flatten()
            .or(self.target_override_id)
            .unwrap_or_else(|| self.src_id(dir_id))
    }
}

/// Per-directory occupancy tables indexed by canonical `dir_id` for zero-allocation `&str` lookups.
struct DirOccupancy {
    fixed_occupants: Vec<HashSet<String>>,
    vacating_sources: Vec<HashSet<String>>,
    disk_existing: Vec<HashSet<String>>,
    check_disk: bool,
}

impl DirOccupancy {
    fn new(dir_count: usize, check_disk: bool) -> Self {
        Self {
            fixed_occupants: vec![HashSet::new(); dir_count],
            vacating_sources: vec![HashSet::new(); dir_count],
            disk_existing: if check_disk {
                vec![HashSet::new(); dir_count]
            } else {
                Vec::new()
            },
            check_disk,
        }
    }

    fn insert_fixed(&mut self, dir_id: u32, name_key: String) {
        if let Some(set) = self.fixed_occupants.get_mut(dir_id as usize) {
            set.insert(name_key);
        }
    }

    fn insert_vacating(&mut self, dir_id: u32, name_key: String) {
        if let Some(set) = self.vacating_sources.get_mut(dir_id as usize) {
            set.insert(name_key);
        }
    }

    /// Marks an entry's source as no longer vacating (e.g. when skipped/conflicted) and
    /// moves it to `fixed_occupants` so later items cannot claim its occupied path.
    fn revoke_vacating(&mut self, dir_id: u32, name_key: &str) {
        if let Some(vac) = self.vacating_sources.get_mut(dir_id as usize) {
            vac.remove(name_key);
        }
        self.insert_fixed(dir_id, name_key.to_string());
    }

    #[inline]
    fn is_occupied(&self, dir_id: u32, name_key: &str) -> bool {
        let idx = dir_id as usize;
        if self
            .fixed_occupants
            .get(idx)
            .is_some_and(|set| set.contains(name_key))
        {
            return true;
        }
        if !self.check_disk {
            return false;
        }
        let exists_on_disk = self
            .disk_existing
            .get(idx)
            .is_some_and(|set| set.contains(name_key));
        let vacated = self
            .vacating_sources
            .get(idx)
            .is_some_and(|set| set.contains(name_key));
        exists_on_disk && !vacated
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

fn prepare_candidates(
    entries: &[FileEntry],
    previews: &mut [PreviewResult],
    dir_map: &CompactDirMap,
    mode: BatchMode,
    opts: &CollisionOptions,
    occupancy: &mut DirOccupancy,
    dirs_to_scan: &mut [bool],
) {
    for (idx, (entry, prev)) in entries.iter().zip(previews.iter_mut()).enumerate() {
        let src_dir_id = dir_map.src_id(entry.dir_id);
        let dst_dir_id = dir_map.dst_id(idx, entry.dir_id);

        if !entry.is_enabled() {
            reset_to_unchanged(prev);
            occupancy.insert_fixed(src_dir_id, normalize_name_key(&entry.name));
            continue;
        }

        let is_path_active =
            prev.new_name.is_some() || (mode != BatchMode::Rename && src_dir_id != dst_dir_id);
        if !is_path_active {
            if prev.has_timestamp_change() {
                prev.status = RowStatus::Ready;
                prev.error = ErrorCode::None;
            } else {
                prev.status = RowStatus::Unchanged;
                prev.error = ErrorCode::None;
            }
            occupancy.insert_fixed(src_dir_id, normalize_name_key(&entry.name));
            continue;
        }

        if prev.new_name.is_none() {
            prev.new_name = Some(entry.name.clone());
        }

        if !apply_sanitization_and_validate(entry, prev, mode, opts) {
            occupancy.insert_fixed(src_dir_id, normalize_name_key(&entry.name));
            continue;
        }

        prev.status = RowStatus::Ready;
        prev.error = ErrorCode::None;

        if occupancy.check_disk {
            if mode != BatchMode::Copy {
                occupancy.insert_vacating(src_dir_id, normalize_name_key(&entry.name));
            }
            if let Some(slot) = dirs_to_scan.get_mut(dst_dir_id as usize) {
                *slot = true;
            }
        }
    }
}

fn reset_to_unchanged(prev: &mut PreviewResult) {
    prev.new_name = None;
    prev.status = RowStatus::Unchanged;
    prev.error = ErrorCode::None;
}

/// Applies optional illegal-character sanitization and validates the resulting filename.
/// Returns `true` if the row stays active and valid; `false` if unchanged or invalid.
fn apply_sanitization_and_validate(
    entry: &FileEntry,
    prev: &mut PreviewResult,
    mode: BatchMode,
    opts: &CollisionOptions,
) -> bool {
    if opts.illegal_char_policy != IllegalCharPolicy::Fail
        && let Some(cur_name) = prev.new_name.as_deref()
        && let Some(cleaned) = sanitize_illegal_chars(
            cur_name,
            opts.illegal_char_policy,
            &opts.illegal_char_replacement,
        )
    {
        if cleaned.as_str() == &*entry.name && mode == BatchMode::Rename {
            reset_to_unchanged(prev);
            return false;
        }
        prev.new_name = Some(cleaned.into_boxed_str());
    }

    let effective_name = prev.new_name.as_deref().unwrap_or(&entry.name);
    let err = validate_filename(effective_name);
    if err != ErrorCode::None {
        prev.status = RowStatus::InvalidName;
        prev.error = err;
        return false;
    }
    true
}

fn scan_target_dirs(
    paths: &[PathBuf],
    dirs_to_scan: &[bool],
    disk_existing: &mut [HashSet<String>],
) {
    for ((path, &should_scan), set) in paths
        .iter()
        .zip(dirs_to_scan.iter())
        .zip(disk_existing.iter_mut())
    {
        if !should_scan {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(path) else {
            continue;
        };
        for dir_entry in read_dir.flatten() {
            if let Some(name) = dir_entry.file_name().to_str() {
                set.insert(normalize_name_key(name));
            }
        }
    }
}

fn resolve_conflicts(
    entries: &[FileEntry],
    previews: &mut [PreviewResult],
    dir_map: &CompactDirMap,
    mode: BatchMode,
    policy: ConflictPolicy,
    opts: &CollisionOptions,
    occupancy: &mut DirOccupancy,
) {
    let mut claimed: HashMap<(u32, String), usize> = HashMap::with_capacity(entries.len());
    let mut stalled_queue: VecDeque<usize> = VecDeque::new();

    for idx in 0..entries.len() {
        let Some(entry) = entries.get(idx) else {
            continue;
        };
        let Some(status) = previews.get(idx).map(|p| p.status) else {
            continue;
        };
        if status != RowStatus::Ready {
            continue;
        }

        let dst_dir_id = dir_map.dst_id(idx, entry.dir_id);
        let is_in_place_ts = previews.get(idx).is_some_and(|p| {
            p.new_name.is_none()
                && p.has_timestamp_change()
                && dst_dir_id == dir_map.src_id(entry.dir_id)
        });
        if is_in_place_ts {
            continue;
        }
        let candidate = previews
            .get(idx)
            .and_then(|p| p.new_name.as_deref())
            .unwrap_or(&entry.name);
        let name_key = normalize_name_key(candidate);

        let disk_hit = occupancy.is_occupied(dst_dir_id, &name_key);
        let full_key = (dst_dir_id, name_key);
        let intra_hit = claimed.get(&full_key).copied();

        if intra_hit.is_none() && !disk_hit {
            claimed.insert(full_key, idx);
            continue;
        }

        apply_conflict_policy(
            idx,
            entry,
            dst_dir_id,
            intra_hit,
            policy,
            opts,
            previews,
            occupancy,
            &mut claimed,
            &mut stalled_queue,
        );
    }

    if mode != BatchMode::Copy {
        propagate_stalled_sources(
            entries,
            previews,
            dir_map,
            policy,
            occupancy,
            &mut claimed,
            &mut stalled_queue,
        );
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal conflict-policy dispatch keeping resolve_conflicts flat and readable"
)]
fn apply_conflict_policy(
    idx: usize,
    entry: &FileEntry,
    dst_dir_id: u32,
    intra_hit: Option<usize>,
    policy: ConflictPolicy,
    opts: &CollisionOptions,
    previews: &mut [PreviewResult],
    occupancy: &DirOccupancy,
    claimed: &mut HashMap<(u32, String), usize>,
    stalled_queue: &mut VecDeque<usize>,
) {
    match policy {
        ConflictPolicy::Fail => {
            if let Some(first_idx) = intra_hit {
                if let Some(first_prev) = previews.get_mut(first_idx) {
                    first_prev.status = RowStatus::ConflictIntra;
                    first_prev.error = ErrorCode::IntraBatchCollision;
                }
                stalled_queue.push_back(first_idx);
                if let Some(cur_prev) = previews.get_mut(idx) {
                    cur_prev.status = RowStatus::ConflictIntra;
                    cur_prev.error = ErrorCode::IntraBatchCollision;
                }
            } else if let Some(cur_prev) = previews.get_mut(idx) {
                cur_prev.status = RowStatus::ConflictDisk;
                cur_prev.error = ErrorCode::DiskCollision;
            }
            stalled_queue.push_back(idx);
        }
        ConflictPolicy::Ignore => {
            if let Some(cur_prev) = previews.get_mut(idx) {
                cur_prev.new_name = None;
                cur_prev.status = RowStatus::Skipped;
                cur_prev.error = if intra_hit.is_some() {
                    ErrorCode::IntraBatchCollision
                } else {
                    ErrorCode::DiskCollision
                };
            }
            stalled_queue.push_back(idx);
        }
        ConflictPolicy::AppendNumber => {
            let candidate_owned = previews
                .get(idx)
                .and_then(|p| p.new_name.as_deref())
                .unwrap_or(&entry.name)
                .to_string();
            let (stem, ext) = split_stem_ext(&candidate_owned, entry.is_dir());
            resolve_with_number_suffix(
                idx, stem, ext, dst_dir_id, opts, previews, occupancy, claimed,
            );
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal AppendNumber suffix search helper"
)]
fn resolve_with_number_suffix(
    idx: usize,
    stem: &str,
    ext: &str,
    dst_dir_id: u32,
    opts: &CollisionOptions,
    previews: &mut [PreviewResult],
    occupancy: &DirOccupancy,
    claimed: &mut HashMap<(u32, String), usize>,
) {
    let mut counter: usize = opts.conflict_start.max(1);
    loop {
        let alt = format_conflict_name(stem, ext, counter, opts);
        let alt_key = normalize_name_key(&alt);
        let disk_taken = occupancy.is_occupied(dst_dir_id, &alt_key);
        let alt_full = (dst_dir_id, alt_key);
        if disk_taken || claimed.contains_key(&alt_full) {
            counter = counter.saturating_add(1);
            continue;
        }
        let valid_err = validate_filename(&alt);
        if let Some(prev) = previews.get_mut(idx) {
            if valid_err == ErrorCode::None {
                claimed.insert(alt_full, idx);
                prev.new_name = Some(alt.into_boxed_str());
                prev.status = RowStatus::AutoResolved;
                prev.error = ErrorCode::None;
            } else {
                prev.status = RowStatus::InvalidName;
                prev.error = valid_err;
            }
        }
        break;
    }
}

/// When an entry does not execute (skipped under `Ignore` or blocked under `Fail`), its source
/// path is NOT vacated on disk. Any other entry that targeted that path must be invalidated too.
fn propagate_stalled_sources(
    entries: &[FileEntry],
    previews: &mut [PreviewResult],
    dir_map: &CompactDirMap,
    policy: ConflictPolicy,
    occupancy: &mut DirOccupancy,
    claimed: &mut HashMap<(u32, String), usize>,
    stalled_queue: &mut VecDeque<usize>,
) {
    let mut handled: HashSet<usize> = HashSet::new();
    while let Some(stalled_idx) = stalled_queue.pop_front() {
        if !handled.insert(stalled_idx) {
            continue;
        }
        let Some(stalled_entry) = entries.get(stalled_idx) else {
            continue;
        };
        let src_dir_id = dir_map.src_id(stalled_entry.dir_id);
        let src_name_key = normalize_name_key(&stalled_entry.name);
        occupancy.revoke_vacating(src_dir_id, &src_name_key);

        let Some(&blocker_idx) = claimed.get(&(src_dir_id, src_name_key.clone())) else {
            continue;
        };
        if blocker_idx == stalled_idx {
            continue;
        }
        claimed.remove(&(src_dir_id, src_name_key));
        if let Some(prev) = previews.get_mut(blocker_idx)
            && prev.status.is_actionable()
        {
            match policy {
                ConflictPolicy::Ignore => {
                    prev.new_name = None;
                    prev.status = RowStatus::Skipped;
                    prev.error = ErrorCode::DiskCollision;
                }
                ConflictPolicy::Fail => {
                    prev.status = RowStatus::ConflictDisk;
                    prev.error = ErrorCode::DiskCollision;
                }
                ConflictPolicy::AppendNumber => {}
            }
            stalled_queue.push_back(blocker_idx);
        }
    }
}

fn aggregate_stats(entries: &[FileEntry], previews: &[PreviewResult]) -> PreviewStats {
    let mut stats = PreviewStats {
        total: entries.len(),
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
