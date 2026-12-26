//! UI-thread application controller state and cohesive state transitions.

mod dialogs;
mod settings;
mod undo;

use crate::app::current_ui_state;
use crate::ui_bridge::method_mapper::to_card_data;
use crate::ui_bridge::single_instance::IpcListenerGuard;
use crate::ui_bridge::table_model::{
    PreviewTableModel, TableStore, apply_stats_to_window, sync_inspector_to_window,
};
use crate::ui_bridge::worker::{BackgroundWorker, PreviewJob, WorkerCommand};
use crate::{AppWindow, FailureItem, MethodCardData};
use barenamer::core::collision::{CollisionOptions, resolve_collisions_with_options};
use barenamer::core::config::{AppConfig, StorageLayout};
use barenamer::core::csv_io::CsvTable;
use barenamer::core::executor::collect_operations;
use barenamer::core::model::{BatchMode, ConflictPolicy};
use barenamer::core::pipeline::{MethodNode, PipelineHistory};
use barenamer::core::preset::SavedPresetInfo;
use barenamer::core::undo::{UndoBatch, UndoItemCheck, UndoStore};
use barenamer::core::updater::ReleaseInfo;
use slint::{ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Tracks in-flight auto-update network operations so concurrent checks/downloads never race.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum UpdateActivity {
    #[default]
    Idle,
    Checking,
    Downloading,
}

/// UI-thread controller state (thin coordinator delegating heavy work to `BackgroundWorker`).
pub struct AppState {
    pub storage: StorageLayout,
    pub config: AppConfig,
    pub store: Rc<RefCell<TableStore>>,
    pub table_model: Rc<PreviewTableModel>,
    pub methods_model: Rc<VecModel<MethodCardData>>,
    pub methods: Vec<MethodNode>,
    pub pipeline_history: PipelineHistory,
    pub last_text_edit_key: Option<(usize, String)>,
    pub next_method_id: u32,
    pub next_file_id: u32,
    pub batch_mode: BatchMode,
    pub conflict_policy: ConflictPolicy,
    pub target_dir: Option<PathBuf>,
    pub undo_store: UndoStore,
    pub loaded_undo_batch: Option<UndoBatch>,
    pub undo_selected_flags: Vec<bool>,
    pub undo_checks: Vec<UndoItemCheck>,
    pub last_recorded_batch_id: Option<String>,
    pub saved_presets_cache: Vec<SavedPresetInfo>,
    pub regex_helper_target: Option<usize>,
    pub csv_table: Option<Arc<CsvTable>>,
    pub csv_raw_source: Option<(String, String)>,
    pub pending_import_paths: Vec<PathBuf>,
    pub import_coalesce_timer: Timer,
    pub toast_timer: Timer,
    pub config_save_timer: Timer,
    pub idle_trim_timer: Timer,
    pub config_dirty: bool,
    pub is_audit_mode: bool,
    pub available_update: Option<ReleaseInfo>,
    pub update_activity: UpdateActivity,
    pub update_cancel_flag: Arc<AtomicBool>,
    pub batch_cancel_flag: Arc<AtomicBool>,
    pub last_failed_src_paths: Vec<PathBuf>,
    pub worker: Rc<BackgroundWorker>,
    pub ipc_guard: Option<IpcListenerGuard>,
    pub window_weak: Weak<AppWindow>,
}

impl AppState {
    pub fn sync_methods_to_ui(&self) {
        let cards: Vec<MethodCardData> = self.methods.iter().map(to_card_data).collect();
        self.methods_model.set_vec(cards);
    }

    pub fn sync_pipeline_history_ui(&self, window: &AppWindow) {
        window.set_can_undo_methods(self.pipeline_history.can_undo());
        window.set_can_redo_methods(self.pipeline_history.can_redo());
    }

    /// Saves the current method list to Undo history before a discrete structural/option edit.
    pub fn record_methods_snapshot(&mut self, window: Option<&AppWindow>) {
        self.last_text_edit_key = None;
        self.pipeline_history.push_snapshot(&self.methods);
        if let Some(w) = window {
            self.sync_pipeline_history_ui(w);
        }
    }

    /// Coalesces consecutive keystrokes in the same `(card_idx, field)` into a single Undo step.
    pub fn record_text_edit_snapshot(
        &mut self,
        idx: usize,
        field: &str,
        window: Option<&AppWindow>,
    ) {
        let same_field = self
            .last_text_edit_key
            .as_ref()
            .is_some_and(|(i, f)| *i == idx && f == field);
        if same_field {
            return;
        }
        self.pipeline_history.push_snapshot(&self.methods);
        self.last_text_edit_key = Some((idx, field.to_string()));
        if let Some(w) = window {
            self.sync_pipeline_history_ui(w);
        }
    }

    pub fn undo_methods(&mut self, window: &AppWindow) -> bool {
        if !self.pipeline_history.undo_in_place(&mut self.methods) {
            return false;
        }
        self.last_text_edit_key = None;
        self.refresh_after_methods_replaced();
        self.sync_pipeline_history_ui(window);
        true
    }

    pub fn redo_methods(&mut self, window: &AppWindow) -> bool {
        if !self.pipeline_history.redo_in_place(&mut self.methods) {
            return false;
        }
        self.last_text_edit_key = None;
        self.refresh_after_methods_replaced();
        self.sync_pipeline_history_ui(window);
        true
    }

    pub fn invalidate_dialog_targets(&mut self) {
        self.regex_helper_target = None;
    }

    pub fn replace_methods(&mut self, methods: Vec<MethodNode>, window: Option<&AppWindow>) {
        self.record_methods_snapshot(window);
        self.replace_methods_without_history(methods);
    }

    fn replace_methods_without_history(&mut self, methods: Vec<MethodNode>) {
        self.methods = methods;
        self.refresh_after_methods_replaced();
    }

    fn refresh_after_methods_replaced(&mut self) {
        self.next_method_id = self
            .methods
            .iter()
            .map(|m| m.id)
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.invalidate_dialog_targets();
        self.sync_methods_to_ui();
        self.trigger_preview();
    }

    pub fn collision_options(&self) -> CollisionOptions {
        CollisionOptions {
            conflict_sep: self.config.conflict_sep.clone(),
            conflict_start: self.config.conflict_start,
            conflict_pad: self.config.conflict_pad,
            illegal_char_policy: self.config.illegal_char_policy,
            illegal_char_replacement: self.config.illegal_char_replacement.clone(),
        }
    }

    pub fn trigger_preview(&self) {
        let snapshot = self.store.borrow().preview_snapshot();
        let job = PreviewJob {
            generation: 0,
            debounce_ms: self.config.debounce_ms,
            snapshot,
            methods: self.methods.clone(),
            mode: self.batch_mode,
            target_dir: self.target_dir.clone(),
            policy: self.conflict_policy,
            check_disk: self.config.live_disk_check,
            pair_renaming: self.config.pair_renaming,
            collision_options: self.collision_options(),
            csv_table: self.csv_table.clone(),
        };
        self.worker.schedule_preview(job);
        self.reset_idle_trim_timer();
    }

    /// Clears all entries/caches, resets `next_file_id`, and synchronizes UI summary/inspector.
    pub fn clear_file_list_and_reset(&mut self, window: Option<&AppWindow>) {
        self.store.borrow_mut().clear_and_shrink();
        self.table_model.notify_reset();
        self.worker.send(WorkerCommand::ClearCache);
        self.next_file_id = 1;
        if let Some(w) = window {
            self.sync_ext_chips_to_ui(w);
            apply_stats_to_window(w, 0, 0, 0, 0, 0.0, !self.methods.is_empty());
            sync_inspector_to_window(w, &self.store.borrow());
        }
    }

    /// Resets the one-shot inactivity trim timer (zero periodic polling).
    pub fn reset_idle_trim_timer(&self) {
        let weak = self.window_weak.clone();
        self.idle_trim_timer
            .start(TimerMode::SingleShot, Duration::from_secs(60), move || {
                if let Some(st) = current_ui_state() {
                    let win = weak.upgrade();
                    st.borrow_mut().trim_idle_caches(win.as_ref());
                }
            });
    }

    /// Releases rebuildable background & dialog caches when minimized or inactive.
    pub fn trim_idle_caches(&mut self, window: Option<&AppWindow>) {
        self.store.borrow_mut().shrink_idle_caches();
        self.worker.send(WorkerCommand::TrimCaches);

        // Only release dialog caches when we positively know the dialog is closed.
        let undo_closed = window.is_some_and(|w| !w.get_show_undo_dialog());
        if undo_closed && self.loaded_undo_batch.is_some() {
            self.release_undo_dialog_cache();
        }
        let presets_closed = window.is_some_and(|w| !w.get_show_preset_manager());
        if presets_closed && !self.saved_presets_cache.is_empty() {
            self.saved_presets_cache.clear();
            self.saved_presets_cache.shrink_to_fit();
        }
    }

    /// Stops and removes the IPC listener/endpoint cleanly (used before update restart or exit).
    pub fn shutdown_ipc(&mut self) {
        if let Some(guard) = self.ipc_guard.take() {
            guard.shutdown();
        }
    }

    /// Runs the actual batch execution after confirmation (performs a full disk safety check if live check was off).
    pub fn dispatch_batch_execution(&self, window: &AppWindow) {
        if window.get_is_busy() {
            self.show_toast(window, "批處理或還原正在進行中，請稍候…");
            return;
        }
        if !self.config.live_disk_check {
            self.run_preflight_disk_collision_check();
        }

        let store = self.store.borrow();
        match collect_operations(
            &store.entries,
            &store.dirs,
            &store.previews,
            self.batch_mode,
            self.target_dir.as_deref(),
        ) {
            Ok(ops) if !ops.is_empty() => {
                self.batch_cancel_flag.store(false, Ordering::Relaxed);
                window.set_is_busy(true);
                window.set_show_progress(true);
                window.set_progress_done(false);
                window.set_progress_can_cancel(true);
                window.set_progress_cancelling(false);
                window.set_progress_can_quick_undo(false);
                window.set_progress_can_retry_failed(false);
                window.set_progress_failures(ModelRc::new(VecModel::<FailureItem>::default()));
                window.set_progress_title(SharedString::from("正在執行安全批處理…"));
                window.set_progress_message(SharedString::from(format!(
                    "準備處理 {} 個項目（已啟用雙階段防環路保護）",
                    ops.len()
                )));
                window.set_progress_value(0.0);
                self.worker.send(WorkerCommand::ExecuteBatch {
                    mode: self.batch_mode,
                    operations: ops,
                    undo_store: self.undo_store.clone(),
                    cancel_flag: Arc::clone(&self.batch_cancel_flag),
                });
            }
            Ok(_) => self.show_toast(window, "目前沒有需要變更的檔案"),
            Err(e) => self.show_toast(window, format!("無法執行：{e}")),
        }
    }

    fn run_preflight_disk_collision_check(&self) {
        {
            let mut store = self.store.borrow_mut();
            let TableStore {
                entries,
                dirs,
                previews,
                ..
            } = &mut *store;
            resolve_collisions_with_options(
                entries,
                dirs,
                previews,
                self.batch_mode,
                self.target_dir.as_deref(),
                self.conflict_policy,
                true,
                &self.collision_options(),
            );
            store.rebuild_view_indices();
        }
        self.table_model.notify_reset();
    }
}

/// Coalesces bursts of dropped or Explorer-IPC paths inside a 100ms single-shot window.
pub fn enqueue_coalesced_paths(state_rc: &Rc<RefCell<AppState>>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let state_for_timer = Rc::clone(state_rc);
    let mut s = state_rc.borrow_mut();
    s.pending_import_paths.extend(paths);
    s.import_coalesce_timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(100),
        move || {
            let mut st = state_for_timer.borrow_mut();
            let batch = std::mem::take(&mut st.pending_import_paths);
            let opts = st.default_drop_scan_options();
            st.scan_paths_incremental_async(batch, opts);
        },
    );
}
