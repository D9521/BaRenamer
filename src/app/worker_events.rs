//! Handlers for `WorkerEvent` messages delivered back onto the Slint UI thread.

use crate::app::state::AppState;
use crate::ui_bridge::table_model::{TableStore, apply_stats_to_window, sync_inspector_to_window};
use crate::ui_bridge::worker::WorkerEvent;
use crate::{AppWindow, FailureItem};
use barenamer::core::collision::{normalize_dir_key, normalize_name_key};
use barenamer::core::executor::{BatchOperation, ExecutionReport};
use barenamer::core::model::{BatchMode, FileEntry, PreviewResult, PreviewStats};
use barenamer::core::scanner::ScannedItem;
use barenamer::core::undo::UndoBatchHeader;
use slint::{ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

pub fn handle_worker_event(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    event: WorkerEvent,
) {
    match event {
        WorkerEvent::PreviewReady {
            generation,
            previews,
            stats,
            regex_error,
        } => on_preview_ready(
            window,
            state_rc,
            generation,
            previews,
            stats,
            regex_error.as_ref(),
        ),
        WorkerEvent::ScanIncrementalFinished { new_items } => {
            on_scan_finished(window, state_rc, new_items);
        }
        WorkerEvent::BatchProgress { done, total } => on_batch_progress(window, done, total),
        WorkerEvent::BatchFinished {
            mode,
            report,
            recorded_batch,
        } => on_batch_finished(window, state_rc, mode, &report, recorded_batch),
        WorkerEvent::UndoFinished { report } => on_undo_finished(window, state_rc, &report),
        WorkerEvent::DiskRefreshFinished { updates } => {
            on_disk_refresh_finished(window, state_rc, &updates);
        }
    }
}

fn on_disk_refresh_finished(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    updates: &HashMap<u32, Option<(u64, i64, i64)>>,
) {
    let s = state_rc.borrow();
    let (refreshed_count, removed) = s.store.borrow_mut().apply_disk_refresh(updates);
    s.table_model.notify_reset();
    s.sync_ext_chips_to_ui(window);
    sync_inspector_to_window(window, &s.store.borrow());
    let msg = if removed > 0 {
        format!("已刷新 {refreshed_count} 個項目，並移除 {removed} 個磁碟上已不存在的項目")
    } else {
        format!("已刷新 {refreshed_count} 個項目的磁碟狀態")
    };
    s.show_toast(window, msg);
    s.trigger_preview();
}

fn on_preview_ready(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    generation: u64,
    previews: Vec<PreviewResult>,
    stats: PreviewStats,
    regex_error: Option<&(usize, String)>,
) {
    let s = state_rc.borrow();
    if generation != s.worker.current_generation() {
        return;
    }

    // Update regex error banner WITHOUT resetting `methods_model` -> zero TextInput focus loss.
    if let Some((idx, msg)) = regex_error {
        window.set_regex_error_idx(i32::try_from(*idx).unwrap_or(-1));
        window.set_regex_error_msg(SharedString::from(msg.as_str()));
    } else if window.get_regex_error_idx() != -1 {
        window.set_regex_error_idx(-1);
        window.set_regex_error_msg(SharedString::default());
    }

    let visible_count = {
        let mut store = s.store.borrow_mut();
        if store.entries.len() == previews.len() {
            store.previews = previews;
            store.rebuild_view_indices();
        }
        store.visible_indices.len()
    };
    s.table_model.notify_reset();
    apply_stats_to_window(
        window,
        stats.total,
        visible_count,
        stats.changed,
        stats.conflicts + stats.errors,
        stats.elapsed_ms,
        !s.methods.is_empty(),
    );
    sync_inspector_to_window(window, &s.store.borrow());
}

fn on_scan_finished(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    new_items: Vec<ScannedItem>,
) {
    let added_count = {
        let mut s = state_rc.borrow_mut();
        let mut existing = s.existing_dedup_keys();
        let mut next_id = s.next_file_id;
        let added = insert_scanned_items(
            &mut s.store.borrow_mut(),
            new_items,
            &mut existing,
            &mut next_id,
        );
        s.next_file_id = next_id;
        s.table_model.notify_reset();
        s.sync_ext_chips_to_ui(window);
        s.trigger_preview();
        added
    };
    if added_count > 0 {
        state_rc
            .borrow()
            .show_toast(window, format!("已加入 {added_count} 個項目"));
    }
}

fn insert_scanned_items(
    store: &mut TableStore,
    new_items: Vec<ScannedItem>,
    existing: &mut std::collections::HashSet<(String, String)>,
    next_id: &mut u32,
) -> usize {
    let mut added = 0usize;
    for item in new_items {
        let key = (
            normalize_dir_key(&item.parent_dir),
            normalize_name_key(&item.name),
        );
        if !existing.insert(key) {
            continue;
        }
        let dir_id = store.dirs.intern(&item.parent_dir);
        let id = *next_id;
        *next_id = next_id.wrapping_add(1);
        store.entries.push(FileEntry::new(
            id,
            dir_id,
            item.name,
            item.is_dir,
            item.size,
            item.modified_secs,
            item.created_secs,
        ));
        store.previews.push(PreviewResult::default());
        added += 1;
    }
    if added > 0 {
        store.invalidate_snapshot();
    }
    store.rebuild_view_indices();
    added
}

fn on_batch_progress(window: &AppWindow, done: usize, total: usize) {
    #[expect(
        clippy::cast_precision_loss,
        reason = "progress bar ratio only needs ~1% visual precision"
    )]
    let ratio = if total == 0 {
        1.0
    } else {
        done as f32 / total as f32
    };
    window.set_progress_value(ratio);
    window.set_progress_message(SharedString::from(format!("已完成 {done} / {total} 步驟…")));
}

