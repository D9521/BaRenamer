//! Custom `slint::Model` zero-copy viewport projection for 50,000+ rows.
//!
//! Upgraded with natural sort (`img2 < img10`), quick status filtering, row selection,
//! single-row deletion/reordering, and full untruncated row inspection.

mod inspector;
mod sort;
mod store;

pub use inspector::{apply_stats_to_window, format_unix_time_with_fmt, sync_inspector_to_window};
pub use sort::{sort_column_from_id, status_filter_from_id};
pub use store::TableStore;

use crate::PreviewRowData;
use barenamer::core::model::{PreviewResult, RowStatus};
use inspector::{format_size, format_timestamp};
use slint::{Model, ModelNotify, ModelTracker, SharedString};
use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;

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
