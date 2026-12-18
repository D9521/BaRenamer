//! Custom `slint::Model` zero-copy viewport projection for 50,000+ rows.
//!
//! Upgraded with natural sort (`img2 < img10`), quick status filtering, row selection,
//! single-row deletion/reordering, and full untruncated row inspection.

use crate::AppWindow;
use crate::PreviewRowData;
use chrono::{Local, TimeZone};
use barenamer::core::model::{
    DirPool, FileEntry, PreviewResult, RowStatus, SortColumn, SortDirection, StatusFilter,
    natural_cmp,
};
use slint::{Model, ModelNotify, ModelTracker, SharedString};
use std::any::Any;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::UNIX_EPOCH;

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
        let has_filter = !self.filter_lower.is_empty();
        let ext_filters: Vec<&str> = if has_filter
            && self.filter_lower.starts_with('.')
            && !self.filter_lower.contains(' ')
            && !self.filter_lower.contains('\\')
            && !self.filter_lower.contains('/')
        {
            self.filter_lower
                .split(',')
                .map(|s| s.trim().trim_start_matches('.'))
                .filter(|s| !s.is_empty())
                .collect()
        } else {
            Vec::new()
        };

        for (i, entry) in self.entries.iter().enumerate() {
            let prev = self.previews.get(i);
            let status = prev.map(|p| p.status).unwrap_or(RowStatus::Unchanged);

            match self.status_filter {
                StatusFilter::All => {}
                StatusFilter::ChangedOnly => {
                    if !matches!(status, RowStatus::Ready | RowStatus::AutoResolved) {
                        continue;
                    }
                }
                StatusFilter::IssuesOnly => {
                    if !status.is_error() {
                        continue;
                    }
                }
            }

            if !ext_filters.is_empty() {
                if entry.is_dir() {
                    continue;
                }
                let entry_ext = entry.ext().to_lowercase();
                if !ext_filters.iter().any(|e| *e == entry_ext) {
                    continue;
                }
            } else if has_filter {
                let name_hit = entry.name.to_lowercase().contains(&self.filter_lower);
                let new_hit = prev
                    .and_then(|p| p.new_name.as_deref())
                    .is_some_and(|n| n.to_lowercase().contains(&self.filter_lower));
                let dir_hit = self
                    .dirs
                    .get(entry.dir_id)
                    .is_some_and(|d| d.to_string_lossy().to_lowercase().contains(&self.filter_lower));
                if !name_hit && !new_hit && !dir_hit {
                    continue;
                }
            }
            self.visible_indices.push(i as u32);
        }

        if self.sort_col != SortColumn::OriginalOrder {
            let entries = &self.entries;
            let previews = &self.previews;
            let dirs = &self.dirs;
            let col = self.sort_col;
            let asc = self.sort_dir == SortDirection::Asc;
            let natural = self.natural_sort;

            self.visible_indices.sort_unstable_by(|&a_idx, &b_idx| {
                let a = &entries[a_idx as usize];
                let b = &entries[b_idx as usize];
                let ord = match col {
                    SortColumn::OriginalOrder => a_idx.cmp(&b_idx),
                    SortColumn::Name => cmp_names(&a.name, &b.name, natural),
                    SortColumn::NewName => {
                        let an = previews
                            .get(a_idx as usize)
                            .and_then(|p| p.new_name.as_deref())
                            .unwrap_or(&a.name);
                        let bn = previews
                            .get(b_idx as usize)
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
                        let as_code = previews
                            .get(a_idx as usize)
                            .map(|p| p.status as u8)
                            .unwrap_or(0);
                        let bs_code = previews
                            .get(b_idx as usize)
                            .map(|p| p.status as u8)
                            .unwrap_or(0);
                        as_code.cmp(&bs_code)
                    }
                };
                if asc { ord } else { ord.reverse() }
            });
        }
    }

    /// Returns the visual row index corresponding to `selected_entry_id`, if currently visible.
    pub fn selected_visual_row(&self) -> Option<usize> {
        let sel_id = self.selected_entry_id?;
        self.visible_indices
            .iter()
            .position(|&idx| self.entries.get(idx as usize).is_some_and(|e| e.id == sel_id))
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
        let entry_idx = self.visible_indices[vis] as usize;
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

    /// Removes all ENABLED entries whose preview status is `Unchanged` (preserves disabled/unchecked rows!).
    /// Returns count removed.
    pub fn remove_unchanged(&mut self) -> usize {
        let before = self.entries.len();
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);
        for (i, entry) in self.entries.drain(..).enumerate() {
            let prev = self.previews.get(i).cloned().unwrap_or_default();
            let should_remove = entry.is_enabled() && prev.status == RowStatus::Unchanged;
            if !should_remove {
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

    /// Moves the currently selected item up (`delta = -1`) or down (`delta = 1`) in manual order.
    /// If the table is currently sorted visually (e.g. by NewName/Status) without active filters,
    /// materializes the current visual order first so the row moves by exactly 1 visual row!
    pub fn move_selected(&mut self, delta: isize) -> bool {
        let Some(vis) = self.selected_visual_row() else {
            return false;
        };
        let target_vis = vis as isize + delta;
        if target_vis < 0 || target_vis >= self.visible_indices.len() as isize {
            return false;
        }
        let target_vis = target_vis as usize;

        if self.sort_col != SortColumn::OriginalOrder
            && self.visible_indices.len() == self.entries.len()
        {
            let order: Vec<usize> = self.visible_indices.iter().map(|&i| i as usize).collect();
            let old_entries = std::mem::take(&mut self.entries);
            let old_previews = std::mem::take(&mut self.previews);
            let mut opt_e: Vec<Option<FileEntry>> = old_entries.into_iter().map(Some).collect();
            let mut opt_p: Vec<Option<PreviewResult>> =
                old_previews.into_iter().map(Some).collect();
            self.entries = Vec::with_capacity(order.len());
            self.previews = Vec::with_capacity(order.len());
            for idx in order {
                if let Some(e) = opt_e[idx].take() {
                    self.entries.push(e);
                }
                if idx < opt_p.len()
                    && let Some(p) = opt_p[idx].take()
                {
                    self.previews.push(p);
                }
            }
            self.entries.swap(vis, target_vis);
            if vis < self.previews.len() && target_vis < self.previews.len() {
                self.previews.swap(vis, target_vis);
            }
        } else {
            let a_idx = self.visible_indices[vis] as usize;
            let b_idx = self.visible_indices[target_vis] as usize;
            if a_idx >= self.entries.len() || b_idx >= self.entries.len() {
                return false;
            }
            self.entries.swap(a_idx, b_idx);
            if a_idx < self.previews.len() && b_idx < self.previews.len() {
                self.previews.swap(a_idx, b_idx);
            }
        }
        self.sort_col = SortColumn::OriginalOrder;
        self.rebuild_view_indices();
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
        let dir = self
            .dirs
            .get(entry.dir_id)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let meta = if entry.is_dir() {
            format!("資料夾 · 修改 {}", format_timestamp(entry.modified_secs))
        } else {
            format!(
                "{} · 修改 {}",
                format_size(entry.size),
                format_timestamp(entry.modified_secs)
            )
        };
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
    /// (`Name`, `Modified`, `Size`, `Directory`) so `<Inc Nr>` numbering matches visual sort order!
    /// Returns `true` if `entries` order actually changed (caller should re-trigger preview).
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
        let dirs = &self.dirs;
        let mut order: Vec<usize> = (0..self.entries.len()).collect();
        order.sort_by(|&ai, &bi| {
            let a = &self.entries[ai];
            let b = &self.entries[bi];
            let ord = match col {
                SortColumn::Name => cmp_names(&a.name, &b.name, natural),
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
                _ => Ordering::Equal,
            };
            if asc { ord } else { ord.reverse() }
        });

        let old_entries = std::mem::take(&mut self.entries);
        let old_previews = std::mem::take(&mut self.previews);
        let mut opt_entries: Vec<Option<FileEntry>> = old_entries.into_iter().map(Some).collect();
        let mut opt_previews: Vec<Option<PreviewResult>> =
            old_previews.into_iter().map(Some).collect();

        self.entries = Vec::with_capacity(order.len());
        self.previews = Vec::with_capacity(order.len());
        for idx in order {
            if let Some(e) = opt_entries[idx].take() {
                self.entries.push(e);
            }
            if idx < opt_previews.len()
                && let Some(p) = opt_previews[idx].take()
            {
                self.previews.push(p);
            }
        }
        true
    }

    /// Moves visual row selection by `delta` (`-1` = up, `+1` = down). Returns `(old_vis, new_vis)`.
    pub fn move_selection_delta(&mut self, delta: isize) -> Option<(Option<usize>, usize)> {
        if self.visible_indices.is_empty() {
            return None;
        }
        let prev = self.selected_visual_row();
        let next = match prev {
            Some(cur) => {
                let target = cur as isize + delta;
                target.clamp(0, (self.visible_indices.len() - 1) as isize) as usize
            }
            None => {
                if delta < 0 {
                    self.visible_indices.len() - 1
                } else {
                    0
                }
            }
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
        self.retain_by_extension(ext_lower, true)
    }

    /// Removes all entries matching lowercase `ext`. Returns removed count.
    pub fn exclude_extension(&mut self, ext_lower: &str) -> usize {
        self.retain_by_extension(ext_lower, false)
    }

    fn retain_by_extension(&mut self, ext_lower: &str, keep_matching: bool) -> usize {
        let before = self.entries.len();
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);
        for (i, entry) in self.entries.drain(..).enumerate() {
            let matches = !entry.is_dir() && entry.ext().eq_ignore_ascii_case(ext_lower);
            let prev = self.previews.get(i).cloned().unwrap_or_default();
            if matches == keep_matching {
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
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);
        let mut updated = 0usize;

        for (i, mut entry) in self.entries.drain(..).enumerate() {
            let full = entry.full_path(&self.dirs);
            let prev = self.previews.get(i).cloned().unwrap_or_default();
            match std::fs::metadata(&full) {
                Ok(meta) => {
                    entry.size = if meta.is_dir() { 0 } else { meta.len() };
                    entry.modified_secs = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(entry.modified_secs);
                    entry.created_secs = meta
                        .created()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(entry.created_secs);
                    keep_entries.push(entry);
                    keep_previews.push(prev);
                    updated += 1;
                }
                Err(_) => {
                    self.manual_overrides.remove(&entry.id);
                }
            }
        }
        let removed = before - keep_entries.len();
        self.entries = keep_entries;
        self.previews = keep_previews;
        self.rebuild_view_indices();
        if self.selected_visual_row().is_none() {
            self.selected_entry_id = None;
        }
        (updated, removed)
    }

    /// Sets or clears a per-row manual filename override on the currently selected entry.
    pub fn set_selected_manual_override(&mut self, custom_name: Option<String>) -> bool {
        let Some(sel_id) = self.selected_entry_id else {
            return false;
        };
        match custom_name {
            Some(name) if !name.trim().is_empty() => {
                self.manual_overrides.insert(sel_id, name.trim().to_string());
            }
            _ => {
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

        let status = prev.map(|p| p.status).unwrap_or(RowStatus::Unchanged);
        let new_name_ref = prev.and_then(|p| p.new_name.as_deref());
        let changed = new_name_ref.is_some_and(|n| n != &*entry.name);
        let display_new = new_name_ref.unwrap_or(&entry.name);
        let detail_text = prev.map(|p| p.error.label_zh_tw()).unwrap_or("");
        let dir_path = store
            .dirs
            .get(entry.dir_id)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        let manual = store.manual_overrides.contains_key(&entry.id);
        Some(PreviewRowData {
            enabled: entry.is_enabled(),
            selected: store.selected_entry_id == Some(entry.id),
            orig_name: SharedString::from(&*entry.name),
            new_name: SharedString::from(display_new),
            changed,
            manual_override: manual,
            status_code: status as i32,
            status_text: SharedString::from(if !entry.is_enabled() {
                "已停用"
            } else if manual && status == RowStatus::Ready {
                "手動覆寫"
            } else {
                status.label_zh_tw()
            }),
            detail_text: SharedString::from(detail_text),
            modified_text: SharedString::from(format_timestamp(entry.modified_secs)),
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
    window.set_stat_total(total as i32);
    window.set_stat_visible(visible as i32);
    window.set_stat_changed(changed as i32);
    window.set_stat_issues(issues as i32);
    window.set_stat_elapsed(SharedString::from(format!("{elapsed_ms:.1} ms")));

    let hint = if total == 0 {
        "拖放檔案或按 Ctrl+O / Ctrl+V 加入檔案"
    } else if !has_methods && changed == 0 {
        "尚未加入重命名規則（左側可點快速範本或「+ 新增」）"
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
        window.set_selected_row(vis as i32);
        window.set_inspector_orig(SharedString::from(orig));
        window.set_inspector_new(SharedString::from(new));
        window.set_inspector_dir(SharedString::from(dir));
        window.set_inspector_meta(SharedString::from(meta));
        window.set_inspector_manual(store.selected_has_manual_override());
    } else {
        window.set_selected_row(-1);
        window.set_inspector_orig(SharedString::default());
        window.set_inspector_new(SharedString::default());
        window.set_inspector_dir(SharedString::default());
        window.set_inspector_meta(SharedString::default());
        window.set_inspector_manual(false);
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
    let mut ai = a.bytes().map(|c| c.to_ascii_lowercase());
    let mut bi = b.bytes().map(|c| c.to_ascii_lowercase());
    loop {
        match (ai.next(), bi.next()) {
            (Some(ac), Some(bc)) => match ac.cmp(&bc) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            },
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

fn format_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    Local
        .timestamp_opt(unix_secs, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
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
