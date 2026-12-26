//! Candidate preparation, conflict resolution policies, stalled-source propagation, and stats.

use super::CollisionOptions;
use super::occupancy::{CompactDirMap, DirOccupancy};
use super::validate::{
    format_conflict_name, normalize_name_key, sanitize_illegal_chars, validate_filename,
};
use crate::core::config::IllegalCharPolicy;
use crate::core::model::{
    BatchMode, ConflictPolicy, ErrorCode, FileEntry, PreviewResult, PreviewStats, RowStatus,
    split_stem_ext,
};
use std::collections::{HashMap, HashSet, VecDeque};

const MAX_SUFFIX_ATTEMPTS: usize = 100_000;

pub(super) fn prepare_candidates(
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
            mark_non_path_row(prev);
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

fn mark_non_path_row(prev: &mut PreviewResult) {
    prev.status = if prev.has_timestamp_change() {
        RowStatus::Ready
    } else {
        RowStatus::Unchanged
    };
    prev.error = ErrorCode::None;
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

struct ConflictResolver<'a> {
    entries: &'a [FileEntry],
    previews: &'a mut [PreviewResult],
    dir_map: &'a CompactDirMap,
    policy: ConflictPolicy,
    opts: &'a CollisionOptions,
    occupancy: &'a mut DirOccupancy,
    claimed: HashMap<(u32, String), usize>,
    suffix_cursors: HashMap<(u32, String, String), usize>,
    stalled_queue: VecDeque<usize>,
}

pub(super) fn resolve_conflicts(
    entries: &[FileEntry],
    previews: &mut [PreviewResult],
    dir_map: &CompactDirMap,
    mode: BatchMode,
    policy: ConflictPolicy,
    opts: &CollisionOptions,
    occupancy: &mut DirOccupancy,
) {
    let mut resolver = ConflictResolver {
        entries,
        previews,
        dir_map,
        policy,
        opts,
        occupancy,
        claimed: HashMap::with_capacity(entries.len()),
        suffix_cursors: HashMap::new(),
        stalled_queue: VecDeque::new(),
    };

    for idx in 0..entries.len() {
        resolver.resolve_entry(idx);
    }

    if mode != BatchMode::Copy {
        resolver.propagate_stalled_sources();
    }
}

impl ConflictResolver<'_> {
    fn resolve_entry(&mut self, idx: usize) {
        let Some(entry) = self.entries.get(idx) else {
            return;
        };
        let Some(prev) = self.previews.get(idx) else {
            return;
        };
        if prev.status != RowStatus::Ready {
            return;
        }

        let dst_dir_id = self.dir_map.dst_id(idx, entry.dir_id);
        let is_in_place_ts = prev.new_name.is_none()
            && prev.has_timestamp_change()
            && dst_dir_id == self.dir_map.src_id(entry.dir_id);
        if is_in_place_ts {
            return;
        }

        let candidate = prev.new_name.as_deref().unwrap_or(&entry.name);
        let name_key = normalize_name_key(candidate);
        let disk_hit = self.occupancy.is_occupied(dst_dir_id, &name_key);
        let full_key = (dst_dir_id, name_key);
        let intra_hit = self.claimed.get(&full_key).copied();

        if intra_hit.is_none() && !disk_hit {
            self.claimed.insert(full_key, idx);
            return;
        }
        self.apply_conflict_policy(idx, entry, dst_dir_id, intra_hit);
    }

    fn apply_conflict_policy(
        &mut self,
        idx: usize,
        entry: &FileEntry,
        dst_dir_id: u32,
        intra_hit: Option<usize>,
    ) {
        match self.policy {
            ConflictPolicy::Fail => self.mark_conflict_fail(idx, intra_hit),
            ConflictPolicy::Ignore => self.mark_conflict_ignored(idx, intra_hit.is_some()),
            ConflictPolicy::AppendNumber => {
                let candidate = self
                    .previews
                    .get(idx)
                    .and_then(|p| p.new_name.as_deref())
                    .unwrap_or(&entry.name)
                    .to_string();
                let (stem, ext) = split_stem_ext(&candidate, entry.is_dir());
                self.resolve_with_number_suffix(idx, stem, ext, dst_dir_id);
            }
        }
    }

    fn mark_conflict_fail(&mut self, idx: usize, intra_hit: Option<usize>) {
        if let Some(first_idx) = intra_hit {
            set_row_status(
                self.previews.get_mut(first_idx),
                RowStatus::ConflictIntra,
                ErrorCode::IntraBatchCollision,
            );
            self.stalled_queue.push_back(first_idx);
            set_row_status(
                self.previews.get_mut(idx),
                RowStatus::ConflictIntra,
                ErrorCode::IntraBatchCollision,
            );
        } else {
            set_row_status(
                self.previews.get_mut(idx),
                RowStatus::ConflictDisk,
                ErrorCode::DiskCollision,
            );
        }
        self.stalled_queue.push_back(idx);
    }

    fn mark_conflict_ignored(&mut self, idx: usize, is_intra: bool) {
        if let Some(cur_prev) = self.previews.get_mut(idx) {
            cur_prev.new_name = None;
            cur_prev.status = RowStatus::Skipped;
            cur_prev.error = if is_intra {
                ErrorCode::IntraBatchCollision
            } else {
                ErrorCode::DiskCollision
            };
        }
        self.stalled_queue.push_back(idx);
    }

    fn resolve_with_number_suffix(&mut self, idx: usize, stem: &str, ext: &str, dst_dir_id: u32) {
        let cursor_key = (
            dst_dir_id,
            normalize_name_key(stem),
            normalize_name_key(ext),
        );
        let mut counter = self
            .suffix_cursors
            .get(&cursor_key)
            .copied()
            .unwrap_or_else(|| self.opts.conflict_start.max(1));

        for _ in 0..MAX_SUFFIX_ATTEMPTS {
            let alt = format_conflict_name(stem, ext, counter, self.opts);
            let alt_key = normalize_name_key(&alt);
            let disk_taken = self.occupancy.is_occupied(dst_dir_id, &alt_key);
            let alt_full = (dst_dir_id, alt_key);
            if disk_taken || self.claimed.contains_key(&alt_full) {
                let Some(next) = counter.checked_add(1) else {
                    break;
                };
                counter = next;
                continue;
            }
            if let Some(next) = counter.checked_add(1) {
                self.suffix_cursors.insert(cursor_key, next);
            }
            self.commit_suffix_candidate(idx, alt, alt_full);
            return;
        }

        set_row_status(
            self.previews.get_mut(idx),
            RowStatus::ConflictIntra,
            ErrorCode::IntraBatchCollision,
        );
        self.stalled_queue.push_back(idx);
    }

    fn commit_suffix_candidate(&mut self, idx: usize, alt: String, alt_full: (u32, String)) {
        let valid_err = validate_filename(&alt);
        let Some(prev) = self.previews.get_mut(idx) else {
            return;
        };
        if valid_err == ErrorCode::None {
            self.claimed.insert(alt_full, idx);
            prev.new_name = Some(alt.into_boxed_str());
            prev.status = RowStatus::AutoResolved;
            prev.error = ErrorCode::None;
        } else {
            prev.status = RowStatus::InvalidName;
            prev.error = valid_err;
            self.stalled_queue.push_back(idx);
        }
    }

    /// When an entry does not execute (skipped under `Ignore` or blocked under `Fail`), its source
    /// path is NOT vacated on disk. Any other entry that targeted that path must be invalidated too.
    fn propagate_stalled_sources(&mut self) {
        let mut handled: HashSet<usize> = HashSet::new();
        while let Some(stalled_idx) = self.stalled_queue.pop_front() {
            if !handled.insert(stalled_idx) {
                continue;
            }
            let Some(stalled_entry) = self.entries.get(stalled_idx) else {
                continue;
            };
            let src_dir_id = self.dir_map.src_id(stalled_entry.dir_id);
            let src_name_key = normalize_name_key(&stalled_entry.name);
            self.occupancy.revoke_vacating(src_dir_id, &src_name_key);

            let key = (src_dir_id, src_name_key);
            let Some(&blocker_idx) = self.claimed.get(&key) else {
                continue;
            };
            if blocker_idx == stalled_idx {
                continue;
            }
            self.claimed.remove(&key);
            self.invalidate_blocked_entry(blocker_idx);
        }
    }

    fn invalidate_blocked_entry(&mut self, blocker_idx: usize) {
        let Some(prev) = self.previews.get_mut(blocker_idx) else {
            return;
        };
        if !prev.status.is_actionable() {
            return;
        }
        match self.policy {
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
        self.stalled_queue.push_back(blocker_idx);
    }
}

fn set_row_status(prev: Option<&mut PreviewResult>, status: RowStatus, error: ErrorCode) {
    if let Some(p) = prev {
        p.status = status;
        p.error = error;
    }
}

pub(super) fn aggregate_stats(entries: &[FileEntry], previews: &[PreviewResult]) -> PreviewStats {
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
