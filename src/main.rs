#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod ui_bridge;

use chrono::{Local, TimeZone};
use barenamer::core::collision::{
    CollisionOptions, normalize_dir_key, normalize_name_key, resolve_collisions_with_options,
};
use barenamer::core::config::{AppConfig, IllegalCharPolicy, StorageLayout, StorageMode};
use barenamer::core::executor::collect_operations;
use barenamer::core::metadata::MetadataCache;
use barenamer::core::model::{
    ApplyTo, BatchMode, ConflictPolicy, DirPool, FileEntry, PreviewResult, SortDirection,
};
use barenamer::core::pipeline::{CompiledPipeline, MethodNode, RenameMethod, ReplaceOccurrence};
use barenamer::core::preset::{
    PresetFile, SavedPresetInfo, delete_saved_preset, list_saved_presets, load_preset,
    save_named_preset, save_preset,
};
use barenamer::core::regex_tools::inspect_regex_match;
use barenamer::core::scanner::ScanOptions;
use barenamer::core::shell_ext::{
    is_context_menu_registered, refresh_context_menu_if_registered, register_context_menu,
    unregister_context_menu,
};
use barenamer::core::undo::{UndoBatch, UndoItemCheck, UndoStore};
use barenamer::core::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateCheckResult, apply_staged_executable,
    cleanup_update_artifacts,
};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use ui_bridge::clipboard;
use ui_bridge::drag_drop::{apply_saved_window_geometry, attach_window_hooks};
use ui_bridge::file_dialog;
use ui_bridge::method_mapper::{
    append_tag_to_field, apply_flag_edit, apply_int_edit, apply_regex_recipe_to_node,
    apply_text_edit, build_quick_starter, build_regex_recipes, build_tag_catalog_for_category,
    default_method_node, to_card_data,
};
use ui_bridge::single_instance::{InstanceRole, acquire_or_forward, start_ipc_listener};
use ui_bridge::table_model::{
    PreviewTableModel, TableStore, apply_stats_to_window, sort_column_from_id,
    status_filter_from_id, sync_inspector_to_window,
};
use ui_bridge::update_runner::{UpdateEvent, spawn_update_check, spawn_update_download};
use ui_bridge::worker::{BackgroundWorker, PreviewJob, WorkerCommand, WorkerEvent};

thread_local! {
    static UI_STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
}

/// UI-thread controller state (thin coordinator delegating heavy work to `BackgroundWorker`).
struct AppState {
    storage: StorageLayout,
    config: AppConfig,
    store: Rc<RefCell<TableStore>>,
    table_model: Rc<PreviewTableModel>,
    methods_model: Rc<VecModel<MethodCardData>>,
    methods: Vec<MethodNode>,
    next_method_id: u32,
    next_file_id: u32,
    batch_mode: BatchMode,
    conflict_policy: ConflictPolicy,
    target_dir: Option<PathBuf>,
    undo_store: UndoStore,
    loaded_undo_batch: Option<UndoBatch>,
    undo_selected_flags: Vec<bool>,
    undo_checks: Vec<UndoItemCheck>,
    last_recorded_batch_id: Option<String>,
    saved_presets_cache: Vec<SavedPresetInfo>,
    tag_browser_target: Option<(usize, String)>,
    regex_helper_target: Option<usize>,
    pending_import_paths: Vec<PathBuf>,
    import_coalesce_timer: Timer,
    toast_timer: Timer,
    available_update: Option<ReleaseInfo>,
    update_check_in_flight: bool,
    update_cancel_flag: Arc<AtomicBool>,
    worker: Rc<BackgroundWorker>,
}

impl AppState {
    fn sync_methods_to_ui(&self) {
        let cards: Vec<MethodCardData> = self.methods.iter().map(to_card_data).collect();
        self.methods_model.set_vec(cards);
    }

    fn collision_options(&self) -> CollisionOptions {
        CollisionOptions {
            conflict_sep: self.config.conflict_sep.clone(),
            conflict_start: self.config.conflict_start,
            conflict_pad: self.config.conflict_pad,
            illegal_char_policy: self.config.illegal_char_policy,
            illegal_char_replacement: self.config.illegal_char_replacement.clone(),
        }
    }

    fn trigger_preview(&self) {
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
        };
        self.worker.schedule_preview(job);
    }

    fn sync_ext_chips_to_ui(&self, window: &AppWindow) {
        let chips: Vec<ExtChipItem> = self
            .store
            .borrow()
            .top_extensions(7)
            .into_iter()
            .map(|(ext, count)| ExtChipItem {
                ext: SharedString::from(ext),
                count: count as i32,
            })
            .collect();
        window.set_ext_chips(ModelRc::new(VecModel::from(chips)));
    }

    fn refresh_saved_presets_ui(&mut self, window: &AppWindow) {
        let dir = self.storage.presets_dir();
        let list = list_saved_presets(&dir);
        let ui_items: Vec<SavedPresetItem> = list
            .iter()
            .map(|p| SavedPresetItem {
                name: SharedString::from(p.name.as_str()),
                count: p.method_count as i32,
                summary: SharedString::from(p.summary.as_str()),
            })
            .collect();
        self.saved_presets_cache = list;
        window.set_saved_presets(ModelRc::new(VecModel::from(ui_items)));
    }

    fn update_regex_tester_ui(&self, window: &AppWindow, pattern: &str, repl: &str, sample: &str) {
        let (case_sensitive, occurrence) = self
            .regex_helper_target
            .and_then(|idx| self.methods.get(idx))
            .map(|m| match &m.method {
                RenameMethod::Replace {
                    case_sensitive,
                    occurrence,
                    ..
                } => (*case_sensitive, *occurrence),
                RenameMethod::RemovePattern { case_sensitive, .. } => {
                    (*case_sensitive, ReplaceOccurrence::All)
                }
                _ => (false, ReplaceOccurrence::All),
            })
            .unwrap_or((false, ReplaceOccurrence::All));

        match inspect_regex_match(pattern, repl, case_sensitive, occurrence, sample) {
            Ok(info) => {
                window.set_regex_test_error(SharedString::default());
                window.set_regex_test_match_count(info.match_count as i32);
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
                window.set_regex_test_captures(ModelRc::new(VecModel::<RegexCaptureRow>::default()));
            }
        }
    }

    fn existing_dedup_keys(&self) -> HashSet<(String, String)> {
        let store = self.store.borrow();
        let mut keys = HashSet::with_capacity(store.entries.len());
        for entry in &store.entries {
            if let Some(dir) = store.dirs.get(entry.dir_id) {
                keys.insert((normalize_dir_key(dir), normalize_name_key(&entry.name)));
            }
        }
        keys
    }

    fn scan_paths_incremental_async(&self, inputs: Vec<PathBuf>, options: ScanOptions) {
        if inputs.is_empty() {
            return;
        }
        self.worker.send(WorkerCommand::ScanPathsIncremental {
            inputs,
            options,
            existing_keys: self.existing_dedup_keys(),
        });
    }

    fn default_drop_scan_options(&self) -> ScanOptions {
        ScanOptions {
            recursive: self.config.drop_recursive,
            extensions: Vec::new(),
            include_files: true,
            include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
        }
    }

    fn show_toast(&self, window: &AppWindow, msg: impl Into<SharedString>) {
        window.set_toast_text(msg.into());
        let weak = window.as_weak();
        self.toast_timer
            .start(TimerMode::SingleShot, Duration::from_secs(4), move || {
                if let Some(w) = weak.upgrade() {
                    w.set_toast_text(SharedString::default());
                }
            });
    }

    fn persist_config(&mut self) {
        if self.config.restore_last_pipeline {
            self.config.last_methods = self.methods.clone();
        } else {
            self.config.last_methods.clear();
        }
        let _ = self.config.save_to(&self.storage.config_path());
    }

    fn to_settings_data(&self) -> SettingsData {
        SettingsData {
            remember_window_geometry: self.config.remember_window_geometry,
            restore_last_pipeline: self.config.restore_last_pipeline,
            confirm_before_batch: self.config.confirm_before_batch,
            clear_after_batch: self.config.clear_after_batch,
            debounce_ms: self.config.debounce_ms as i32,
            conflict_sep_idx: self.config.conflict_sep_index(),
            conflict_start: self.config.conflict_start as i32,
            conflict_pad: self.config.conflict_pad as i32,
            illegal_char_policy: self.config.illegal_char_policy.to_index(),
            illegal_char_repl: SharedString::from(self.config.illegal_char_replacement.as_str()),
            natural_sort: self.config.natural_sort,
            pair_renaming: self.config.pair_renaming,
            drop_recursive: self.config.drop_recursive,
            drop_include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
            undo_max_batches: self.config.undo_max_batches as i32,
            undo_retention_days: self.config.undo_retention_days as i32,
            live_disk_check: self.config.live_disk_check,
            context_menu_registered: is_context_menu_registered(),
            portable_mode: self.storage.is_portable(),
            portable_forced_cli: self.storage.is_forced_by_cli(),
            config_path_display: SharedString::from(self.storage.display_config_path()),
            auto_check_updates: self.config.auto_check_updates,
            current_version: SharedString::from(CURRENT_VERSION),
        }
    }

    fn apply_settings_data(&mut self, data: SettingsData) {
        self.config.remember_window_geometry = data.remember_window_geometry;
        self.config.restore_last_pipeline = data.restore_last_pipeline;
        self.config.confirm_before_batch = data.confirm_before_batch;
        self.config.clear_after_batch = data.clear_after_batch;
        self.config.debounce_ms = (data.debounce_ms.clamp(20, 400)) as u64;
        self.config.set_conflict_sep_index(data.conflict_sep_idx);
        self.config.conflict_start = data.conflict_start.clamp(1, 99) as usize;
        self.config.conflict_pad = data.conflict_pad.clamp(1, 4) as usize;
        self.config.illegal_char_policy = IllegalCharPolicy::from_index(data.illegal_char_policy);
        self.config.illegal_char_replacement = data.illegal_char_repl.to_string();
        self.config.natural_sort = data.natural_sort;
        self.config.pair_renaming = data.pair_renaming;
        self.config.drop_recursive = data.drop_recursive;
        self.config.drop_include_dirs = data.drop_include_dirs;
        self.config.ignore_system_hidden = data.ignore_system_hidden;
        self.config.undo_max_batches = data.undo_max_batches.clamp(5, 500) as usize;
        self.config.undo_retention_days = data.undo_retention_days.clamp(1, 365) as u64;
        self.config.live_disk_check = data.live_disk_check;
        self.config.auto_check_updates = data.auto_check_updates;

        self.undo_store = UndoStore::with_dir(self.storage.undo_dir())
            .with_limits(self.config.undo_max_batches, self.config.undo_retention_days);
        {
            let mut store = self.store.borrow_mut();
            store.natural_sort = self.config.natural_sort;
            store.rebuild_view_indices();
        }
        self.table_model.notify_reset();
        self.persist_config();
    }

    fn refresh_undo_badge(&self, window: &AppWindow) {
        let count = self
            .undo_store
            .list_batches()
            .map(|v| v.len())
            .unwrap_or(0);
        window.set_undo_count(count as i32);
    }

    fn populate_undo_dialog(&mut self, window: &AppWindow) {
        let headers = self.undo_store.list_batches().unwrap_or_default();
        let items: Vec<UndoBatchItem> = headers
            .iter()
            .map(|h| UndoBatchItem {
                batch_id: SharedString::from(h.batch_id.as_str()),
                time_text: SharedString::from(format_unix_time(h.timestamp_unix)),
                mode_text: SharedString::from(batch_mode_label(h.mode)),
                item_count: h.item_count as i32,
            })
            .collect();
        window.set_undo_batches(ModelRc::new(VecModel::from(items)));
        if !headers.is_empty() {
            self.select_undo_batch(window, 0);
        } else {
            self.loaded_undo_batch = None;
            self.undo_selected_flags.clear();
            self.undo_checks.clear();
            window.set_undo_selected_batch(-1);
            window.set_undo_ops(ModelRc::new(VecModel::<UndoOpRow>::default()));
            window.set_undo_selected_count(0);
        }
    }

    fn select_undo_batch(&mut self, window: &AppWindow, batch_idx: usize) {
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

        let selected_flags: Vec<bool> = checks
            .iter()
            .map(|c| *c == UndoItemCheck::Ready)
            .collect();

        self.loaded_undo_batch = Some(batch);
        self.undo_checks = checks;
        self.undo_selected_flags = selected_flags;
        window.set_undo_selected_batch(batch_idx as i32);
        self.sync_undo_ops_to_ui(window);
    }

    fn sync_undo_ops_to_ui(&self, window: &AppWindow) {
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
                let selected = *self.undo_selected_flags.get(i).unwrap_or(&false)
                    && check == UndoItemCheck::Ready;
                if selected {
                    selected_count += 1;
                }
                let (check_code, check_text) = match check {
                    UndoItemCheck::Ready => (0, "可安全還原"),
                    UndoItemCheck::MissingCurrentFile => (1, "檔案不存在"),
                    UndoItemCheck::TargetAlreadyExists => (2, "原路徑被佔用"),
                };
                let src_name = op
                    .src
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dst_name = op
                    .dst
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let dir_text = op
                    .src
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                UndoOpRow {
                    selected,
                    src_name: SharedString::from(src_name),
                    dst_name: SharedString::from(dst_name),
                    dir_text: SharedString::from(dir_text),
                    check_code,
                    check_text: SharedString::from(check_text),
                }
            })
            .collect();
        window.set_undo_ops(ModelRc::new(VecModel::from(rows)));
        window.set_undo_selected_count(selected_count);
    }

    /// Runs the actual batch execution after confirmation (performs a full disk safety check if live check was off).
    fn dispatch_batch_execution(&self, window: &AppWindow) {
        if !self.config.live_disk_check {
            // Always verify disk collisions right before executing on disk!
            {
                let mut store = self.store.borrow_mut();
                let TableStore {
                    entries,
                    dirs,
                    previews,
                    ..
                } = &mut *store;
                let _ = resolve_collisions_with_options(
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

        let store = self.store.borrow();

        match collect_operations(
            &store.entries,
            &store.dirs,
            &store.previews,
            self.batch_mode,
            self.target_dir.as_deref(),
        ) {
            Ok(ops) if !ops.is_empty() => {
                window.set_is_busy(true);
                window.set_show_progress(true);
                window.set_progress_done(false);
                window.set_progress_can_quick_undo(false);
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
                });
            }
            Ok(_) => {
                self.show_toast(window, "目前沒有需要變更的檔案");
            }
            Err(e) => {
                self.show_toast(window, format!("無法執行：{e}"));
            }
        }
    }
}

