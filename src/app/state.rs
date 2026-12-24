//! UI-thread application controller state and cohesive state transitions.

use crate::app::{batch_mode_label, format_unix_time};
use crate::ui_bridge::method_mapper::to_card_data;
use crate::ui_bridge::table_model::{PreviewTableModel, TableStore};
use crate::ui_bridge::worker::{BackgroundWorker, PreviewJob, WorkerCommand};
use crate::{
    AppWindow, CsvPreviewRow, ExtChipItem, FailureItem, MethodCardData, RegexCaptureRow,
    SavedPresetItem, SettingsData, UndoBatchItem, UndoOpRow,
};
use barenamer::core::collision::{
    CollisionOptions, normalize_dir_key, normalize_name_key, resolve_collisions_with_options,
};
use barenamer::core::config::{AppConfig, IllegalCharPolicy, StorageLayout};
use barenamer::core::csv_io::CsvTable;
use barenamer::core::executor::collect_operations;
use barenamer::core::model::{BatchMode, ConflictPolicy};
use barenamer::core::pipeline::{MethodNode, PipelineHistory, RenameMethod, ReplaceOccurrence};
use barenamer::core::preset::{SavedPresetInfo, list_saved_presets};
use barenamer::core::regex_tools::inspect_regex_match;
use barenamer::core::scanner::ScanOptions;
use barenamer::core::shell_ext::is_context_menu_registered;
use barenamer::core::undo::{UndoBatch, UndoItemCheck, UndoStore};
use barenamer::core::updater::{CURRENT_VERSION, ReleaseInfo};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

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
    pub available_update: Option<ReleaseInfo>,
    pub update_check_in_flight: bool,
    pub update_cancel_flag: Arc<AtomicBool>,
    pub batch_cancel_flag: Arc<AtomicBool>,
    pub last_failed_src_paths: Vec<PathBuf>,
    pub worker: Rc<BackgroundWorker>,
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
        let current = std::mem::take(&mut self.methods);
        if let Some(prev) = self.pipeline_history.undo(current) {
            self.last_text_edit_key = None;
            self.replace_methods_without_history(prev);
            self.sync_pipeline_history_ui(window);
            true
        } else {
            false
        }
    }

    pub fn redo_methods(&mut self, window: &AppWindow) -> bool {
        let current = std::mem::take(&mut self.methods);
        if let Some(next) = self.pipeline_history.redo(current) {
            self.last_text_edit_key = None;
            self.replace_methods_without_history(next);
            self.sync_pipeline_history_ui(window);
            true
        } else {
            false
        }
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
        let store = self.store.borrow();
        let job = PreviewJob {
            generation: 0,
            debounce_ms: self.config.debounce_ms,
            entries: store.entries.clone(),
            dirs: store.dirs.clone(),
            methods: self.methods.clone(),
            mode: self.batch_mode,
            target_dir: self.target_dir.clone(),
            policy: self.conflict_policy,
            check_disk: self.config.live_disk_check,
            pair_renaming: self.config.pair_renaming,
            collision_options: self.collision_options(),
            manual_overrides: store.manual_overrides.clone(),
            csv_table: self.csv_table.clone(),
        };
        self.worker.schedule_preview(job);
    }

    pub fn sync_csv_to_ui(&self, window: &AppWindow) {
        if let Some(tbl) = self.csv_table.as_deref() {
            window.set_csv_source_name(SharedString::from(tbl.source_name.as_str()));
            window.set_csv_row_count(i32::try_from(tbl.row_count()).unwrap_or(i32::MAX));
            window.set_csv_col_count(i32::try_from(tbl.col_count()).unwrap_or(i32::MAX));
            let hints: Vec<String> = tbl
                .headers
                .iter()
                .enumerate()
                .take(8)
                .map(|(i, h)| format!("<CSV:{}>={}", i + 1, h.trim()))
                .collect();
            window.set_csv_headers_hint(SharedString::from(hints.join("  ")));
            let preview_rows: Vec<CsvPreviewRow> = tbl
                .rows
                .iter()
                .enumerate()
                .take(50)
                .map(|(i, row)| CsvPreviewRow {
                    line_no: i32::try_from(i + 1).unwrap_or(i32::MAX),
                    summary: SharedString::from(row.join("  |  ")),
                })
                .collect();
            window.set_csv_preview_rows(ModelRc::new(VecModel::from(preview_rows)));
        } else {
            window.set_csv_source_name(SharedString::default());
            window.set_csv_row_count(0);
            window.set_csv_col_count(0);
            window.set_csv_headers_hint(SharedString::default());
            window.set_csv_preview_rows(ModelRc::default());
        }
    }

    pub fn sync_ext_chips_to_ui(&self, window: &AppWindow) {
        let chips: Vec<ExtChipItem> = self
            .store
            .borrow()
            .top_extensions(7)
            .into_iter()
            .map(|(ext, count)| ExtChipItem {
                ext: SharedString::from(ext),
                count: i32::try_from(count).unwrap_or(i32::MAX),
            })
            .collect();
        window.set_ext_chips(ModelRc::new(VecModel::from(chips)));
    }

    pub fn refresh_saved_presets_ui(&mut self, window: &AppWindow) {
        let dir = self.storage.presets_dir();
        let list = list_saved_presets(&dir);
        let ui_items: Vec<SavedPresetItem> = list
            .iter()
            .map(|p| SavedPresetItem {
                name: SharedString::from(p.name.as_str()),
                count: i32::try_from(p.method_count).unwrap_or(i32::MAX),
                summary: SharedString::from(p.summary.as_str()),
            })
            .collect();
        self.saved_presets_cache = list;
        window.set_saved_presets(ModelRc::new(VecModel::from(ui_items)));
    }

    pub fn update_regex_tester_ui(
        &self,
        window: &AppWindow,
        pattern: &str,
        repl: &str,
        sample: &str,
    ) {
        let (case_sensitive, occurrence) = self
            .regex_helper_target
            .and_then(|idx| self.methods.get(idx))
            .map_or((false, ReplaceOccurrence::All), |m| match &m.method {
                RenameMethod::Replace {
                    case_sensitive,
                    occurrence,
                    ..
                } => (*case_sensitive, *occurrence),
                RenameMethod::RemovePattern { case_sensitive, .. } => {
                    (*case_sensitive, ReplaceOccurrence::All)
                }
                _ => (false, ReplaceOccurrence::All),
            });

        match inspect_regex_match(pattern, repl, case_sensitive, occurrence, sample) {
            Ok(info) => {
                window.set_regex_test_error(SharedString::default());
                window.set_regex_test_match_count(
                    i32::try_from(info.match_count).unwrap_or(i32::MAX),
                );
                window.set_regex_test_result(SharedString::from(info.result_preview));
                let rows: Vec<RegexCaptureRow> = info
                    .captures
                    .into_iter()
                    .map(|c| RegexCaptureRow {
                        token: SharedString::from(c.token),
                        value: SharedString::from(c.value),
                    })
                    .collect();
                window.set_regex_test_captures(ModelRc::new(VecModel::from(rows)));
            }
            Err(err_msg) => {
                window.set_regex_test_error(SharedString::from(err_msg));
                window.set_regex_test_match_count(0);
                window.set_regex_test_result(SharedString::from(sample));
                window
                    .set_regex_test_captures(ModelRc::new(VecModel::<RegexCaptureRow>::default()));
            }
        }
    }

    pub fn existing_dedup_keys(&self) -> HashSet<(String, String)> {
        let store = self.store.borrow();
        let mut keys = HashSet::with_capacity(store.entries.len());
        for entry in &store.entries {
            if let Some(dir) = store.dirs.get(entry.dir_id) {
                keys.insert((normalize_dir_key(dir), normalize_name_key(&entry.name)));
            }
        }
        keys
    }

    pub fn scan_paths_incremental_async(&self, inputs: Vec<PathBuf>, options: ScanOptions) {
        if inputs.is_empty() {
            return;
        }
        self.worker.send(WorkerCommand::ScanPathsIncremental {
            inputs,
            options,
            existing_keys: self.existing_dedup_keys(),
        });
    }

    pub fn default_drop_scan_options(&self) -> ScanOptions {
        ScanOptions {
            recursive: self.config.drop_recursive,
            extensions: Vec::new(),
            include_files: true,
            include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
        }
    }

    pub fn show_toast(&self, window: &AppWindow, msg: impl Into<SharedString>) {
        window.set_toast_text(msg.into());
        let weak = window.as_weak();
        self.toast_timer
            .start(TimerMode::SingleShot, Duration::from_secs(4), move || {
                if let Some(w) = weak.upgrade() {
                    w.set_toast_text(SharedString::default());
                }
            });
    }

    pub fn persist_config(&mut self) {
        if self.config.restore_last_pipeline {
            self.config.last_methods = self.methods.clone();
        } else {
            self.config.last_methods.clear();
        }
        // Best-effort persistence on UI state changes; read-only environments remain usable.
        drop(self.config.save_to(&self.storage.config_path()));
    }

    pub fn to_settings_data(&self) -> SettingsData {
        SettingsData {
            remember_window_geometry: self.config.remember_window_geometry,
            restore_last_pipeline: self.config.restore_last_pipeline,
            confirm_before_batch: self.config.confirm_before_batch,
            clear_after_batch: self.config.clear_after_batch,
            debounce_ms: i32::try_from(self.config.debounce_ms).unwrap_or(70),
            conflict_sep_idx: self.config.conflict_sep_index(),
            conflict_start: i32::try_from(self.config.conflict_start).unwrap_or(1),
            conflict_pad: i32::try_from(self.config.conflict_pad).unwrap_or(1),
            illegal_char_policy: self.config.illegal_char_policy.to_index(),
            illegal_char_repl: SharedString::from(self.config.illegal_char_replacement.as_str()),
            natural_sort: self.config.natural_sort,
            pair_renaming: self.config.pair_renaming,
            drop_recursive: self.config.drop_recursive,
            drop_include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
            undo_max_batches: i32::try_from(self.config.undo_max_batches).unwrap_or(50),
            undo_retention_days: i32::try_from(self.config.undo_retention_days).unwrap_or(30),
            live_disk_check: self.config.live_disk_check,
            context_menu_registered: is_context_menu_registered(),
            portable_mode: self.storage.is_portable(),
            portable_forced_cli: self.storage.is_forced_by_cli(),
            config_path_display: SharedString::from(self.storage.display_config_path()),
            auto_check_updates: self.config.auto_check_updates,
            current_version: SharedString::from(CURRENT_VERSION),
        }
    }

    pub fn apply_settings_data(&mut self, data: &SettingsData) {
        self.config.remember_window_geometry = data.remember_window_geometry;
        self.config.restore_last_pipeline = data.restore_last_pipeline;
        self.config.confirm_before_batch = data.confirm_before_batch;
        self.config.clear_after_batch = data.clear_after_batch;
        self.config.debounce_ms = u64::try_from(data.debounce_ms.clamp(20, 400)).unwrap_or(70);
        self.config.set_conflict_sep_index(data.conflict_sep_idx);
        self.config.conflict_start = usize::try_from(data.conflict_start.clamp(1, 99)).unwrap_or(1);
        self.config.conflict_pad = usize::try_from(data.conflict_pad.clamp(1, 4)).unwrap_or(1);
        self.config.illegal_char_policy = IllegalCharPolicy::from_index(data.illegal_char_policy);
        self.config.illegal_char_replacement = data.illegal_char_repl.to_string();
        self.config.natural_sort = data.natural_sort;
        self.config.pair_renaming = data.pair_renaming;
        self.config.drop_recursive = data.drop_recursive;
        self.config.drop_include_dirs = data.drop_include_dirs;
        self.config.ignore_system_hidden = data.ignore_system_hidden;
        self.config.undo_max_batches =
            usize::try_from(data.undo_max_batches.clamp(5, 500)).unwrap_or(50);
        self.config.undo_retention_days =
            u64::try_from(data.undo_retention_days.clamp(1, 365)).unwrap_or(30);
        self.config.live_disk_check = data.live_disk_check;
        self.config.auto_check_updates = data.auto_check_updates;

        self.undo_store = UndoStore::with_dir(self.storage.undo_dir()).with_limits(
            self.config.undo_max_batches,
            self.config.undo_retention_days,
        );
        {
            let mut store = self.store.borrow_mut();
            store.natural_sort = self.config.natural_sort;
            store.rebuild_view_indices();
        }
        self.table_model.notify_reset();
        self.persist_config();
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
            self.loaded_undo_batch = None;
            self.undo_selected_flags.clear();
            self.undo_checks.clear();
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

    /// Runs the actual batch execution after confirmation (performs a full disk safety check if live check was off).
    pub fn dispatch_batch_execution(&self, window: &AppWindow) {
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

fn build_undo_op_row(
    op: &barenamer::core::executor::BatchOperation,
    check: &UndoItemCheck,
    selected: bool,
) -> UndoOpRow {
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
