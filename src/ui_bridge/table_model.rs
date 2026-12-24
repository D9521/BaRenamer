//! Custom `slint::Model` zero-copy viewport projection for 50,000+ rows.
//!
//! Upgraded with natural sort (`img2 < img10`), quick status filtering, row selection,
//! single-row deletion/reordering, and full untruncated row inspection.

use crate::{AppWindow, DiffSpanItem, PreviewRowData};
use barenamer::core::diff::{DiffKind, diff_filenames};
use barenamer::core::list_ops::{
    PatternMatchMode, batch_check_by_pattern, entry_in_path_keys, normalize_path_keys,
    reverse_order, shuffle_order, time_shuffle_seed,
};
use barenamer::core::model::{
    DirPool, FileEntry, PreviewResult, RowStatus, SortColumn, SortDirection, StatusFilter,
    natural_cmp,
};
use chrono::{Local, TimeZone};
use slint::{Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};
use std::any::Any;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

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
        }
    }
}

impl TableStore {
    /// Recomputes `visible_indices` based on filter text, quick status filter, and sort settings.
    pub fn rebuild_view_indices(&mut self) {
        self.visible_indices.clear();
        let ext_filters = parse_extension_filter(&self.filter_lower);

        for (i, entry) in self.entries.iter().enumerate() {
            let prev = self.previews.get(i);
            if !self.matches_filters(entry, prev, &ext_filters) {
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
        let name_hit = entry.name.to_lowercase().contains(&self.filter_lower);
        let new_hit = prev
            .and_then(|p| p.new_name.as_deref())
            .is_some_and(|n| n.to_lowercase().contains(&self.filter_lower));
        let dir_hit = self.dirs.get(entry.dir_id).is_some_and(|d| {
            d.to_string_lossy()
                .to_lowercase()
                .contains(&self.filter_lower)
        });
        name_hit || new_hit || dir_hit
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
        self.retain_entries(|entry, prev| {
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
            self.reorder_by_permutation(&order);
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
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.previews.clear();
        self.previews.shrink_to_fit();
        self.visible_indices.clear();
        self.visible_indices.shrink_to_fit();
        self.dirs.clear_and_shrink();
        self.selected_entry_id = None;
        self.manual_overrides.clear();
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

        self.reorder_by_permutation(&order);
        true
    }

    fn reorder_by_permutation(&mut self, order: &[usize]) {
        let mut opt_entries: Vec<Option<FileEntry>> = std::mem::take(&mut self.entries)
            .into_iter()
            .map(Some)
            .collect();
        let mut opt_previews: Vec<Option<PreviewResult>> = std::mem::take(&mut self.previews)
            .into_iter()
            .map(Some)
            .collect();

        self.entries = Vec::with_capacity(order.len());
        self.previews = Vec::with_capacity(order.len());
        for &idx in order {
            if let Some(entry) = opt_entries.get_mut(idx).and_then(Option::take) {
                self.entries.push(entry);
            }
            if let Some(prev) = opt_previews.get_mut(idx).and_then(Option::take) {
                self.previews.push(prev);
            }
        }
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
        self.retain_entries(|entry, _| {
            !entry.is_dir() && entry.ext().eq_ignore_ascii_case(ext_lower)
        })
    }

    /// Removes all entries matching lowercase `ext`. Returns removed count.
    pub fn exclude_extension(&mut self, ext_lower: &str) -> usize {
        self.retain_entries(|entry, _| {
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
        batch_check_by_pattern(
            &mut self.entries,
            pattern,
            PatternMatchMode::from_int(mode),
            case_sensitive,
            enable,
        )
    }

    /// Reverses the underlying entry list order and resets sort to `OriginalOrder`.
    pub fn reverse_entries(&mut self) {
        reverse_order(&mut self.entries, &mut self.previews);
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
    }

    /// Randomly shuffles the underlying entry list order and resets sort to `OriginalOrder`.
    pub fn shuffle_entries(&mut self) {
        shuffle_order(&mut self.entries, &mut self.previews, time_shuffle_seed());
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
    }

    /// Retains ONLY entries whose full path matches one of `failed_src_paths`. Returns remaining count.
    pub fn keep_only_failed_paths(&mut self, failed_src_paths: &[PathBuf]) -> usize {
        let keys = normalize_path_keys(failed_src_paths.iter().map(PathBuf::as_path));
        let dirs = self.dirs.clone();
        self.filter_lower.clear();
        self.status_filter = StatusFilter::All;
        let _ = self.retain_entries(|entry, _| entry_in_path_keys(entry, &dirs, &keys));
        for entry in &mut self.entries {
            entry.set_enabled(true);
        }
        self.entries.len()
    }

    fn retain_entries<F>(&mut self, mut keep: F) -> usize
    where
        F: FnMut(&FileEntry, &PreviewResult) -> bool,
    {
        let before = self.entries.len();
        let old_entries = std::mem::take(&mut self.entries);
        let old_previews = std::mem::take(&mut self.previews);
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);

        for (i, entry) in old_entries.into_iter().enumerate() {
            let prev = old_previews.get(i).cloned().unwrap_or_default();
            if keep(&entry, &prev) {
                keep_entries.push(entry);
                keep_previews.push(prev);
            } else {
                self.manual_overrides.remove(&entry.id);
            }
        }
        self.entries = keep_entries;
        self.previews = keep_previews;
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

    /// Refreshes disk metadata for all entries, pruning entries that no longer exist on disk.
    /// Returns `(updated_count, removed_missing_count)`.
    pub fn refresh_from_disk(&mut self) -> (usize, usize) {
        let before = self.entries.len();
        let old_entries = std::mem::take(&mut self.entries);
        let old_previews = std::mem::take(&mut self.previews);
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);

        for (i, mut entry) in old_entries.into_iter().enumerate() {
            let full = entry.full_path(&self.dirs);
            let prev = old_previews.get(i).cloned().unwrap_or_default();
            if let Ok(meta) = std::fs::metadata(&full) {
                entry.size = if meta.is_dir() { 0 } else { meta.len() };
                entry.modified_secs = meta
                    .modified()
                    .ok()
                    .and_then(system_time_to_unix_secs)
                    .unwrap_or(entry.modified_secs);
                entry.created_secs = meta
                    .created()
                    .ok()
                    .and_then(system_time_to_unix_secs)
                    .unwrap_or(entry.created_secs);
                keep_entries.push(entry);
                keep_previews.push(prev);
            } else {
                self.manual_overrides.remove(&entry.id);
            }
        }
        let updated = keep_entries.len();
        let removed = before - updated;
        self.entries = keep_entries;
        self.previews = keep_previews;
        self.rebuild_view_indices();
        if self.selected_visual_row().is_none() {
            self.selected_entry_id = None;
        }
        (updated, removed)
    }

    /// Sets or clears a per-row manual filename override on the currently selected entry.
    pub fn set_selected_manual_override(&mut self, custom_name: Option<&str>) -> bool {
        let Some(sel_id) = self.selected_entry_id else {
            return false;
        };
        match custom_name.map(str::trim).filter(|s| !s.is_empty()) {
            Some(trimmed) => {
                self.manual_overrides.insert(sel_id, trimmed.to_string());
            }
            None => {
                self.manual_overrides.remove(&sel_id);
            }
        }
        true
    }

    pub fn selected_has_manual_override(&self) -> bool {
        self.selected_entry_id
            .is_some_and(|id| self.manual_overrides.contains_key(&id))
    }
}

fn parse_extension_filter(filter_lower: &str) -> Vec<&str> {
    if !filter_lower.starts_with('.') || filter_lower.contains([' ', '\\', '/']) {
        return Vec::new();
    }
    filter_lower
        .split(',')
        .map(|s| s.trim().trim_start_matches('.'))
        .filter(|s| !s.is_empty())
        .collect()
}

fn compare_entry_indices(
    a_idx: usize,
    b_idx: usize,
    entries: &[FileEntry],
    previews: &[PreviewResult],
    dirs: &DirPool,
    col: SortColumn,
    natural: bool,
) -> Ordering {
    let (Some(a), Some(b)) = (entries.get(a_idx), entries.get(b_idx)) else {
        return a_idx.cmp(&b_idx);
    };
    match col {
        SortColumn::OriginalOrder => a_idx.cmp(&b_idx),
        SortColumn::Name => cmp_names(&a.name, &b.name, natural),
        SortColumn::NewName => {
            let an = previews
                .get(a_idx)
                .and_then(|p| p.new_name.as_deref())
                .unwrap_or(&a.name);
            let bn = previews
                .get(b_idx)
                .and_then(|p| p.new_name.as_deref())
                .unwrap_or(&b.name);
            cmp_names(an, bn, natural)
        }
        SortColumn::Modified => a.modified_secs.cmp(&b.modified_secs),
        SortColumn::Size => a.size.cmp(&b.size),
        SortColumn::Directory => {
            let ad = dirs.get(a.dir_id).map(|p| p.to_string_lossy());
            let bd = dirs.get(b.dir_id).map(|p| p.to_string_lossy());
            match (ad.as_deref(), bd.as_deref()) {
                (Some(x), Some(y)) => cmp_names(x, y, natural),
                _ => Ordering::Equal,
            }
        }
        SortColumn::Status => {
            let as_code = previews.get(a_idx).map_or(0, |p| p.status as u8);
            let bs_code = previews.get(b_idx).map_or(0, |p| p.status as u8);
            as_code.cmp(&bs_code)
        }
    }
}

fn system_time_to_unix_secs(time: SystemTime) -> Option<i64> {
    let dur = time.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_secs()).ok()
}

/// Custom `slint::Model` projecting visible rows lazily on demand.
pub struct PreviewTableModel {
    store: Rc<RefCell<TableStore>>,
    notify: ModelNotify,
}

impl PreviewTableModel {
    pub fn new(store: Rc<RefCell<TableStore>>) -> Self {
        Self {
            store,
            notify: ModelNotify::default(),
        }
    }

    pub fn notify_reset(&self) {
        self.notify.reset();
    }

    pub fn notify_row_changed(&self, visual_row: usize) {
        self.notify.row_changed(visual_row);
    }
}

impl Model for PreviewTableModel {
    type Data = PreviewRowData;

    fn row_count(&self) -> usize {
        self.store.borrow().visible_indices.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let store = self.store.borrow();
        let entry_idx = *store.visible_indices.get(row)? as usize;
        let entry = store.entries.get(entry_idx)?;
        let prev = store.previews.get(entry_idx);

        let status = prev.map_or(RowStatus::Unchanged, |p| p.status);
        let new_name_ref = prev.and_then(|p| p.new_name.as_deref());
        let has_ts = prev.is_some_and(PreviewResult::has_timestamp_change);
        let dyn_dir = prev.and_then(PreviewResult::target_dir);
        let changed =
            new_name_ref.is_some_and(|n| n != &*entry.name) || has_ts || dyn_dir.is_some();
        let display_new = new_name_ref.unwrap_or(&entry.name);
        let detail_text = prev.map_or("", |p| p.error.label_zh_tw());
        let dir_path = dyn_dir.map_or_else(
            || {
                store
                    .dirs
                    .get(entry.dir_id)
                    .map_or_default(|p| p.to_string_lossy().into_owned())
            },
            |d| format!("→ {d}"),
        );
        let modified_text = prev.and_then(PreviewResult::new_modified_secs).map_or_else(
            || format_timestamp(entry.modified_secs),
            |ts| format!("→ {}", format_timestamp(ts)),
        );

        let manual = store.manual_overrides.contains_key(&entry.id);
        let status_label = if !entry.is_enabled() {
            "已停用"
        } else if manual && status == RowStatus::Ready {
            "手動覆寫"
        } else {
            status.label_zh_tw()
        };

        Some(PreviewRowData {
            enabled: entry.is_enabled(),
            selected: store.selected_entry_id == Some(entry.id),
            orig_name: SharedString::from(&*entry.name),
            new_name: SharedString::from(display_new),
            changed,
            manual_override: manual,
            status_code: i32::from(status as u8),
            status_text: SharedString::from(status_label),
            detail_text: SharedString::from(detail_text),
            modified_text: SharedString::from(modified_text),
            size_text: SharedString::from(if entry.is_dir() {
                "<資料夾>".to_string()
            } else {
                format_size(entry.size)
            }),
            dir_path: SharedString::from(dir_path),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub fn sort_column_from_id(id: i32) -> SortColumn {
    match id {
        1 => SortColumn::Name,
        2 => SortColumn::NewName,
        3 => SortColumn::Modified,
        4 => SortColumn::Size,
        5 => SortColumn::Directory,
        6 => SortColumn::Status,
        _ => SortColumn::OriginalOrder,
    }
}

pub fn status_filter_from_id(id: i32) -> StatusFilter {
    match id {
        1 => StatusFilter::ChangedOnly,
        2 => StatusFilter::IssuesOnly,
        _ => StatusFilter::All,
    }
}

/// Updates status bar properties & selected-row inspector on `AppWindow`.
pub fn apply_stats_to_window(
    window: &AppWindow,
    total: usize,
    visible: usize,
    changed: usize,
    issues: usize,
    elapsed_ms: f64,
    has_methods: bool,
) {
    window.set_stat_total(i32::try_from(total).unwrap_or(i32::MAX));
    window.set_stat_visible(i32::try_from(visible).unwrap_or(i32::MAX));
    window.set_stat_changed(i32::try_from(changed).unwrap_or(i32::MAX));
    window.set_stat_issues(i32::try_from(issues).unwrap_or(i32::MAX));
    window.set_stat_elapsed(SharedString::from(format!("{elapsed_ms:.1} ms")));

    let hint = if total == 0 {
        "拖放檔案或按 Ctrl+O / Ctrl+V 加入檔案"
    } else if !has_methods && changed == 0 {
        "尚未加入重命名規則（左側可點快速範本或「+ 新增規則」）"
    } else if issues > 0 {
        "有衝突或非法檔名，點擊左側「衝突／錯誤」可快速篩選"
    } else if changed == 0 {
        "目前規則未產生檔名變更"
    } else {
        "已就緒，按 Ctrl+Enter 或點擊「開始批處理」"
    };
    window.set_status_hint(SharedString::from(hint));
}

pub fn sync_inspector_to_window(window: &AppWindow, store: &TableStore) {
    if let Some(vis) = store.selected_visual_row()
        && let Some((orig, new, dir, meta)) = store.selected_inspector_details()
    {
        let diff = diff_filenames(&orig, &new);
        let orig_spans: Vec<DiffSpanItem> = diff
            .orig_spans
            .into_iter()
            .map(|s| DiffSpanItem {
                kind: diff_kind_int(s.kind),
                text: SharedString::from(s.text),
            })
            .collect();
        let new_spans: Vec<DiffSpanItem> = diff
            .new_spans
            .into_iter()
            .map(|s| DiffSpanItem {
                kind: diff_kind_int(s.kind),
                text: SharedString::from(s.text),
            })
            .collect();
        window.set_selected_row(i32::try_from(vis).unwrap_or(i32::MAX));
        window.set_inspector_orig(SharedString::from(orig));
        window.set_inspector_new(SharedString::from(new));
        window.set_inspector_dir(SharedString::from(dir));
        window.set_inspector_meta(SharedString::from(meta));
        window.set_inspector_manual(store.selected_has_manual_override());
        window.set_inspector_diff_orig(ModelRc::from(Rc::new(VecModel::from(orig_spans))));
        window.set_inspector_diff_new(ModelRc::from(Rc::new(VecModel::from(new_spans))));
    } else {
        window.set_selected_row(-1);
        window.set_inspector_orig(SharedString::default());
        window.set_inspector_new(SharedString::default());
        window.set_inspector_dir(SharedString::default());
        window.set_inspector_meta(SharedString::default());
        window.set_inspector_manual(false);
        window.set_inspector_diff_orig(ModelRc::default());
        window.set_inspector_diff_new(ModelRc::default());
    }
}

fn diff_kind_int(kind: DiffKind) -> i32 {
    match kind {
        DiffKind::Equal => 0,
        DiffKind::Removed => 1,
        DiffKind::Added => 2,
    }
}

fn cmp_names(a: &str, b: &str, natural: bool) -> Ordering {
    if natural {
        natural_cmp(a, b)
    } else {
        cmp_ignore_ascii_case(a, b)
    }
}

fn cmp_ignore_ascii_case(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn format_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    Local.timestamp_opt(unix_secs, 0).single().map_or_else(
        || "-".to_string(),
        |dt| dt.format("%Y-%m-%d %H:%M").to_string(),
    )
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    #[expect(
        clippy::cast_precision_loss,
        reason = "1-decimal human-readable file size display tolerates f64 rounding above 2^53 bytes"
    )]
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
