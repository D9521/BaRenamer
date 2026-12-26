//! Compact table backing store: filtering, selection, mutations, overrides, and disk refresh.

use super::inspector::{format_size, format_timestamp};
use super::sort::{
    compare_entry_indices, parse_extension_filter, precompute_matching_dirs, reorder_by_permutation,
};
use crate::ui_bridge::worker::PreviewInputSnapshot;
use barenamer::core::list_ops::{
    PatternMatchMode, batch_check_by_pattern, entry_in_path_keys, normalize_path_keys,
    reverse_order, shuffle_order, time_shuffle_seed,
};
use barenamer::core::model::{
    DirPool, FileEntry, PreviewResult, RowStatus, SortColumn, SortDirection, StatusFilter,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Backing compact store shared between the UI controller and `PreviewTableModel`.
pub struct TableStore {
    pub dirs: DirPool,
    pub entries: Vec<FileEntry>,
    pub previews: Vec<PreviewResult>,
    pub visible_indices: Vec<u32>,
    pub filter_lower: String,
    pub status_filter: StatusFilter,
    pub sort_col: SortColumn,
    pub sort_dir: SortDirection,
    pub natural_sort: bool,
    pub selected_entry_id: Option<u32>,
    pub manual_overrides: HashMap<u32, String>,
    cached_snapshot: RefCell<Option<Arc<PreviewInputSnapshot>>>,
}

impl Default for TableStore {
    fn default() -> Self {
        Self {
            dirs: DirPool::new(),
            entries: Vec::new(),
            previews: Vec::new(),
            visible_indices: Vec::new(),
            filter_lower: String::new(),
            status_filter: StatusFilter::All,
            sort_col: SortColumn::OriginalOrder,
            sort_dir: SortDirection::Asc,
            natural_sort: true,
            selected_entry_id: None,
            manual_overrides: HashMap::new(),
            cached_snapshot: RefCell::new(None),
        }
    }
}

impl TableStore {
    pub fn with_natural_sort(natural_sort: bool) -> Self {
        Self {
            natural_sort,
            ..Self::default()
        }
    }

    /// Drops the cached `Arc` snapshot after any mutation to `entries`, `dirs`, or `manual_overrides`.
    pub fn invalidate_snapshot(&self) {
        *self.cached_snapshot.borrow_mut() = None;
    }

    /// Returns a shared immutable snapshot for background preview jobs, reusing the existing `Arc`
    /// across rapid method edits without deep-cloning 50k entries on the UI thread.
    pub fn preview_snapshot(&self) -> Arc<PreviewInputSnapshot> {
        if let Some(existing) = self.cached_snapshot.borrow().as_ref() {
            return Arc::clone(existing);
        }
        let snap = Arc::new(PreviewInputSnapshot {
            entries: self.entries.clone(),
            dirs: self.dirs.clone(),
            manual_overrides: self.manual_overrides.clone(),
        });
        *self.cached_snapshot.borrow_mut() = Some(Arc::clone(&snap));
        snap
    }

    /// Recomputes `visible_indices` based on filter text, quick status filter, and sort settings.
    pub fn rebuild_view_indices(&mut self) {
        self.visible_indices.clear();
        let ext_filters = parse_extension_filter(&self.filter_lower);
        let dir_hits = if ext_filters.is_empty() && !self.filter_lower.is_empty() {
            precompute_matching_dirs(&self.dirs, &self.filter_lower)
        } else {
            Vec::new()
        };

        for (i, entry) in self.entries.iter().enumerate() {
            let prev = self.previews.get(i);
            if !self.matches_filters(entry, prev, &ext_filters, &dir_hits) {
                continue;
            }
            if let Ok(idx_u32) = u32::try_from(i) {
                self.visible_indices.push(idx_u32);
            }
        }

        if self.sort_col != SortColumn::OriginalOrder {
            let entries = &self.entries;
            let previews = &self.previews;
            let dirs = &self.dirs;
            let col = self.sort_col;
            let asc = self.sort_dir == SortDirection::Asc;
            let natural = self.natural_sort;

            self.visible_indices.sort_unstable_by(|&a_idx, &b_idx| {
                let ord = compare_entry_indices(
                    a_idx as usize,
                    b_idx as usize,
                    entries,
                    previews,
                    dirs,
                    col,
                    natural,
                );
                if asc { ord } else { ord.reverse() }
            });
        }
    }

    fn matches_filters(
        &self,
        entry: &FileEntry,
        prev: Option<&PreviewResult>,
        ext_filters: &[&str],
        dir_hits: &[bool],
    ) -> bool {
        let status = prev.map_or(RowStatus::Unchanged, |p| p.status);
        match self.status_filter {
            StatusFilter::ChangedOnly if !status.is_actionable() => return false,
            StatusFilter::IssuesOnly if !status.is_error() => return false,
            StatusFilter::All | StatusFilter::ChangedOnly | StatusFilter::IssuesOnly => {}
        }

        if !ext_filters.is_empty() {
            return !entry.is_dir()
                && ext_filters
                    .iter()
                    .any(|ext| entry.ext().eq_ignore_ascii_case(ext));
        }

        if self.filter_lower.is_empty() {
            return true;
        }
        if dir_hits
            .get(entry.dir_id as usize)
            .copied()
            .unwrap_or(false)
        {
            return true;
        }
        let name_hit = contains_lowercase(&entry.name, &self.filter_lower);
        let new_hit = prev
            .and_then(|p| p.new_name.as_deref())
            .is_some_and(|n| contains_lowercase(n, &self.filter_lower));
        name_hit || new_hit
    }

    /// Returns the visual row index corresponding to `selected_entry_id`, if currently visible.
    pub fn selected_visual_row(&self) -> Option<usize> {
        let sel_id = self.selected_entry_id?;
        self.visible_indices.iter().position(|&idx| {
            self.entries
                .get(idx as usize)
                .is_some_and(|e| e.id == sel_id)
        })
    }

    /// Selects the entry at `visual_row`.
    pub fn select_visual_row(&mut self, visual_row: usize) {
        self.selected_entry_id = self
            .visible_indices
            .get(visual_row)
            .and_then(|&idx| self.entries.get(idx as usize))
            .map(|e| e.id);
    }

    /// Removes the currently selected entry from the batch list. Returns `true` if removed.
    pub fn remove_selected(&mut self) -> bool {
        let Some(vis) = self.selected_visual_row() else {
            return false;
        };
        let Some(&raw_idx) = self.visible_indices.get(vis) else {
            return false;
        };
        let entry_idx = raw_idx as usize;
        if entry_idx >= self.entries.len() {
            return false;
        }
        let removed_entry = self.entries.remove(entry_idx);
        self.manual_overrides.remove(&removed_entry.id);
        if entry_idx < self.previews.len() {
            self.previews.remove(entry_idx);
        }
        self.invalidate_snapshot();
        self.rebuild_view_indices();
        // Keep selection on neighboring row for rapid consecutive Delete presses.
        if self.visible_indices.is_empty() {
            self.selected_entry_id = None;
        } else {
            let next_vis = vis.min(self.visible_indices.len() - 1);
            self.select_visual_row(next_vis);
        }
        true
    }

    /// Removes all ENABLED entries whose preview status is `Unchanged` (preserves disabled rows).
    /// Returns count removed.
    pub fn remove_unchanged(&mut self) -> usize {
        self.retain_entries_mut(|entry, prev, _| {
            !(entry.is_enabled() && prev.status == RowStatus::Unchanged)
        })
    }

    /// Moves the currently selected item up (`delta = -1`) or down (`delta = 1`) in manual order.
    /// If the table is currently sorted visually without active filters, materializes the current
    /// visual order first so the row moves by exactly 1 visual row.
    pub fn move_selected(&mut self, delta: isize) -> bool {
        let Some(vis) = self.selected_visual_row() else {
            return false;
        };
        let Some(target_vis) = vis.checked_add_signed(delta) else {
            return false;
        };
        if target_vis >= self.visible_indices.len() {
            return false;
        }

        if self.sort_col != SortColumn::OriginalOrder
            && self.visible_indices.len() == self.entries.len()
        {
            let order: Vec<usize> = self.visible_indices.iter().map(|&i| i as usize).collect();
            reorder_by_permutation(&mut self.entries, &mut self.previews, &order);
            self.swap_entry_pair(vis, target_vis);
        } else {
            let (Some(&a_raw), Some(&b_raw)) = (
                self.visible_indices.get(vis),
                self.visible_indices.get(target_vis),
            ) else {
                return false;
            };
            if !self.swap_entry_pair(a_raw as usize, b_raw as usize) {
                return false;
            }
        }
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
        true
    }

    fn swap_entry_pair(&mut self, a: usize, b: usize) -> bool {
        if a >= self.entries.len() || b >= self.entries.len() {
            return false;
        }
        self.entries.swap(a, b);
        if a < self.previews.len() && b < self.previews.len() {
            self.previews.swap(a, b);
        }
        self.invalidate_snapshot();
        true
    }

    /// Returns the full filesystem path of the currently selected entry (for Reveal in Explorer).
    pub fn selected_full_path(&self) -> Option<PathBuf> {
        let vis = self.selected_visual_row()?;
        let idx = *self.visible_indices.get(vis)? as usize;
        let entry = self.entries.get(idx)?;
        Some(entry.full_path(&self.dirs))
    }

    /// Returns full untruncated details `(orig, new, dir, size_time)` for the inspector bar.
    pub fn selected_inspector_details(&self) -> Option<(String, String, String, String)> {
        let vis = self.selected_visual_row()?;
        let idx = *self.visible_indices.get(vis)? as usize;
        let entry = self.entries.get(idx)?;
        let prev = self.previews.get(idx);
        let orig = entry.name.to_string();
        let new = prev
            .and_then(|p| p.new_name.as_deref())
            .unwrap_or(&entry.name)
            .to_string();
        let orig_dir = self
            .dirs
            .get(entry.dir_id)
            .map_or_default(|p| p.to_string_lossy().into_owned());
        let dir = prev.and_then(PreviewResult::target_dir).map_or_else(
            || orig_dir.clone(),
            |dyn_dir| format!("{orig_dir}  →  {dyn_dir}"),
        );
        let mut meta = if entry.is_dir() {
            format!("資料夾 · 修改 {}", format_timestamp(entry.modified_secs))
        } else {
            format!(
                "{} · 修改 {}",
                format_size(entry.size),
                format_timestamp(entry.modified_secs)
            )
        };
        if let Some(new_m) = prev.and_then(PreviewResult::new_modified_secs) {
            meta.push_str(" → ");
            meta.push_str(&format_timestamp(new_m));
        }
        if let Some(new_c) = prev.and_then(PreviewResult::new_created_secs) {
            meta.push_str(" · 建立→");
            meta.push_str(&format_timestamp(new_c));
        }
        Some((orig, new, dir, meta))
    }

    /// Releases all vectors and shrinks backing allocations back to zero.
    pub fn clear_and_shrink(&mut self) {
        self.invalidate_snapshot();
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.previews.clear();
        self.previews.shrink_to_fit();
        self.visible_indices.clear();
        self.visible_indices.shrink_to_fit();
        self.dirs.clear_and_shrink();
        self.selected_entry_id = None;
        self.manual_overrides.clear();
        self.manual_overrides.shrink_to_fit();
    }

    /// Reorders `entries` (and `previews` in lockstep) when sorting by intrinsic columns
    /// (`Name`, `Modified`, `Size`, `Directory`) so `<Inc Nr>` numbering matches visual sort order.
    pub fn apply_sort_to_entries(&mut self) -> bool {
        if !matches!(
            self.sort_col,
            SortColumn::Name | SortColumn::Modified | SortColumn::Size | SortColumn::Directory
        ) || self.entries.len() < 2
        {
            return false;
        }
        let col = self.sort_col;
        let asc = self.sort_dir == SortDirection::Asc;
        let natural = self.natural_sort;
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by(|&ai, &bi| {
            let ord = compare_entry_indices(
                ai,
                bi,
                &self.entries,
                &self.previews,
                &self.dirs,
                col,
                natural,
            );
            if asc { ord } else { ord.reverse() }
        });

        reorder_by_permutation(&mut self.entries, &mut self.previews, &order);
        self.invalidate_snapshot();
        true
    }

    /// Moves visual row selection by `delta` (`-1` = up, `+1` = down). Returns `(old_vis, new_vis)`.
    pub fn move_selection_delta(&mut self, delta: isize) -> Option<(Option<usize>, usize)> {
        if self.visible_indices.is_empty() {
            return None;
        }
        let max_vis = self.visible_indices.len() - 1;
        let prev = self.selected_visual_row();
        let next = match prev {
            Some(cur) if delta < 0 => cur.saturating_sub(delta.unsigned_abs()),
            Some(cur) => cur.saturating_add(delta.unsigned_abs()).min(max_vis),
            None if delta < 0 => max_vis,
            None => 0,
        };
        self.select_visual_row(next);
        Some((prev, next))
    }

    /// Returns the currently selected entry's lowercase extension (empty if dir or no ext).
    pub fn selected_extension(&self) -> Option<String> {
        let vis = self.selected_visual_row()?;
        let idx = *self.visible_indices.get(vis)? as usize;
        let entry = self.entries.get(idx)?;
        if entry.is_dir() || entry.ext().is_empty() {
            return None;
        }
        Some(entry.ext().to_lowercase())
    }

    /// Keeps only entries matching lowercase `ext` (removing all others). Returns removed count.
    pub fn keep_only_extension(&mut self, ext_lower: &str) -> usize {
        self.retain_entries_mut(|entry, _, _| {
            !entry.is_dir() && entry.ext().eq_ignore_ascii_case(ext_lower)
        })
    }

    /// Removes all entries matching lowercase `ext`. Returns removed count.
    pub fn exclude_extension(&mut self, ext_lower: &str) -> usize {
        self.retain_entries_mut(|entry, _, _| {
            entry.is_dir() || !entry.ext().eq_ignore_ascii_case(ext_lower)
        })
    }

    /// Enables or disables entries matching `pattern` (Plain/Wildcard/Regex).
    pub fn batch_check_pattern(
        &mut self,
        pattern: &str,
        mode: i32,
        case_sensitive: bool,
        enable: bool,
    ) -> Result<usize, String> {
        let res = batch_check_by_pattern(
            &mut self.entries,
            pattern,
            PatternMatchMode::from_int(mode),
            case_sensitive,
            enable,
        );
        if res.is_ok() {
            self.invalidate_snapshot();
        }
        res
    }

    /// Reverses the underlying entry list order and resets sort to `OriginalOrder`.
    pub fn reverse_entries(&mut self) {
        reverse_order(&mut self.entries, &mut self.previews);
        self.invalidate_snapshot();
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
    }

    /// Randomly shuffles the underlying entry list order and resets sort to `OriginalOrder`.
    pub fn shuffle_entries(&mut self) {
        shuffle_order(&mut self.entries, &mut self.previews, time_shuffle_seed());
        self.invalidate_snapshot();
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
    }

    /// Retains ONLY entries whose full path matches one of `failed_src_paths`. Returns remaining count.
    pub fn keep_only_failed_paths(&mut self, failed_src_paths: &[PathBuf]) -> usize {
        let keys = normalize_path_keys(failed_src_paths.iter().map(PathBuf::as_path));
        self.filter_lower.clear();
        self.status_filter = StatusFilter::All;
        let _ = self.retain_entries_mut(|entry, _, dirs| entry_in_path_keys(entry, dirs, &keys));
        for entry in &mut self.entries {
            entry.set_enabled(true);
        }
        self.entries.len()
    }

    fn retain_entries_mut<F>(&mut self, mut keep: F) -> usize
    where
        F: FnMut(&mut FileEntry, &PreviewResult, &DirPool) -> bool,
    {
        let before = self.entries.len();
        let old_entries = std::mem::take(&mut self.entries);
        let mut old_previews = std::mem::take(&mut self.previews).into_iter();
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);

        for mut entry in old_entries {
            let prev = old_previews.next().unwrap_or_default();
            if keep(&mut entry, &prev, &self.dirs) {
                keep_entries.push(entry);
                keep_previews.push(prev);
            } else {
                self.manual_overrides.remove(&entry.id);
            }
        }
        self.entries = keep_entries;
        self.previews = keep_previews;
        self.invalidate_snapshot();
        let removed = before - self.entries.len();
        self.rebuild_view_indices();
        if self.selected_visual_row().is_none() {
            self.selected_entry_id = None;
        }
        removed
    }

    /// Returns up to `max_items` most common file extensions `(dot_ext, count)` in the list.
    pub fn top_extensions(&self, max_items: usize) -> Vec<(String, usize)> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for entry in &self.entries {
            if !entry.is_dir() && !entry.ext().is_empty() {
                *counts.entry(entry.ext().to_lowercase()).or_insert(0) += 1;
            }
        }
        let mut list: Vec<(String, usize)> = counts
            .into_iter()
            .map(|(e, c)| (format!(".{e}"), c))
            .collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        list.truncate(max_items);
        list
    }

    /// Applies background disk-metadata refresh results, pruning entries missing on disk.
    /// Entries added after the snapshot was taken (not in `updates`) are preserved untouched.
    pub fn apply_disk_refresh(
        &mut self,
        updates: &HashMap<u32, Option<(u64, i64, i64)>>,
    ) -> (usize, usize) {
        let mut refreshed_count = 0usize;
        let removed = self.retain_entries_mut(|entry, _, _| {
            let Some(result) = updates.get(&entry.id) else {
                return true;
            };
            let Some(&(size, modified_secs, created_secs)) = result.as_ref() else {
                return false;
            };
            entry.size = size;
            entry.modified_secs = modified_secs;
            entry.created_secs = created_secs;
            refreshed_count += 1;
            true
        });
        (refreshed_count, removed)
    }

    /// Drops rebuildable snapshot cache and shrinks empty override map during idle/minimize.
    pub fn shrink_idle_caches(&mut self) {
        self.invalidate_snapshot();
        if self.manual_overrides.is_empty() {
            self.manual_overrides.shrink_to_fit();
        }
    }

    /// Sets or clears a per-row manual filename override on the currently selected entry.
    pub fn set_selected_manual_override(&mut self, custom_name: Option<&str>) -> bool {
        let Some(sel_id) = self.selected_entry_id else {
            return false;
        };
        if let Some(trimmed) = custom_name.map(str::trim).filter(|s| !s.is_empty()) {
            self.manual_overrides.insert(sel_id, trimmed.to_string());
        } else {
            self.manual_overrides.remove(&sel_id);
            if self.manual_overrides.is_empty() {
                self.manual_overrides.shrink_to_fit();
            }
        }
        self.invalidate_snapshot();
        true
    }

    pub fn selected_has_manual_override(&self) -> bool {
        self.selected_entry_id
            .is_some_and(|id| self.manual_overrides.contains_key(&id))
    }
}

fn contains_lowercase(haystack: &str, needle_lower: &str) -> bool {
    if haystack.is_ascii() {
        haystack.to_ascii_lowercase().contains(needle_lower)
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}