/// Coalesces bursts of dropped or Explorer-IPC paths inside a 100ms single-shot window.
fn enqueue_coalesced_paths(state_rc: &Rc<RefCell<AppState>>, paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    let state_for_timer = Rc::clone(state_rc);
    let mut s = state_rc.borrow_mut();
    s.pending_import_paths.extend(paths);
    s.import_coalesce_timer
        .start(TimerMode::SingleShot, Duration::from_millis(100), move || {
            let mut st = state_for_timer.borrow_mut();
            let batch = std::mem::take(&mut st.pending_import_paths);
            let opts = st.default_drop_scan_options();
            st.scan_paths_incremental_async(batch, opts);
        });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--register-context-menu") {
        if let Ok(exe) = std::env::current_exe() {
            let _ = register_context_menu(&exe);
        }
        return;
    }
    if args.iter().any(|a| a == "--unregister-context-menu") {
        let _ = unregister_context_menu();
        return;
    }

    let audit_report_path: Option<PathBuf> = args
        .windows(2)
        .find(|w| w[0] == "--audit-mem")
        .map(|w| PathBuf::from(&w[1]));

    let startup_paths: Vec<PathBuf> = if audit_report_path.is_some() {
        Vec::new()
    } else {
        args.iter()
            .filter(|a| !a.starts_with("--"))
            .map(PathBuf::from)
            .collect()
    };

    let is_post_update_relaunch = args.iter().any(|a| a == "--updated");
    let ipc_listener = if audit_report_path.is_none() {
        match acquire_or_forward(&startup_paths, is_post_update_relaunch) {
            InstanceRole::Primary(listener) => Some(listener),
            InstanceRole::ForwardedToExisting => return,
        }
    } else {
        None
    };

    // Immediately start accepting IPC paths BEFORE Slint initializes so simultaneous Explorer
    // multi-select launches never drop a single path while AppWindow is constructing.
    let early_ipc_buffer: std::sync::Arc<std::sync::Mutex<Vec<PathBuf>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let ui_ready = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let weak_slot: std::sync::Arc<std::sync::Mutex<Option<slint::Weak<AppWindow>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));

    if let Some(listener) = ipc_listener {
        let early_buf = std::sync::Arc::clone(&early_ipc_buffer);
        let ready_flag = std::sync::Arc::clone(&ui_ready);
        let weak_holder = std::sync::Arc::clone(&weak_slot);
        start_ipc_listener(listener, move |paths| {
            if !ready_flag.load(std::sync::atomic::Ordering::Acquire) {
                if let Ok(mut buf) = early_buf.lock() {
                    buf.extend(paths);
                }
                return;
            }
            let weak_opt = weak_holder.lock().ok().and_then(|g| g.clone());
            let _ = slint::invoke_from_event_loop(move || {
                let state_opt = UI_STATE.with(|cell| cell.borrow().clone());
                if let Some(st) = state_opt {
                    if let Some(window) = weak_opt.as_ref().and_then(|w| w.upgrade()) {
                        st.borrow()
                            .show_toast(&window, format!("已從右鍵選單接收 {} 個項目", paths.len()));
                    }
                    enqueue_coalesced_paths(&st, paths);
                }
            });
        });
    }

    // Automatically upgrade any previously registered context menu & clean up leftover `.old`/`.new` update files.
    if audit_report_path.is_none()
        && let Ok(exe) = std::env::current_exe()
    {
        cleanup_update_artifacts(&exe);
        refresh_context_menu_if_registered(&exe);
    }

    let force_portable_cli = args.iter().any(|a| a == "--portable");
    let storage = StorageLayout::detect_runtime(force_portable_cli);

    let config = if audit_report_path.is_some() {
        AppConfig::default()
    } else {
        AppConfig::load_from(&storage.config_path())
    };

    let app = AppWindow::new().expect("failed to initialize Slint AppWindow");
    app.set_portable_mode(storage.is_portable());
    let weak_app = app.as_weak();
    if let Ok(mut g) = weak_slot.lock() {
        *g = Some(weak_app.clone());
    }

    let (_, _, saved_left) = config.sanitized_dimensions();
    app.set_left_panel_width(saved_left);
    apply_saved_window_geometry(&app, &config);

    let initial_store = TableStore {
        natural_sort: config.natural_sort,
        ..Default::default()
    };
    let store = Rc::new(RefCell::new(initial_store));
    let table_model = Rc::new(PreviewTableModel::new(Rc::clone(&store)));
    let methods_model = Rc::new(VecModel::<MethodCardData>::default());

    app.set_preview_rows(ModelRc::from(table_model.clone()));
    app.set_methods(ModelRc::from(methods_model.clone()));
    app.set_tag_catalog(ModelRc::new(VecModel::from(build_tag_catalog_for_category(0))));
    app.set_regex_recipes(ModelRc::new(VecModel::from(build_regex_recipes())));

    let weak_for_worker = weak_app.clone();
    let worker = Rc::new(BackgroundWorker::spawn(move |event| {
        let weak = weak_for_worker.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(window) = weak.upgrade() else { return };
            let state_opt = UI_STATE.with(|cell| cell.borrow().clone());
            if let Some(state_rc) = state_opt {
                handle_worker_event(&window, &state_rc, event);
            }
        });
    }));

    let restored_methods = if config.restore_last_pipeline {
        config.last_methods.clone()
    } else {
        Vec::new()
    };
    let next_method_id = restored_methods
        .iter()
        .map(|m| m.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let undo_store = UndoStore::with_dir(storage.undo_dir())
        .with_limits(config.undo_max_batches, config.undo_retention_days);

    let state = Rc::new(RefCell::new(AppState {
        storage,
        config,
        store,
        table_model,
        methods_model,
        methods: restored_methods,
        next_method_id,
        next_file_id: 1,
        batch_mode: BatchMode::Rename,
        conflict_policy: ConflictPolicy::Fail,
        target_dir: None,
        undo_store,
        loaded_undo_batch: None,
        undo_selected_flags: Vec::new(),
        undo_checks: Vec::new(),
        last_recorded_batch_id: None,
        saved_presets_cache: Vec::new(),
        tag_browser_target: None,
        regex_helper_target: None,
        pending_import_paths: Vec::new(),
        import_coalesce_timer: Timer::default(),
        toast_timer: Timer::default(),
        available_update: None,
        update_check_in_flight: false,
        update_cancel_flag: Arc::new(AtomicBool::new(false)),
        worker,
    }));
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(Rc::clone(&state));
    });

    {
        let s = state.borrow();
        s.sync_methods_to_ui();
        s.refresh_undo_badge(&app);
    }

    wire_ui_callbacks(&app, &state);

    // Native OS Drag-and-Drop + Window Geometry Persistence + Save on Close
    {
        let st_drop = Rc::clone(&state);
        let st_geom = Rc::clone(&state);
        let st_close = Rc::clone(&state);
        let is_audit = audit_report_path.is_some();
        attach_window_hooks(
            &app,
            move |path| {
                enqueue_coalesced_paths(&st_drop, vec![path]);
            },
            move |geom| {
                if is_audit {
                    return;
                }
                let mut s = st_geom.borrow_mut();
                if s.config.remember_window_geometry {
                    s.config.window_maximized = geom.maximized;
                    if !geom.maximized && geom.width >= 600.0 && geom.height >= 400.0 {
                        s.config.window_width = geom.width;
                        s.config.window_height = geom.height;
                        if geom.x.is_some() && geom.y.is_some() {
                            s.config.window_x = geom.x;
                            s.config.window_y = geom.y;
                        }
                    }
                }
            },
            move || {
                if !is_audit {
                    st_close.borrow_mut().persist_config();
                }
            },
        );
    }

    // Mark UI ready for live IPC and flush any paths received during window startup + CLI args!
    ui_ready.store(true, std::sync::atomic::Ordering::Release);
    let mut initial_paths = startup_paths;
    if let Ok(mut buf) = early_ipc_buffer.lock() {
        initial_paths.append(&mut *buf);
    }
    if !initial_paths.is_empty() {
        enqueue_coalesced_paths(&state, initial_paths);
    }

    let is_audit_mode = audit_report_path.is_some();
    if is_post_update_relaunch {
        state
            .borrow()
            .show_toast(&app, format!("已成功更新至 v{CURRENT_VERSION}"));
    }

    // Silent background update check 1.5s after launch when enabled.
    let _startup_update_timer = if !is_audit_mode && state.borrow().config.auto_check_updates {
        let t = Timer::default();
        let weak_upd = app.as_weak();
        let st_upd = Rc::clone(&state);
        t.start(TimerMode::SingleShot, Duration::from_millis(1500), move || {
            if let Some(w) = weak_upd.upgrade() {
                dispatch_update_check(&w, &st_upd, false);
            }
        });
        Some(t)
    } else {
        None
    };

    let _audit_timer = audit_report_path.map(|report_path| {
        schedule_memory_audit(&app, Rc::clone(&state), report_path)
    });

    app.run().expect("Slint event loop failed");

    if !is_audit_mode {
        state.borrow_mut().persist_config();
    }
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