fn on_batch_finished(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    mode: BatchMode,
    report: &ExecutionReport,
    recorded_batch: Option<UndoBatchHeader>,
) {
    window.set_is_busy(false);
    window.set_progress_value(1.0);
    window.set_progress_done(true);
    window.set_progress_can_cancel(false);
    window.set_progress_cancelling(false);
    window.set_progress_can_quick_undo(recorded_batch.is_some());
    window.set_progress_can_retry_failed(!report.failed.is_empty());

    let two_phase_note = if report.used_two_phase {
        "（已啟用雙階段防環路中繼保護）"
    } else {
        ""
    };
    if report.cancelled {
        window.set_progress_title(SharedString::from("批處理已中途取消"));
        window.set_progress_message(SharedString::from(format!(
            "已安全中止：成功 {} 項，失敗 {} 項{}。已完成項目已寫入撤銷日誌。",
            report.succeeded.len(),
            report.failed.len(),
            two_phase_note
        )));
    } else {
        window.set_progress_title(SharedString::from("批處理完成"));
        window.set_progress_message(SharedString::from(format!(
            "成功 {} 項，失敗 {} 項{}。已寫入撤銷日誌。",
            report.succeeded.len(),
            report.failed.len(),
            two_phase_note
        )));
    }
    window.set_progress_failures(build_failure_model(&report.failed, false));

    let clear_after = {
        let mut st_mut = state_rc.borrow_mut();
        st_mut.last_recorded_batch_id = recorded_batch.map(|h| h.batch_id);
        st_mut.last_failed_src_paths = report.failed.iter().map(|(op, _)| op.src.clone()).collect();
        let should_clear =
            st_mut.config.clear_after_batch && report.failed.is_empty() && !report.cancelled;
        if should_clear {
            st_mut.clear_file_list_and_reset(Some(window));
        }
        should_clear
    };

    let s = state_rc.borrow();
    if !clear_after && mode != BatchMode::Copy && !report.succeeded.is_empty() {
        sync_renamed_entries(&s, &report.succeeded, true, false);
        s.sync_ext_chips_to_ui(window);
    }
    s.refresh_undo_badge(window);
    s.trigger_preview();
}

