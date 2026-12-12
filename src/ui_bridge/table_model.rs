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
use std::path::PathBuf;
use std::rc::Rc;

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
        }
    }
}

impl TableStore {
    /// Recomputes `visible_indices` based on filter text, quick status filter, and sort settings.
    pub fn rebuild_view_indices(&mut self) {
        self.visible_indices.clear();
        let has_filter = !self.filter_lower.is_empty();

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

            if has_filter {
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
        self.entries.remove(entry_idx);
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

    /// Removes all entries whose preview status is `Unchanged`. Returns count removed.
    pub fn remove_unchanged(&mut self) -> usize {
        let before = self.entries.len();
        let mut keep_entries = Vec::with_capacity(before);
        let mut keep_previews = Vec::with_capacity(before);
        for (i, entry) in self.entries.drain(..).enumerate() {
            let prev = self.previews.get(i).cloned().unwrap_or_default();
            if prev.status != RowStatus::Unchanged {
                keep_entries.push(entry);
                keep_previews.push(prev);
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
    pub fn move_selected(&mut self, delta: isize) -> bool {
        let Some(vis) = self.selected_visual_row() else {
            return false;
        };
        let target_vis = vis as isize + delta;
        if target_vis < 0 || target_vis >= self.visible_indices.len() as isize {
            return false;
        }
        let a_idx = self.visible_indices[vis] as usize;
        let b_idx = self.visible_indices[target_vis as usize] as usize;
        if a_idx >= self.entries.len() || b_idx >= self.entries.len() {
            return false;
        }
        self.entries.swap(a_idx, b_idx);
        if a_idx < self.previews.len() && b_idx < self.previews.len() {
            self.previews.swap(a_idx, b_idx);
        }
        // Switch back to manual order so user sees their exact manual move.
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

        Some(PreviewRowData {
            enabled: entry.is_enabled(),
            selected: store.selected_entry_id == Some(entry.id),
            orig_name: SharedString::from(&*entry.name),
            new_name: SharedString::from(display_new),
            changed,
            status_code: status as i32,
            status_text: SharedString::from(status.label_zh_tw()),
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
        ""
    } else if !has_methods {
        "尚未加入重命名方法"
    } else if issues > 0 {
        "請先解決衝突或調整衝突規則"
    } else if changed == 0 {
        "目前規則未產生檔名變更"
    } else {
        "已就緒，可點擊「開始批處理」"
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
    } else {
        window.set_selected_row(-1);
        window.set_inspector_orig(SharedString::default());
        window.set_inspector_new(SharedString::default());
        window.set_inspector_dir(SharedString::default());
        window.set_inspector_meta(SharedString::default());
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
