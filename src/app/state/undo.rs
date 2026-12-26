//! Undo dialog state projection, badge updates, and cache cleanup.

use super::AppState;
use crate::app::{batch_mode_label, format_unix_time};
use crate::{AppWindow, UndoBatchItem, UndoOpRow};
use barenamer::core::executor::BatchOperation;
use barenamer::core::undo::UndoItemCheck;
use slint::{ModelRc, SharedString, VecModel};

impl AppState {
    pub fn release_undo_dialog_cache(&mut self) {
        self.loaded_undo_batch = None;
        self.undo_selected_flags.clear();
        self.undo_selected_flags.shrink_to_fit();
        self.undo_checks.clear();
        self.undo_checks.shrink_to_fit();
    }

    pub fn refresh_undo_badge(&self, window: &AppWindow) {
        let count = self.undo_store.list_batches().map_or(0, |v| v.len());
        window.set_undo_count(i32::try_from(count).unwrap_or(i32::MAX));
    }

    pub fn populate_undo_dialog(&mut self, window: &AppWindow) {
        let headers = self.undo_store.list_batches().unwrap_or_default();
        let items: Vec<UndoBatchItem> = headers
            .iter()
            .map(|h| UndoBatchItem {
                batch_id: SharedString::from(h.batch_id.as_str()),
                time_text: SharedString::from(format_unix_time(h.timestamp_unix)),
                mode_text: SharedString::from(batch_mode_label(h.mode)),
                item_count: i32::try_from(h.item_count).unwrap_or(i32::MAX),
            })
            .collect();
        window.set_undo_batches(ModelRc::new(VecModel::from(items)));
        if headers.is_empty() {
            self.release_undo_dialog_cache();
            window.set_undo_selected_batch(-1);
            window.set_undo_ops(ModelRc::new(VecModel::<UndoOpRow>::default()));
            window.set_undo_selected_count(0);
        } else {
            self.select_undo_batch(window, 0);
        }
    }

    pub fn select_undo_batch(&mut self, window: &AppWindow, batch_idx: usize) {
        let headers = self.undo_store.list_batches().unwrap_or_default();
        let Some(header) = headers.get(batch_idx) else {
            return;
        };
        let Ok(batch) = self.undo_store.load_batch(&header.batch_id) else {
            return;
        };

        let all_indices: Vec<usize> = (0..batch.operations.len()).collect();
        let checks: Vec<UndoItemCheck> = self
            .undo_store
            .check_undo(&batch, &all_indices)
            .into_iter()
            .map(|(_, c)| c)
            .collect();
        let selected_flags: Vec<bool> = checks.iter().map(|c| *c == UndoItemCheck::Ready).collect();

        self.loaded_undo_batch = Some(batch);
        self.undo_checks = checks;
        self.undo_selected_flags = selected_flags;
        window.set_undo_selected_batch(i32::try_from(batch_idx).unwrap_or(-1));
        self.sync_undo_ops_to_ui(window);
    }

    pub fn sync_undo_ops_to_ui(&self, window: &AppWindow) {
        let Some(batch) = &self.loaded_undo_batch else {
            return;
        };
        let mut selected_count = 0i32;
        let rows: Vec<UndoOpRow> = batch
            .operations
            .iter()
            .enumerate()
            .map(|(i, op)| {
                let check = self
                    .undo_checks
                    .get(i)
                    .cloned()
                    .unwrap_or(UndoItemCheck::MissingCurrentFile);
                let selected = self.undo_selected_flags.get(i).copied().unwrap_or(false)
                    && check == UndoItemCheck::Ready;
                if selected {
                    selected_count += 1;
                }
                build_undo_op_row(op, &check, selected)
            })
            .collect();
        window.set_undo_ops(ModelRc::new(VecModel::from(rows)));
        window.set_undo_selected_count(selected_count);
    }
}

fn build_undo_op_row(op: &BatchOperation, check: &UndoItemCheck, selected: bool) -> UndoOpRow {
    let (check_code, check_text) = match check {
        UndoItemCheck::Ready => (0, "可安全還原"),
        UndoItemCheck::MissingCurrentFile => (1, "檔案不存在"),
        UndoItemCheck::TargetAlreadyExists => (2, "原路徑被佔用"),
    };
    let src_name = op
        .src
        .file_name()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let dst_name = op
        .dst
        .file_name()
        .map_or_default(|s| s.to_string_lossy().into_owned());
    let dir_text = op
        .src
        .parent()
        .map_or_default(|p| p.to_string_lossy().into_owned());
    UndoOpRow {
        selected,
        src_name: SharedString::from(src_name),
        dst_name: SharedString::from(dst_name),
        dir_text: SharedString::from(dir_text),
        check_code,
        check_text: SharedString::from(check_text),
    }
}