fn wire_ui_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    // Draggable splitter width commit -> persist to config
    {
        let st = Rc::clone(state);
        app.on_splitter_committed(move |px| {
            let mut s = st.borrow_mut();
            s.config.left_panel_width = px.clamp(260.0, 580.0);
            s.persist_config();
        });
    }

    // Add Files
    {
        let st = Rc::clone(state);
        app.on_add_files(move || {
            if let Some(files) = file_dialog::pick_files("選擇要批量重命名的檔案") {
                let s = st.borrow();
                let opts = ScanOptions {
                    ignore_system_hidden: s.config.ignore_system_hidden,
                    ..ScanOptions::default()
                };
                s.scan_paths_incremental_async(files, opts);
            }
        });
    }

    // Open Add Folder dialog restoring last user options
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_add_folder(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = st.borrow();
            w.set_folder_opt_recursive(s.config.last_folder_recursive);
            w.set_folder_opt_extensions(SharedString::from(
                s.config.last_folder_extensions.as_str(),
            ));
            w.set_folder_opt_mode(s.config.last_folder_import_mode);
            w.set_show_add_folder(true);
        });
    }

    // Add Folder with recursive / extension / type options (persisted for next time!)
    {
        let st = Rc::clone(state);
        app.on_confirm_add_folder(move |recursive, ext_raw, import_mode| {
            {
                let mut s = st.borrow_mut();
                s.config.last_folder_recursive = recursive;
                s.config.last_folder_extensions = ext_raw.to_string();
                s.config.last_folder_import_mode = import_mode;
                s.persist_config();
            }
            if let Some(folder) = file_dialog::pick_folder("選擇要加入的資料夾") {
                let (include_files, include_dirs) = match import_mode {
                    1 => (false, true),
                    2 => (true, true),
                    _ => (true, false),
                };
                let s = st.borrow();
                let opts = ScanOptions {
                    recursive,
                    extensions: ScanOptions::parse_extensions(ext_raw.as_str()),
                    include_files,
                    include_dirs,
                    ignore_system_hidden: s.config.ignore_system_hidden,
                };
                s.scan_paths_incremental_async(vec![folder], opts);
            }
        });
    }

    // Clear List (releases memory cleanly)
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_clear_list(move || {
            let mut s = st.borrow_mut();
            s.store.borrow_mut().clear_and_shrink();
            s.table_model.notify_reset();
            s.worker.send(WorkerCommand::ClearCache);
            s.next_file_id = 1;
            if let Some(w) = weak.upgrade() {
                s.sync_ext_chips_to_ui(&w);
                apply_stats_to_window(&w, 0, 0, 0, 0, 0.0, !s.methods.is_empty());
                sync_inspector_to_window(&w, &s.store.borrow());
                s.show_toast(&w, "已清空列表並釋放記憶體");
            }
        });
    }

    // Batch Mode
    {
        let st = Rc::clone(state);
        app.on_batch_mode_changed(move |v| {
            let mut s = st.borrow_mut();
            s.batch_mode = match v {
                1 => BatchMode::Copy,
                2 => BatchMode::Move,
                _ => BatchMode::Rename,
            };
            s.trigger_preview();
        });
    }

    // Conflict Policy
    {
        let st = Rc::clone(state);
        app.on_conflict_policy_changed(move |v| {
            let mut s = st.borrow_mut();
            s.conflict_policy = match v {
                1 => ConflictPolicy::AppendNumber,
                2 => ConflictPolicy::Ignore,
                _ => ConflictPolicy::Fail,
            };
            s.trigger_preview();
        });
    }

    // Target Directory
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_browse_target_dir(move || {
            if let Some(dir) = file_dialog::pick_folder("選擇目標資料夾") {
                if let Some(w) = weak.upgrade() {
                    w.set_target_dir(SharedString::from(dir.to_string_lossy().as_ref()));
                }
                let mut s = st.borrow_mut();
                s.target_dir = Some(dir);
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_target_dir_edited(move |txt| {
            let mut s = st.borrow_mut();
            let trimmed = txt.trim();
            s.target_dir = if trimmed.is_empty() {
                None
            } else {
                Some(PathBuf::from(trimmed))
            };
            s.trigger_preview();
        });
    }

    // Built-in Preset Manager + JSON Import/Export
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_preset_manager(move || {
            let Some(w) = weak.upgrade() else { return };
            st.borrow_mut().refresh_saved_presets_ui(&w);
            w.set_show_preset_manager(true);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_save_named_preset(move |name| {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let dir = s.storage.presets_dir();
            let methods = s.methods.clone();
            match save_named_preset(&dir, name.as_str(), methods) {
                Ok(_) => {
                    s.refresh_saved_presets_ui(&w);
                    s.show_toast(&w, format!("已儲存常用預設：{}", name.trim()));
                }
                Err(e) => {
                    s.show_toast(&w, format!("儲存預設失敗：{e}"));
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_apply_saved_preset(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(info) = s.saved_presets_cache.get(idx as usize).cloned() else {
                return;
            };
            match load_preset(&info.path) {
                Ok(preset) => {
                    s.methods = preset.methods;
                    s.next_method_id = s
                        .methods
                        .iter()
                        .map(|m| m.id)
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                    s.sync_methods_to_ui();
                    s.trigger_preview();
                    s.show_toast(&w, format!("已套用預設：{}", preset.name));
                }
                Err(e) => {
                    s.show_toast(&w, format!("載入預設失敗：{e}"));
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_delete_saved_preset(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let Some(info) = s.saved_presets_cache.get(idx as usize).cloned() else {
                return;
            };
            let dir = s.storage.presets_dir();
            match delete_saved_preset(&dir, &info.path) {
                Ok(()) => {
                    s.refresh_saved_presets_ui(&w);
                    s.show_toast(&w, format!("已刪除預設：{}", info.name));
                }
                Err(e) => {
                    s.show_toast(&w, format!("刪除失敗：{e}"));
                }
            }
        });
    }

    // Presets Save / Load (.json file export / import)
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_save_preset(move || {
            if let Some(path) = file_dialog::save_json_file("儲存預設方案 (.json)", "preset.json") {
                let s = st.borrow();
                let name = path
                    .file_stem()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "預設方案".to_string());
                let preset = PresetFile::new(name, s.methods.clone());
                let msg = match save_preset(&path, &preset) {
                    Ok(()) => format!("已儲存預設方案：{}", path.display()),
                    Err(e) => format!("儲存失敗：{e}"),
                };
                if let Some(w) = weak.upgrade() {
                    s.show_toast(&w, msg);
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_load_preset(move || {
            if let Some(path) = file_dialog::pick_json_file("載入預設方案 (.json)") {
                match load_preset(&path) {
                    Ok(preset) => {
                        let mut s = st.borrow_mut();
                        s.methods = preset.methods;
                        s.next_method_id = s
                            .methods
                            .iter()
                            .map(|m| m.id)
                            .max()
                            .unwrap_or(0)
                            .saturating_add(1);
                        s.sync_methods_to_ui();
                        s.trigger_preview();
                        if let Some(w) = weak.upgrade() {
                            s.show_toast(&w, format!("已載入預設：{}", preset.name));
                        }
                    }
                    Err(e) => {
                        if let Some(w) = weak.upgrade() {
                            st.borrow().show_toast(&w, format!("載入失敗：{e}"));
                        }
                    }
                }
            }
        });
    }

    // Dedicated Settings Dialog Callbacks
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_settings(move || {
            let Some(w) = weak.upgrade() else { return };
            let draft = st.borrow().to_settings_data();
            w.set_settings_draft(draft);
            w.set_show_settings(true);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_save_settings(move |draft| {
            let mut s = st.borrow_mut();
            s.apply_settings_data(draft);
            s.trigger_preview();
            if let Some(w) = weak.upgrade() {
                s.refresh_undo_badge(&w);
                s.show_toast(&w, "系統設定已儲存並套用");
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_toggle_context_menu(move || {
            let Some(w) = weak.upgrade() else { return };
            let currently_registered = is_context_menu_registered();
            let result = if currently_registered {
                unregister_context_menu().map(|()| (false, "已移除 Windows 右鍵選單項目"))
            } else {
                match std::env::current_exe() {
                    Ok(exe) => register_context_menu(&exe)
                        .map(|()| (true, "已註冊至 Windows 檔案／資料夾右鍵選單")),
                    Err(e) => Err(barenamer::core::error::CoreError::Registry(e.to_string())),
                }
            };
            match result {
                Ok((registered, msg)) => {
                    let mut draft = w.get_settings_draft();
                    draft.context_menu_registered = registered;
                    w.set_settings_draft(draft);
                    st.borrow().show_toast(&w, msg);
                }
                Err(e) => {
                    st.borrow()
                        .show_toast(&w, format!("右鍵選單設定失敗：{e}"));
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_toggle_portable_mode(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let target_mode = if s.storage.is_portable() {
                StorageMode::Standard
            } else {
                StorageMode::Portable
            };
            if s.config.restore_last_pipeline {
                s.config.last_methods = s.methods.clone();
            } else {
                s.config.last_methods.clear();
            }
            match s.storage.switch_mode(target_mode, &s.config) {
                Ok(new_layout) => {
                    s.storage = new_layout;
                    s.undo_store = UndoStore::with_dir(s.storage.undo_dir())
                        .with_limits(s.config.undo_max_batches, s.config.undo_retention_days);
                    w.set_portable_mode(s.storage.is_portable());
                    let mut draft = w.get_settings_draft();
                    draft.portable_mode = s.storage.is_portable();
                    draft.portable_forced_cli = s.storage.is_forced_by_cli();
                    draft.config_path_display =
                        SharedString::from(s.storage.display_config_path());
                    w.set_settings_draft(draft);
                    s.refresh_undo_badge(&w);
                    let msg = if s.storage.is_portable() {
                        format!(
                            "已啟用便攜模式：設定與撤銷日誌已移至 {}",
                            s.storage.active_data_dir().display()
                        )
                    } else {
                        "已切回本機模式（%LOCALAPPDATA%\\BaRenamer）".to_string()
                    };
                    s.show_toast(&w, msg);
                }
                Err(e) => {
                    s.show_toast(&w, format!("切換便攜模式失敗：{e}"));
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_open_config_folder(move || {
            let dir = st.borrow().storage.active_data_dir();
            let _ = std::fs::create_dir_all(&dir);
            open_in_explorer(&dir, false);
        });
    }
    // Auto-Update Callbacks
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_check_for_updates(move || {
            let Some(w) = weak.upgrade() else { return };
            dispatch_update_check(&w, &st, true);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_update_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            let info_opt = st.borrow().available_update.clone();
            if let Some(info) = info_opt {
                open_update_dialog_for(&w, &info);
            } else {
                dispatch_update_check(&w, &st, true);
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_start_update_download(move || {
            let Some(w) = weak.upgrade() else { return };
            let (info_opt, cancel_flag) = {
                let s = st.borrow();
                s.update_cancel_flag.store(false, Ordering::Relaxed);
                (s.available_update.clone(), Arc::clone(&s.update_cancel_flag))
            };
            let Some(info) = info_opt else { return };
            let Ok(current_exe) = std::env::current_exe() else {
                w.set_update_error_text(SharedString::from("無法取得目前執行檔路徑"));
                return;
            };
            w.set_update_downloading(true);
            w.set_update_progress(0.0);
            w.set_update_error_text(SharedString::default());
            w.set_update_status_text(SharedString::from("正在連線至 GitHub 下載更新檔…"));

            let weak_cb = weak.clone();
            spawn_update_download(info, current_exe, cancel_flag, move |ev| {
                let w2 = weak_cb.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(win) = w2.upgrade() else { return };
                    let state_opt = UI_STATE.with(|cell| cell.borrow().clone());
                    if let Some(state_rc) = state_opt {
                        handle_update_event(&win, &state_rc, ev);
                    }
                });
            });
        });
    }
    {
        let st = Rc::clone(state);
        app.on_cancel_update_download(move || {
            st.borrow().update_cancel_flag.store(true, Ordering::Relaxed);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_skip_update_version(move || {
            let mut s = st.borrow_mut();
            if let Some(info) = s.available_update.clone() {
                s.config.skipped_update_version = info.tag_name.clone();
                s.persist_config();
                if let Some(w) = weak.upgrade() {
                    w.set_available_update_tag(SharedString::default());
                    s.show_toast(&w, format!("已略過版本 {}（之後仍可於設定手動檢查）", info.tag_name));
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_open_update_github(move || {
            let url = st
                .borrow()
                .available_update
                .as_ref()
                .map(|i| i.html_url.clone())
                .unwrap_or_else(|| "https://github.com/D9521/BaRenamer/releases".to_string());
            open_url_in_browser(&url);
        });
    }
    {
        let st = Rc::clone(state);
        app.on_open_undo_folder(move || {
            let dir = st.borrow().undo_store.root_dir().to_path_buf();
            let _ = std::fs::create_dir_all(&dir);
            open_in_explorer(&dir, false);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_clear_undo_history(move || {
            let s = st.borrow();
            let msg = match s.undo_store.clear_all() {
                Ok(()) => "已清除全部歷史撤銷日誌".to_string(),
                Err(e) => format!("清除失敗：{e}"),
            };
            if let Some(w) = weak.upgrade() {
                s.refresh_undo_badge(&w);
                s.show_toast(&w, msg);
            }
        });
    }

    // Method Pipeline Editing Callbacks (text edits NEVER reset methods_model -> zero focus loss!)
    {
        let st = Rc::clone(state);
        app.on_add_method(move |kind| {
            let mut s = st.borrow_mut();
            let id = s.next_method_id;
            s.next_method_id += 1;
            s.methods.push(default_method_node(id, kind));
            s.sync_methods_to_ui();
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_clear_methods(move || {
            let mut s = st.borrow_mut();
            s.methods.clear();
            s.sync_methods_to_ui();
            if let Some(w) = weak.upgrade() {
                w.set_regex_error_idx(-1);
                w.set_regex_error_msg(SharedString::default());
            }
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_apply_quick_starter(move |starter_id| {
            let mut s = st.borrow_mut();
            let mut next_id = s.next_method_id;
            let (label, nodes) = build_quick_starter(starter_id, &mut next_id);
            s.next_method_id = next_id;
            s.methods = nodes;
            s.sync_methods_to_ui();
            s.trigger_preview();
            if let Some(w) = weak.upgrade() {
                s.show_toast(&w, format!("已套用快速範本：{label}"));
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_toggle_collapse_all(move || {
            let mut s = st.borrow_mut();
            let any_expanded = s.methods.iter().any(|m| !m.collapsed);
            for m in &mut s.methods {
                m.collapsed = any_expanded;
            }
            s.sync_methods_to_ui();
            if let Some(w) = weak.upgrade() {
                w.set_all_methods_collapsed(any_expanded);
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_toggle_all_methods(move || {
            let mut s = st.borrow_mut();
            let any_enabled = s.methods.iter().any(|m| m.enabled);
            for m in &mut s.methods {
                m.enabled = !any_enabled;
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        app.on_toggle_method_enabled(move |idx, enabled| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                m.enabled = enabled;
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_toggle_method_collapsed(move |idx| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                m.collapsed = !m.collapsed;
                s.sync_methods_to_ui();
                if let Some(w) = weak.upgrade() {
                    let all_collapsed = !s.methods.is_empty() && s.methods.iter().all(|c| c.collapsed);
                    w.set_all_methods_collapsed(all_collapsed);
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_move_method_up(move |idx| {
            let i = idx as usize;
            let mut s = st.borrow_mut();
            if i > 0 && i < s.methods.len() {
                s.methods.swap(i - 1, i);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_move_method_down(move |idx| {
            let i = idx as usize;
            let mut s = st.borrow_mut();
            if i + 1 < s.methods.len() {
                s.methods.swap(i, i + 1);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_duplicate_method(move |idx| {
            let i = idx as usize;
            let mut s = st.borrow_mut();
            if let Some(orig) = s.methods.get(i).cloned() {
                let mut copy = orig;
                copy.id = s.next_method_id;
                s.next_method_id += 1;
                s.methods.insert(i + 1, copy);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_remove_method(move |idx| {
            let i = idx as usize;
            let mut s = st.borrow_mut();
            if i < s.methods.len() {
                s.methods.remove(i);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_edit_method_text(move |idx, field, val| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                apply_text_edit(m, field.as_str(), val.as_str());
                // Intentionally DO NOT call sync_methods_to_ui() here to keep TextInput focus!
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_edit_method_flag(move |idx, field, val| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                apply_flag_edit(m, field.as_str(), val);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_edit_method_int(move |idx, field, val| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                apply_int_edit(m, field.as_str(), val);
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_append_method_tag(move |idx, field, tag| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                append_tag_to_field(m, field.as_str(), tag.as_str());
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_clear_method_field(move |idx, field| {
            let mut s = st.borrow_mut();
            if let Some(m) = s.methods.get_mut(idx as usize) {
                apply_text_edit(m, field.as_str(), "");
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_regex_helper(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.regex_helper_target = Some(idx as usize);
            let (pat, repl) = s
                .methods
                .get(idx as usize)
                .map(|m| match &m.method {
                    RenameMethod::Replace {
                        find, replace_with, ..
                    } => (find.clone(), replace_with.clone()),
                    RenameMethod::RemovePattern { pattern, .. } => (pattern.clone(), String::new()),
                    _ => (String::new(), String::new()),
                })
                .unwrap_or_default();
            let sample = {
                let store = s.store.borrow();
                store
                    .selected_visual_row()
                    .and_then(|v| store.visible_indices.get(v))
                    .and_then(|&ei| store.entries.get(ei as usize))
                    .or_else(|| store.entries.first())
                    .map(|e| e.stem().to_string())
                    .unwrap_or_else(|| "[Sub] IMG_2025-08-14_001".to_string())
            };
            w.set_regex_test_pattern(SharedString::from(pat.as_str()));
            w.set_regex_test_replace(SharedString::from(repl.as_str()));
            w.set_regex_test_sample(SharedString::from(sample.as_str()));
            w.set_regex_helper_tab(if pat.is_empty() { 0 } else { 1 });
            s.update_regex_tester_ui(&w, &pat, &repl, &sample);
            w.set_show_regex_helper(true);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_regex_test_changed(move |pat, repl, sample| {
            let Some(w) = weak.upgrade() else { return };
            st.borrow()
                .update_regex_tester_ui(&w, pat.as_str(), repl.as_str(), sample.as_str());
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_apply_regex_recipe(move |pat, repl| {
            let mut s = st.borrow_mut();
            if let Some(idx) = s.regex_helper_target.take()
                && let Some(m) = s.methods.get_mut(idx)
            {
                apply_regex_recipe_to_node(m, pat.as_str(), repl.as_str());
                s.sync_methods_to_ui();
                s.trigger_preview();
                if let Some(w) = weak.upgrade() {
                    s.show_toast(&w, "已套用正則表達式規則");
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_tag_browser(move |idx, field| {
            st.borrow_mut().tag_browser_target = Some((idx as usize, field.to_string()));
            if let Some(w) = weak.upgrade() {
                let cat = w.get_tag_browser_cat();
                w.set_tag_catalog(ModelRc::new(VecModel::from(
                    build_tag_catalog_for_category(cat),
                )));
                w.set_show_tag_browser(true);
            }
        });
    }
    {
        let weak = app.as_weak();
        app.on_tag_browser_category_changed(move |cat| {
            if let Some(w) = weak.upgrade() {
                w.set_tag_catalog(ModelRc::new(VecModel::from(
                    build_tag_catalog_for_category(cat),
                )));
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_pick_tag_from_browser(move |tag| {
            let mut s = st.borrow_mut();
            if let Some((idx, field)) = s.tag_browser_target.take()
                && let Some(m) = s.methods.get_mut(idx)
            {
                append_tag_to_field(m, &field, tag.as_str());
                s.sync_methods_to_ui();
                s.trigger_preview();
            }
        });
    }

    // Preview Table Filter / Status Filter / Sort / Row Selection / Row Actions
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_filter_changed(move |txt| {
            let s = st.borrow();
            let vis = {
                let mut store = s.store.borrow_mut();
                store.filter_lower = txt.trim().to_lowercase();
                store.rebuild_view_indices();
                store.visible_indices.len()
            };
            s.table_model.notify_reset();
            if let Some(w) = weak.upgrade() {
                w.set_stat_visible(vis as i32);
                sync_inspector_to_window(&w, &s.store.borrow());
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_status_filter_changed(move |id| {
            let s = st.borrow();
            let vis = {
                let mut store = s.store.borrow_mut();
                store.status_filter = status_filter_from_id(id);
                store.rebuild_view_indices();
                store.visible_indices.len()
            };
            s.table_model.notify_reset();
            if let Some(w) = weak.upgrade() {
                w.set_status_filter(id);
                w.set_stat_visible(vis as i32);
                sync_inspector_to_window(&w, &s.store.borrow());
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_sort_clicked(move |col_id| {
            let col = sort_column_from_id(col_id);
            let s = st.borrow();
            let (asc, reordered_entries) = {
                let mut store = s.store.borrow_mut();
                if store.sort_col == col {
                    store.sort_dir = match store.sort_dir {
                        SortDirection::Asc => SortDirection::Desc,
                        SortDirection::Desc => SortDirection::Asc,
                    };
                } else {
                    store.sort_col = col;
                    store.sort_dir = SortDirection::Asc;
                }
                let reordered = store.apply_sort_to_entries();
                store.rebuild_view_indices();
                (store.sort_dir == SortDirection::Asc, reordered)
            };
            s.table_model.notify_reset();
            if let Some(w) = weak.upgrade() {
                w.set_sort_col(col_id);
                w.set_sort_asc(asc);
                sync_inspector_to_window(&w, &s.store.borrow());
            }
            if reordered_entries {
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_move_selection_delta(move |delta| {
            let s = st.borrow();
            let moved = s.store.borrow_mut().move_selection_delta(delta as isize);
            if let Some((old_v, new_v)) = moved {
                if let Some(ov) = old_v {
                    s.table_model.notify_row_changed(ov);
                }
                s.table_model.notify_row_changed(new_v);
                if let Some(w) = weak.upgrade() {
                    sync_inspector_to_window(&w, &s.store.borrow());
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_toggle_selected_row_enabled(move || {
            let s = st.borrow();
            let toggled_vis = {
                let mut store = s.store.borrow_mut();
                if let Some(vis) = store.selected_visual_row()
                    && let Some(&entry_idx) = store.visible_indices.get(vis)
                    && let Some(entry) = store.entries.get_mut(entry_idx as usize)
                {
                    entry.set_enabled(!entry.is_enabled());
                    Some(vis)
                } else {
                    None
                }
            };
            if let Some(vis) = toggled_vis {
                s.table_model.notify_row_changed(vis);
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_select_row(move |visual_row| {
            let s = st.borrow();
            let prev_vis = s.store.borrow().selected_visual_row();
            {
                let mut store = s.store.borrow_mut();
                store.select_visual_row(visual_row as usize);
            }
            if let Some(old_v) = prev_vis {
                s.table_model.notify_row_changed(old_v);
            }
            s.table_model.notify_row_changed(visual_row as usize);
            if let Some(w) = weak.upgrade() {
                sync_inspector_to_window(&w, &s.store.borrow());
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_toggle_row_enabled(move |visual_row| {
            let s = st.borrow();
            {
                let mut store = s.store.borrow_mut();
                if let Some(&entry_idx) = store.visible_indices.get(visual_row as usize)
                    && let Some(entry) = store.entries.get_mut(entry_idx as usize)
                {
                    entry.set_enabled(!entry.is_enabled());
                }
            }
            s.table_model.notify_row_changed(visual_row as usize);
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        app.on_select_all_rows(move || {
            let s = st.borrow();
            {
                let mut store = s.store.borrow_mut();
                let indices = store.visible_indices.clone();
                for idx in indices {
                    if let Some(entry) = store.entries.get_mut(idx as usize) {
                        entry.set_enabled(true);
                    }
                }
            }
            s.table_model.notify_reset();
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        app.on_deselect_all_rows(move || {
            let s = st.borrow();
            {
                let mut store = s.store.borrow_mut();
                let indices = store.visible_indices.clone();
                for idx in indices {
                    if let Some(entry) = store.entries.get_mut(idx as usize) {
                        entry.set_enabled(false);
                    }
                }
            }
            s.table_model.notify_reset();
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        app.on_invert_row_selection(move || {
            let s = st.borrow();
            {
                let mut store = s.store.borrow_mut();
                let indices = store.visible_indices.clone();
                for idx in indices {
                    if let Some(entry) = store.entries.get_mut(idx as usize) {
                        entry.set_enabled(!entry.is_enabled());
                    }
                }
            }
            s.table_model.notify_reset();
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_remove_selected_row(move || {
            let s = st.borrow();
            let removed = s.store.borrow_mut().remove_selected();
            if removed {
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    s.sync_ext_chips_to_ui(&w);
                    sync_inspector_to_window(&w, &s.store.borrow());
                }
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_remove_unchanged_rows(move || {
            let s = st.borrow();
            let removed = s.store.borrow_mut().remove_unchanged();
            if removed > 0 {
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    s.sync_ext_chips_to_ui(&w);
                    sync_inspector_to_window(&w, &s.store.borrow());
                    s.show_toast(&w, format!("已移除 {removed} 個無變更項目"));
                }
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_move_selected_up(move || {
            let s = st.borrow();
            if s.store.borrow_mut().move_selected(-1) {
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    w.set_sort_col(0);
                    sync_inspector_to_window(&w, &s.store.borrow());
                }
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_move_selected_down(move || {
            let s = st.borrow();
            if s.store.borrow_mut().move_selected(1) {
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    w.set_sort_col(0);
                    sync_inspector_to_window(&w, &s.store.borrow());
                }
                s.trigger_preview();
            }
        });
    }
    {
        let st = Rc::clone(state);
        app.on_reveal_selected_in_explorer(move || {
            let path = st.borrow().store.borrow().selected_full_path();
            if let Some(p) = path {
                open_in_explorer(&p, true);
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_refresh_disk(move || {
            let s = st.borrow();
            let (updated, removed) = s.store.borrow_mut().refresh_from_disk();
            s.table_model.notify_reset();
            if let Some(w) = weak.upgrade() {
                s.sync_ext_chips_to_ui(&w);
                sync_inspector_to_window(&w, &s.store.borrow());
                let msg = if removed > 0 {
                    format!("已刷新 {updated} 個項目，並移除 {removed} 個磁碟上已不存在的項目")
                } else {
                    format!("已刷新 {updated} 個項目的磁碟狀態")
                };
                s.show_toast(&w, msg);
            }
            s.trigger_preview();
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_paste_from_clipboard(move || {
            let paths = clipboard::read_paths();
            if paths.is_empty() {
                if let Some(w) = weak.upgrade() {
                    st.borrow()
                        .show_toast(&w, "剪貼簿中沒有可匯入的檔案或路徑");
                }
                return;
            }
            let s = st.borrow();
            let opts = s.default_drop_scan_options();
            s.scan_paths_incremental_async(paths, opts);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_manual_rename(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = st.borrow();
            if let Some((_, new_name, _, _)) = s.store.borrow().selected_inspector_details() {
                w.set_manual_rename_draft(SharedString::from(new_name));
                w.set_show_manual_rename(true);
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_commit_manual_rename(move |new_name| {
            let s = st.borrow();
            if s.store
                .borrow_mut()
                .set_selected_manual_override(Some(new_name.to_string()))
            {
                s.trigger_preview();
                if let Some(w) = weak.upgrade() {
                    s.show_toast(&w, "已套用此列手動微調檔名");
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_clear_manual_override(move || {
            let s = st.borrow();
            if s.store.borrow_mut().set_selected_manual_override(None) {
                s.trigger_preview();
                if let Some(w) = weak.upgrade() {
                    s.show_toast(&w, "已恢復此列使用規則計算");
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_copy_selected_orig(move || {
            let s = st.borrow();
            if let Some((orig, _, _, _)) = s.store.borrow().selected_inspector_details()
                && let Some(w) = weak.upgrade()
            {
                match clipboard::copy_text(&orig) {
                    Ok(()) => s.show_toast(&w, format!("已複製原檔名：{orig}")),
                    Err(e) => s.show_toast(&w, e),
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_copy_selected_new(move || {
            let s = st.borrow();
            if let Some((_, new_name, _, _)) = s.store.borrow().selected_inspector_details()
                && let Some(w) = weak.upgrade()
            {
                match clipboard::copy_text(&new_name) {
                    Ok(()) => s.show_toast(&w, format!("已複製新檔名：{new_name}")),
                    Err(e) => s.show_toast(&w, e),
                }
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_keep_only_selected_ext(move || {
            let s = st.borrow();
            let ext_opt = s.store.borrow().selected_extension();
            if let Some(ext) = ext_opt {
                let removed = s.store.borrow_mut().keep_only_extension(&ext);
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    s.sync_ext_chips_to_ui(&w);
                    sync_inspector_to_window(&w, &s.store.borrow());
                    s.show_toast(&w, format!("已僅保留 .{ext}（移除其他 {removed} 項）"));
                }
                s.trigger_preview();
            } else if let Some(w) = weak.upgrade() {
                s.show_toast(&w, "此項目沒有副檔名");
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_exclude_selected_ext(move || {
            let s = st.borrow();
            let ext_opt = s.store.borrow().selected_extension();
            if let Some(ext) = ext_opt {
                let removed = s.store.borrow_mut().exclude_extension(&ext);
                s.table_model.notify_reset();
                if let Some(w) = weak.upgrade() {
                    s.sync_ext_chips_to_ui(&w);
                    sync_inspector_to_window(&w, &s.store.borrow());
                    s.show_toast(&w, format!("已排除所有 .{ext}（共 {removed} 項）"));
                }
                s.trigger_preview();
            } else if let Some(w) = weak.upgrade() {
                s.show_toast(&w, "此項目沒有副檔名");
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_quick_undo_last_batch(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = st.borrow();
            let Some(batch_id) = s.last_recorded_batch_id.clone() else {
                s.show_toast(&w, "找不到可快速撤銷的批次");
                return;
            };
            let Ok(batch) = s.undo_store.load_batch(&batch_id) else {
                s.show_toast(&w, "載入撤銷日誌失敗");
                return;
            };
            let all_indices: Vec<usize> = (0..batch.operations.len()).collect();
            let ready_indices: Vec<usize> = s
                .undo_store
                .check_undo(&batch, &all_indices)
                .into_iter()
                .filter_map(|(i, c)| (c == UndoItemCheck::Ready).then_some(i))
                .collect();
            if ready_indices.is_empty() {
                s.show_toast(&w, "沒有可安全還原的項目（請至「撤銷」視窗檢視詳情）");
                return;
            }
            w.set_is_busy(true);
            w.set_show_progress(true);
            w.set_progress_done(false);
            w.set_progress_can_quick_undo(false);
            w.set_progress_failures(ModelRc::new(VecModel::<FailureItem>::default()));
            w.set_progress_title(SharedString::from("正在快速撤銷上次批處理…"));
            w.set_progress_message(SharedString::from(format!(
                "正在還原 {} 個項目…",
                ready_indices.len()
            )));
            w.set_progress_value(0.0);
            s.worker.send(WorkerCommand::ExecuteUndo {
                batch,
                selected_indices: ready_indices,
                undo_store: s.undo_store.clone(),
            });
        });
    }

    // Start Batch Request (shows pre-execution confirmation if enabled in Settings)
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_request_start_batch(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = st.borrow();
            if s.config.confirm_before_batch {
                w.set_confirm_mode_label(SharedString::from(batch_mode_label(s.batch_mode)));
                w.set_confirm_change_count(w.get_stat_changed());
                let target_info = if s.batch_mode == BatchMode::Rename {
                    String::new()
                } else {
                    s.target_dir
                        .as_ref()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "（與原資料夾相同）".to_string())
                };
                w.set_confirm_target_info(SharedString::from(target_info));
                w.set_show_batch_confirm(true);
            } else {
                s.dispatch_batch_execution(&w);
            }
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_confirm_start_batch(move |skip_future| {
            let Some(w) = weak.upgrade() else { return };
            if skip_future {
                let mut s = st.borrow_mut();
                s.config.confirm_before_batch = false;
                s.persist_config();
            }
            st.borrow().dispatch_batch_execution(&w);
        });
    }

    // Undo Batch Dialog Callbacks
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_open_undo_dialog(move || {
            let Some(w) = weak.upgrade() else { return };
            st.borrow_mut().populate_undo_dialog(&w);
            w.set_show_undo_dialog(true);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_select_undo_batch(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            st.borrow_mut().select_undo_batch(&w, idx as usize);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_toggle_undo_op(move |idx| {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            if let Some(flag) = s.undo_selected_flags.get_mut(idx as usize) {
                *flag = !*flag;
            }
            s.sync_undo_ops_to_ui(&w);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_select_all_undo_ops(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            let AppState {
                undo_selected_flags,
                undo_checks,
                ..
            } = &mut *s;
            for (i, flag) in undo_selected_flags.iter_mut().enumerate() {
                *flag = undo_checks.get(i) == Some(&UndoItemCheck::Ready);
            }
            s.sync_undo_ops_to_ui(&w);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_deselect_all_undo_ops(move || {
            let Some(w) = weak.upgrade() else { return };
            let mut s = st.borrow_mut();
            s.undo_selected_flags.fill(false);
            s.sync_undo_ops_to_ui(&w);
        });
    }
    {
        let st = Rc::clone(state);
        let weak = app.as_weak();
        app.on_execute_undo(move || {
            let Some(w) = weak.upgrade() else { return };
            let s = st.borrow();
            let Some(batch) = s.loaded_undo_batch.clone() else {
                return;
            };
            let selected: Vec<usize> = s
                .undo_selected_flags
                .iter()
                .enumerate()
                .filter_map(|(i, &sel)| {
                    if sel && s.undo_checks.get(i) == Some(&UndoItemCheck::Ready) {
                        Some(i)
                    } else {
                        None
                    }
                })
                .collect();
            if selected.is_empty() {
                return;
            }
            w.set_show_undo_dialog(false);
            w.set_is_busy(true);
            w.set_show_progress(true);
            w.set_progress_done(false);
            w.set_progress_failures(ModelRc::new(VecModel::<FailureItem>::default()));
            w.set_progress_title(SharedString::from("正在安全還原批處理…"));
            w.set_progress_message(SharedString::from(format!(
                "正在還原 {} 個項目…",
                selected.len()
            )));
            w.set_progress_value(0.0);

            s.worker.send(WorkerCommand::ExecuteUndo {
                batch,
                selected_indices: selected,
                undo_store: s.undo_store.clone(),
            });
        });
    }
}

fn handle_worker_event(window: &AppWindow, state_rc: &Rc<RefCell<AppState>>, event: WorkerEvent) {
    match event {
        WorkerEvent::PreviewReady {
            generation,
            previews,
            stats,
            regex_error,
        } => {
            let s = state_rc.borrow();
            if generation != s.worker.current_generation() {
                return;
            }
            // Update regex error banner WITHOUT resetting `methods_model` -> ZERO focus loss!
            if let Some((idx, ref msg)) = regex_error {
                window.set_regex_error_idx(idx as i32);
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
        WorkerEvent::ScanIncrementalFinished { new_items } => {
            let mut added_count = 0usize;
            {
                let mut s = state_rc.borrow_mut();
                let mut existing = s.existing_dedup_keys();
                let mut next_id = s.next_file_id;
                {
                    let mut store = s.store.borrow_mut();
                    for item in new_items {
                        let key = (
                            normalize_dir_key(&item.parent_dir),
                            normalize_name_key(&item.name),
                        );
                        if !existing.insert(key) {
                            continue;
                        }
                        let dir_id = store.dirs.intern(&item.parent_dir);
                        let id = next_id;
                        next_id = next_id.wrapping_add(1);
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
                        added_count += 1;
                    }
                    store.rebuild_view_indices();
                }
                s.next_file_id = next_id;
                s.table_model.notify_reset();
                s.sync_ext_chips_to_ui(window);
                s.trigger_preview();
            }
            if added_count > 0 {
                state_rc
                    .borrow()
                    .show_toast(window, format!("已加入 {added_count} 個項目"));
            }
        }
        WorkerEvent::BatchProgress { done, total } => {
            let ratio = if total == 0 {
                1.0
            } else {
                done as f32 / total as f32
            };
            window.set_progress_value(ratio);
            window.set_progress_message(SharedString::from(format!(
                "已完成 {done} / {total} 步驟…"
            )));
        }
        WorkerEvent::BatchFinished {
            mode,
            report,
            recorded_batch,
        } => {
            window.set_is_busy(false);
            window.set_progress_value(1.0);
            window.set_progress_done(true);
            let can_quick_undo = recorded_batch.is_some();
            window.set_progress_can_quick_undo(can_quick_undo);
            let two_phase_note = if report.used_two_phase {
                "（已啟用雙階段防環路中繼保護）"
            } else {
                ""
            };
            window.set_progress_title(SharedString::from("批處理完成"));
            window.set_progress_message(SharedString::from(format!(
                "成功 {} 項，失敗 {} 項{}。已寫入撤銷日誌。",
                report.succeeded.len(),
                report.failed.len(),
                two_phase_note
            )));
            let failures: Vec<FailureItem> = report
                .failed
                .iter()
                .map(|(op, reason)| FailureItem {
                    file_name: SharedString::from(
                        op.src
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| op.src.to_string_lossy().into_owned()),
                    ),
                    reason: SharedString::from(reason.as_str()),
                })
                .collect();
            window.set_progress_failures(ModelRc::new(VecModel::from(failures)));

            {
                let mut s = state_rc.borrow_mut();
                s.last_recorded_batch_id = recorded_batch.map(|h| h.batch_id);
            }

            let s = state_rc.borrow();
            if s.config.clear_after_batch && report.failed.is_empty() {
                s.store.borrow_mut().clear_and_shrink();
                s.table_model.notify_reset();
                s.worker.send(WorkerCommand::ClearCache);
                s.sync_ext_chips_to_ui(window);
                apply_stats_to_window(window, 0, 0, 0, 0, 0.0, !s.methods.is_empty());
                sync_inspector_to_window(window, &s.store.borrow());
            } else if mode != BatchMode::Copy && !report.succeeded.is_empty() {
                let mut renamed_map =
                    std::collections::HashMap::with_capacity(report.succeeded.len());
                for op in &report.succeeded {
                    renamed_map.insert(op.src.clone(), op.dst.clone());
                }
                {
                    let mut store = s.store.borrow_mut();
                    let new_dirs_and_names: Vec<(usize, u32, PathBuf, String)> = store
                        .entries
                        .iter()
                        .enumerate()
                        .filter_map(|(i, e)| {
                            let full = e.full_path(&store.dirs);
                            let dst = renamed_map.get(&full)?;
                            let parent = dst.parent()?.to_path_buf();
                            let name = dst.file_name()?.to_string_lossy().into_owned();
                            Some((i, e.id, parent, name))
                        })
                        .collect();
                    for (i, id, parent, name) in new_dirs_and_names {
                        let dir_id = store.dirs.intern(&parent);
                        store.entries[i].dir_id = dir_id;
                        store.entries[i].set_name(name);
                        store.manual_overrides.remove(&id);
                    }
                    store.rebuild_view_indices();
                }
                s.table_model.notify_reset();
                s.sync_ext_chips_to_ui(window);
            }
            s.refresh_undo_badge(window);
            s.trigger_preview();
        }
        WorkerEvent::UndoFinished { report } => {
            window.set_is_busy(false);
            window.set_progress_value(1.0);
            window.set_progress_done(true);
            window.set_progress_can_quick_undo(false);
            window.set_progress_title(SharedString::from("批處理還原完成"));
            window.set_progress_message(SharedString::from(format!(
                "成功還原 {} 項，失敗／跳過 {} 項。",
                report.succeeded.len(),
                report.failed.len()
            )));
            let failures: Vec<FailureItem> = report
                .failed
                .iter()
                .map(|(op, reason)| FailureItem {
                    file_name: SharedString::from(
                        op.dst
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| op.dst.to_string_lossy().into_owned()),
                    ),
                    reason: SharedString::from(reason.as_str()),
                })
                .collect();
            window.set_progress_failures(ModelRc::new(VecModel::from(failures)));

            {
                let mut s = state_rc.borrow_mut();
                s.last_recorded_batch_id = None;
            }
            let s = state_rc.borrow();
            if !report.succeeded.is_empty() {
                // Sync reverted items back in the active table if still listed!
                let mut reverted_map =
                    std::collections::HashMap::with_capacity(report.succeeded.len());
                for op in &report.succeeded {
                    // During undo, `op.src` is the current path that was restored back to `op.dst`.
                    reverted_map.insert(op.src.clone(), op.dst.clone());
                }
                {
                    let mut store = s.store.borrow_mut();
                    let updates: Vec<(usize, PathBuf, String)> = store
                        .entries
                        .iter()
                        .enumerate()
                        .filter_map(|(i, e)| {
                            let full = e.full_path(&store.dirs);
                            let restored = reverted_map.get(&full)?;
                            if !restored.exists() {
                                return None;
                            }
                            let parent = restored.parent()?.to_path_buf();
                            let name = restored.file_name()?.to_string_lossy().into_owned();
                            Some((i, parent, name))
                        })
                        .collect();
                    for (i, parent, name) in updates {
                        let dir_id = store.dirs.intern(&parent);
                        store.entries[i].dir_id = dir_id;
                        store.entries[i].set_name(name);
                    }
                    store.rebuild_view_indices();
                }
                s.table_model.notify_reset();
                s.sync_ext_chips_to_ui(window);
            }
            s.refresh_undo_badge(window);
            s.trigger_preview();
        }
    }
}

fn open_in_explorer(path: &std::path::Path, select_item: bool) {
    #[cfg(windows)]
    {
        let mut cmd = std::process::Command::new("explorer.exe");
        if select_item {
            cmd.arg(format!("/select,{}", path.display()));
        } else {
            cmd.arg(path);
        }
        let _ = cmd.spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = (path, select_item);
    }
}

fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://github.com/") {
        return;
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer.exe").arg(url).spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

fn dispatch_update_check(window: &AppWindow, state_rc: &Rc<RefCell<AppState>>, manual: bool) {
    {
        let mut s = state_rc.borrow_mut();
        if s.update_check_in_flight {
            if manual {
                s.show_toast(window, "正在檢查更新中，請稍候…");
            }
            return;
        }
        s.update_check_in_flight = true;
        if manual {
            s.show_toast(window, "正在連線至 GitHub 檢查最新版本…");
        }
    }

    let weak = window.as_weak();
    spawn_update_check(manual, move |ev| {
        let w2 = weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let Some(win) = w2.upgrade() else { return };
            let state_opt = UI_STATE.with(|cell| cell.borrow().clone());
            if let Some(st) = state_opt {
                handle_update_event(&win, &st, ev);
            }
        });
    });
}

fn open_update_dialog_for(window: &AppWindow, info: &ReleaseInfo) {
    let size_text = if info.exe_size > 0 {
        format!("{:.2} MB", info.exe_size as f64 / (1024.0 * 1024.0))
    } else {
        String::new()
    };
    window.set_update_current_version(SharedString::from(CURRENT_VERSION));
    window.set_update_new_version(SharedString::from(info.tag_name.as_str()));
    window.set_update_size_text(SharedString::from(size_text));
    window.set_update_notes(SharedString::from(info.notes.as_str()));
    window.set_update_downloading(false);
    window.set_update_progress(0.0);
    window.set_update_status_text(SharedString::default());
    window.set_update_error_text(SharedString::default());
    window.set_show_update_dialog(true);
}

fn handle_update_event(window: &AppWindow, state_rc: &Rc<RefCell<AppState>>, event: UpdateEvent) {
    match event {
        UpdateEvent::CheckCompleted { manual, result } => {
            state_rc.borrow_mut().update_check_in_flight = false;
            match result {
                Ok(UpdateCheckResult::Available(info)) => {
                    let skipped = {
                        let mut s = state_rc.borrow_mut();
                        let is_skipped = s.config.skipped_update_version == info.tag_name;
                        s.available_update = Some(info.clone());
                        is_skipped
                    };
                    if !manual && skipped {
                        return;
                    }
                    window.set_available_update_tag(SharedString::from(info.tag_name.as_str()));
                    if manual {
                        window.set_show_settings(false);
                        open_update_dialog_for(window, &info);
                    } else {
                        state_rc.borrow().show_toast(
                            window,
                            format!(
                                "發現新版本 {}，點擊上方「更新 {}」即可自動升級",
                                info.tag_name, info.tag_name
                            ),
                        );
                    }
                }
                Ok(UpdateCheckResult::UpToDate { current }) => {
                    if manual {
                        state_rc
                            .borrow()
                            .show_toast(window, format!("目前 v{current} 已是最新版本"));
                    }
                }
                Err(msg) => {
                    if manual {
                        state_rc
                            .borrow()
                            .show_toast(window, format!("檢查更新失敗：{msg}"));
                    }
                }
            }
        }
        UpdateEvent::DownloadProgress { downloaded, total } => {
            let ratio = if total > 0 {
                (downloaded as f64 / total as f64).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            window.set_update_progress(ratio);
            let done_mb = downloaded as f64 / (1024.0 * 1024.0);
            let status = if total > 0 {
                let total_mb = total as f64 / (1024.0 * 1024.0);
                format!(
                    "正在下載更新… {done_mb:.2} MB / {total_mb:.2} MB ({:.0}%)",
                    ratio * 100.0
                )
            } else {
                format!("正在下載更新… {done_mb:.2} MB")
            };
            window.set_update_status_text(SharedString::from(status));
        }
        UpdateEvent::DownloadVerified {
            new_version,
            staged_path,
        } => {
            window.set_update_progress(1.0);
            window.set_update_status_text(SharedString::from(format!(
                "SHA-256 校驗通過，正在套用 {new_version} 並重新啟動…"
            )));
            let Ok(current_exe) = std::env::current_exe() else {
                window.set_update_downloading(false);
                window.set_update_error_text(SharedString::from("無法取得目前執行檔路徑"));
                return;
            };
            match apply_staged_executable(&current_exe, &staged_path) {
                Ok(()) => {
                    let forced_portable = {
                        let mut s = state_rc.borrow_mut();
                        s.config.skipped_update_version.clear();
                        s.persist_config();
                        s.storage.is_forced_by_cli()
                    };
                    let mut cmd = std::process::Command::new(&current_exe);
                    cmd.arg("--updated");
                    if forced_portable {
                        cmd.arg("--portable");
                    }
                    match cmd.spawn() {
                        Ok(_) => std::process::exit(0),
                        Err(e) => {
                            window.set_update_downloading(false);
                            window.set_update_error_text(SharedString::from(format!(
                                "更新已套用，但自動重啟失敗（請手動重新開啟程式）：{e}"
                            )));
                        }
                    }
                }
                Err(msg) => {
                    window.set_update_downloading(false);
                    window.set_update_error_text(SharedString::from(msg));
                }
            }
        }
        UpdateEvent::DownloadFailed { message } => {
            window.set_update_downloading(false);
            window.set_update_error_text(SharedString::from(message));
        }
    }
}

fn format_unix_time(unix_secs: i64) -> String {
    Local
        .timestamp_opt(unix_secs, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string())
        .unwrap_or_else(|| unix_secs.to_string())
}

fn batch_mode_label(mode: BatchMode) -> &'static str {
    match mode {
        BatchMode::Rename => "重新命名",
        BatchMode::Copy => "複製",
        BatchMode::Move => "移動",
    }
}

/// Automated Phase 4 real-window audit: measures idle RAM, 10k load + preview, 50k load + preview,
/// and post-clear RAM drop, writing exact metrics to `report_path` and closing cleanly.
fn schedule_memory_audit(
    app: &AppWindow,
    state: Rc<RefCell<AppState>>,
    report_path: PathBuf,
) -> Timer {
    let timer = Timer::default();
    let weak = app.as_weak();
    let stage = Rc::new(RefCell::new(0u8));
    let log = Rc::new(RefCell::new(Vec::<String>::new()));

    timer.start(TimerMode::Repeated, Duration::from_millis(600), move || {
        let Some(window) = weak.upgrade() else { return };
        let mut st_num = stage.borrow_mut();
        match *st_num {
            0 => {
                let mb = current_private_working_set_mb();
                log.borrow_mut().push(format!("idle_private_mb={mb:.2}"));
                *st_num = 1;
            }
            1 => {
                let elapsed = load_simulated_batch(&window, &state, 10_000);
                let mb = current_private_working_set_mb();
                log.borrow_mut()
                    .push(format!("load_10k_private_mb={mb:.2}"));
                log.borrow_mut()
                    .push(format!("preview_10k_ms={elapsed:.2}"));
                *st_num = 2;
            }
            2 => {
                let elapsed = load_simulated_batch(&window, &state, 50_000);
                let mb = current_private_working_set_mb();
                log.borrow_mut()
                    .push(format!("load_50k_private_mb={mb:.2}"));
                log.borrow_mut()
                    .push(format!("preview_50k_ms={elapsed:.2}"));
                *st_num = 3;
            }
            3 => {
                {
                    let s = state.borrow();
                    s.store.borrow_mut().clear_and_shrink();
                    s.table_model.notify_reset();
                    s.worker.send(WorkerCommand::ClearCache);
                }
                apply_stats_to_window(&window, 0, 0, 0, 0, 0.0, false);
                *st_num = 4;
            }
            _ => {
                let mb = current_private_working_set_mb();
                log.borrow_mut()
                    .push(format!("after_clear_private_mb={mb:.2}"));
                let _ = std::fs::write(&report_path, log.borrow().join("\n"));
                let _ = slint::quit_event_loop();
            }
        }
    });
    timer
}

fn load_simulated_batch(
    window: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    count: usize,
) -> f64 {
    let mut dirs = DirPool::new();
    let dir_ids: Vec<u32> = (0..50)
        .map(|d| dirs.intern(&PathBuf::from(format!(r"D:\Media\Batch_{d:03}"))))
        .collect();
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        entries.push(FileEntry::new(
            i as u32,
            dir_ids[i % 50],
            format!("DSC_{i:06}_Vacation_Photo.JPG"),
            false,
            2_500_000,
            1_721_395_200,
            1_704_153_600,
        ));
    }

    let methods = vec![
        MethodNode::new(
            1,
            RenameMethod::Replace {
                find: "Vacation_Photo".into(),
                replace_with: "TaiwanTrip".into(),
                is_regex: false,
                is_wildcard: false,
                case_sensitive: true,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            2,
            RenameMethod::Add {
                text: "<Inc Nr:1:1:5>_".into(),
                position: 0,
                backwards: false,
                apply_to: ApplyTo::Name,
            },
        ),
        MethodNode::new(
            3,
            RenameMethod::NewCase {
                mode: barenamer::core::pipeline::CaseMode::Lower,
                apply_to: ApplyTo::Extension,
            },
        ),
    ];

    let mut cache = MetadataCache::new();
    let t0 = Instant::now();
    let compiled = CompiledPipeline::compile(&methods).unwrap();
    let mut previews = compiled
        .evaluate_batch(&entries, &dirs, &mut cache, None)
        .unwrap();
    let stats = resolve_collisions_with_options(
        &entries,
        &dirs,
        &mut previews,
        BatchMode::Rename,
        None,
        ConflictPolicy::Fail,
        false,
        &CollisionOptions::default(),
    );
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let visible = {
        let mut s = state.borrow_mut();
        s.config.live_disk_check = false;
        s.methods = methods;
        s.sync_methods_to_ui();
        let vis = {
            let mut store = s.store.borrow_mut();
            store.dirs = dirs;
            store.entries = entries;
            store.previews = previews;
            store.rebuild_view_indices();
            store.visible_indices.len()
        };
        s.table_model.notify_reset();
        vis
    };
    apply_stats_to_window(
        window,
        stats.total,
        visible,
        stats.changed,
        stats.conflicts + stats.errors,
        elapsed_ms,
        true,
    );
    elapsed_ms
}

#[cfg(windows)]
fn current_private_working_set_mb() -> f64 {
    #[repr(C)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    let mut counters = ProcessMemoryCountersEx {
        cb: std::mem::size_of::<ProcessMemoryCountersEx>() as u32,
        page_fault_count: 0,
        peak_working_set_size: 0,
        working_set_size: 0,
        quota_peak_paged_pool_usage: 0,
        quota_paged_pool_usage: 0,
        quota_peak_non_paged_pool_usage: 0,
        quota_non_paged_pool_usage: 0,
        pagefile_usage: 0,
        peak_pagefile_usage: 0,
        private_usage: 0,
    };

    // SAFETY: `GetCurrentProcess()` returns a valid pseudo-handle and `counters` is properly sized.
    let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) };
    if ok != 0 {
        counters.private_usage as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

#[cfg(not(windows))]
fn current_private_working_set_mb() -> f64 {
    0.0
}