fn on_undo_finished(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    report: &ExecutionReport,
) {
    window.set_is_busy(false);
    window.set_progress_value(1.0);
    window.set_progress_done(true);
    window.set_progress_can_cancel(false);
    window.set_progress_cancelling(false);
    window.set_progress_can_quick_undo(false);
    window.set_progress_can_retry_failed(false);
    window.set_progress_title(SharedString::from("批處理還原完成"));
    window.set_progress_message(SharedString::from(format!(
        "成功還原 {} 項，失敗／跳過 {} 項。",
        report.succeeded.len(),
        report.failed.len()
    )));
    window.set_progress_failures(build_failure_model(&report.failed, true));

    state_rc.borrow_mut().last_recorded_batch_id = None;
    let s = state_rc.borrow();
    if !report.succeeded.is_empty() {
        sync_renamed_entries(&s, &report.succeeded, false, true);
        s.sync_ext_chips_to_ui(window);
    }
    s.refresh_undo_badge(window);
    s.trigger_preview();
}

fn build_failure_model(
    failed: &[(BatchOperation, String)],
    use_dst_path: bool,
) -> ModelRc<FailureItem> {
    let failures: Vec<FailureItem> = failed
        .iter()
        .map(|(op, reason)| {
            let path = if use_dst_path { &op.dst } else { &op.src };
            let file_name = path.file_name().map_or_else(
                || path.to_string_lossy().into_owned(),
                |n| n.to_string_lossy().into_owned(),
            );
            FailureItem {
                file_name: SharedString::from(file_name),
                reason: SharedString::from(reason.as_str()),
            }
        })
        .collect();
    ModelRc::new(VecModel::from(failures))
}

struct EntrySyncUpdate {
    idx: usize,
    id: u32,
    parent: PathBuf,
    name: String,
    new_modified: Option<i64>,
    new_created: Option<i64>,
}

fn sync_renamed_entries(
    s: &AppState,
    succeeded: &[BatchOperation],
    clear_manual_override: bool,
    require_dst_exists: bool,
) {
    let op_map: HashMap<&PathBuf, &BatchOperation> =
        succeeded.iter().map(|op| (&op.src, op)).collect();
    {
        let mut store = s.store.borrow_mut();
        let updates = collect_sync_updates(&store, &op_map, require_dst_exists);
        apply_sync_updates(&mut store, updates, clear_manual_override);
    }
    s.table_model.notify_reset();
}

fn collect_sync_updates(
    store: &TableStore,
    op_map: &HashMap<&PathBuf, &BatchOperation>,
    require_dst_exists: bool,
) -> Vec<EntrySyncUpdate> {
    store
        .entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            let full = e.full_path(&store.dirs);
            let op = op_map.get(&full)?;
            if require_dst_exists && !op.dst.exists() {
                return None;
            }
            let parent = op.dst.parent()?.to_path_buf();
            let name = op.dst.file_name()?.to_string_lossy().into_owned();
            Some(EntrySyncUpdate {
                idx,
                id: e.id,
                parent,
                name,
                new_modified: op.new_modified_secs,
                new_created: op.new_created_secs,
            })
        })
        .collect()
}

fn apply_sync_updates(
    store: &mut TableStore,
    updates: Vec<EntrySyncUpdate>,
    clear_manual_override: bool,
) {
    if !updates.is_empty() {
        store.invalidate_snapshot();
    }
    for u in updates {
        let dir_id = store.dirs.intern(&u.parent);
        if let Some(entry) = store.entries.get_mut(u.idx) {
            entry.dir_id = dir_id;
            entry.set_name(u.name);
            if let Some(m) = u.new_modified {
                entry.modified_secs = m;
            }
            if let Some(c) = u.new_created {
                entry.created_secs = c;
            }
        }
        if clear_manual_override {
            store.manual_overrides.remove(&u.id);
        }
    }
    store.rebuild_view_indices();
}
