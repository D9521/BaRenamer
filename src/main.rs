#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Generated Slint UI glue (`target/.../out/app.rs`); isolated here so all handwritten modules
// remain strictly checked under Cargo.toml's hardened lints.
#[allow(
    clippy::all,
    clippy::pedantic,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::todo,
    clippy::unimplemented,
    clippy::let_underscore_must_use,
    clippy::cognitive_complexity,
    clippy::too_many_lines,
    unsafe_code
)]
mod slint_generated {
    slint::include_modules!();
}
pub use slint_generated::*;

mod app;
mod ui_bridge;

use app::callbacks_update::dispatch_update_check;
use app::mem_audit::schedule_memory_audit;
use app::state::{AppState, UpdateActivity, enqueue_coalesced_paths};
use app::worker_events::handle_worker_event;
use app::{
    clear_ui_state, current_ui_state, invoke_with_window_and_state, set_ui_state,
    wire_all_callbacks,
};
use barenamer::core::cli::{parse_cli_args, run_headless_cli};
use barenamer::core::config::{AppConfig, StorageLayout};
use barenamer::core::model::{BatchMode, ConflictPolicy};
use barenamer::core::pipeline::PipelineHistory;
use barenamer::core::shell_ext::{
    normalize_shell_arg_path, refresh_context_menu_if_registered, register_context_menu,
    unregister_context_menu,
};
use barenamer::core::undo::UndoStore;
use barenamer::core::updater::{CURRENT_VERSION, cleanup_update_artifacts};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::error::Error;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ui_bridge::drag_drop::{apply_saved_window_geometry, attach_window_hooks};
use ui_bridge::method_mapper::{build_regex_recipes, build_tag_catalog_for_category};
use ui_bridge::single_instance::{
    InstanceRole, IpcListenerGuard, IpcServer, acquire_or_forward, start_ipc_listener,
};
use ui_bridge::table_model::{PreviewTableModel, TableStore};
use ui_bridge::worker::BackgroundWorker;

enum CliAction {
    RegisterContextMenu,
    UnregisterContextMenu,
    HeadlessCli(Vec<String>),
    Run(RunConfig),
}

struct RunConfig {
    force_portable: bool,
    is_post_update_relaunch: bool,
    audit_report_path: Option<PathBuf>,
    startup_paths: Vec<PathBuf>,
}

impl CliAction {
    fn parse() -> Self {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if args.iter().any(|a| a == "--cli") {
            return Self::HeadlessCli(args);
        }
        if args.iter().any(|a| a == "--register-context-menu") {
            return Self::RegisterContextMenu;
        }
        if args.iter().any(|a| a == "--unregister-context-menu") {
            return Self::UnregisterContextMenu;
        }
        let audit_report_path = args
            .windows(2)
            .find(|w| w.first().is_some_and(|flag| flag == "--audit-mem"))
            .and_then(|w| w.get(1))
            .map(PathBuf::from);
        let startup_paths = if audit_report_path.is_some() {
            Vec::new()
        } else {
            args.iter()
                .filter(|a| !a.starts_with("--"))
                .map(|a| normalize_shell_arg_path(a))
                .collect()
        };
        Self::Run(RunConfig {
            force_portable: args.iter().any(|a| a == "--portable"),
            is_post_update_relaunch: args.iter().any(|a| a == "--updated"),
            audit_report_path,
            startup_paths,
        })
    }
}

enum IpcDeliveryState {
    Buffering(Vec<PathBuf>),
    Live(Weak<AppWindow>),
}

struct IpcBridge {
    delivery: Arc<Mutex<IpcDeliveryState>>,
    guard: Option<IpcListenerGuard>,
}

impl IpcBridge {
    fn start(server: Option<IpcServer>) -> Self {
        let delivery = Arc::new(Mutex::new(IpcDeliveryState::Buffering(Vec::new())));
        let guard = server.map(|srv| {
            let delivery_worker = Arc::clone(&delivery);
            start_ipc_listener(srv, move |paths| {
                dispatch_ipc_paths(&delivery_worker, paths);
            })
        });
        Self { delivery, guard }
    }

    /// Atomically transitions IPC delivery from startup buffering to live UI dispatch,
    /// returning all startup + early-IPC paths with zero lost-path race window.
    fn activate_and_drain_initial_paths(
        &self,
        weak: Weak<AppWindow>,
        mut startup_paths: Vec<PathBuf>,
    ) -> Vec<PathBuf> {
        if let Ok(mut state) = self.delivery.lock() {
            let prev = std::mem::replace(&mut *state, IpcDeliveryState::Live(weak));
            if let IpcDeliveryState::Buffering(mut early) = prev {
                startup_paths.append(&mut early);
            }
        }
        startup_paths
    }

    fn take_guard(&mut self) -> Option<IpcListenerGuard> {
        self.guard.take()
    }
}

fn dispatch_ipc_paths(delivery: &Mutex<IpcDeliveryState>, paths: Vec<PathBuf>) {
    let weak = {
        let Ok(mut state) = delivery.lock() else {
            return;
        };
        match &mut *state {
            IpcDeliveryState::Buffering(buf) => {
                buf.extend(paths);
                return;
            }
            IpcDeliveryState::Live(w) => w.clone(),
        }
    };
    drop(slint::invoke_from_event_loop(move || {
        let Some(st) = current_ui_state() else { return };
        if let Some(window) = weak.upgrade() {
            st.borrow()
                .show_toast(&window, format!("已從右鍵選單接收 {} 個項目", paths.len()));
        }
        enqueue_coalesced_paths(&st, paths);
    }));
}

fn main() -> Result<(), Box<dyn Error>> {
    let Some(run_cfg) = handle_early_cli_action() else {
        return Ok(());
    };

    let is_audit_mode = run_cfg.audit_report_path.is_some();
    let InstanceRole::Primary(ipc_server) = acquire_primary_ipc(&run_cfg, is_audit_mode) else {
        return Ok(());
    };

    // Start accepting IPC paths BEFORE Slint initializes so Explorer multi-select launches never drop a path.
    let mut ipc = IpcBridge::start(ipc_server);
    run_startup_housekeeping(is_audit_mode);

    let storage = StorageLayout::detect_runtime(run_cfg.force_portable);
    let config = if is_audit_mode {
        AppConfig::default()
    } else {
        AppConfig::load_from(&storage.config_path())
    };

    let app = AppWindow::new()?;
    let state = initialize_app_state(&app, storage, config, is_audit_mode, ipc.take_guard())?;
    set_ui_state(Rc::clone(&state));
    wire_all_callbacks(&app, &state);
    attach_app_window_hooks(&app, &state, is_audit_mode);

    let initial_paths = ipc.activate_and_drain_initial_paths(app.as_weak(), run_cfg.startup_paths);
    if !initial_paths.is_empty() {
        enqueue_coalesced_paths(&state, initial_paths);
    }
    if run_cfg.is_post_update_relaunch {
        state
            .borrow()
            .show_toast(&app, format!("已成功更新至 v{CURRENT_VERSION}"));
    }

    let _startup_update_timer = schedule_startup_update_check(&app, &state, is_audit_mode);
    let _audit_timer = run_cfg
        .audit_report_path
        .map(|report_path| schedule_memory_audit(&app, Rc::clone(&state), report_path));

    app.run()?;
    shutdown_app(&state);
    Ok(())
}

fn acquire_primary_ipc(run_cfg: &RunConfig, is_audit_mode: bool) -> InstanceRole {
    if is_audit_mode {
        return InstanceRole::Primary(None);
    }
    acquire_or_forward(&run_cfg.startup_paths, run_cfg.is_post_update_relaunch)
}

fn run_startup_housekeeping(is_audit_mode: bool) {
    if !is_audit_mode && let Ok(exe) = std::env::current_exe() {
        cleanup_update_artifacts(&exe);
        refresh_context_menu_if_registered(&exe);
    }
}

fn shutdown_app(state: &Rc<RefCell<AppState>>) {
    // Clean, single-write shutdown sequence: persist once (if changed), stop IPC, join worker.
    {
        let mut s = state.borrow_mut();
        s.persist_config_now();
        s.shutdown_ipc();
    }
    let worker = Rc::clone(&state.borrow().worker);
    clear_ui_state();
    worker.shutdown();
}

fn initialize_app_state(
    app: &AppWindow,
    storage: StorageLayout,
    config: AppConfig,
    is_audit_mode: bool,
    ipc_guard: Option<IpcListenerGuard>,
) -> Result<Rc<RefCell<AppState>>, Box<dyn Error>> {
    app.set_portable_mode(storage.is_portable());
    let (_, _, saved_left) = config.sanitized_dimensions();
    app.set_left_panel_width(saved_left);
    apply_saved_window_geometry(app, &config);

    let store = Rc::new(RefCell::new(TableStore::with_natural_sort(
        config.natural_sort,
    )));
    let table_model = Rc::new(PreviewTableModel::new(Rc::clone(&store)));
    let methods_model = Rc::new(VecModel::<MethodCardData>::default());

    app.set_preview_rows(ModelRc::from(table_model.clone()));
    app.set_methods(ModelRc::from(methods_model.clone()));
    app.set_tag_catalog(ModelRc::new(VecModel::from(
        build_tag_catalog_for_category(0),
    )));
    app.set_regex_recipes(ModelRc::new(VecModel::from(build_regex_recipes())));

    let weak_for_worker = app.as_weak();
    let worker = Rc::new(BackgroundWorker::spawn(move |event| {
        invoke_with_window_and_state(weak_for_worker.clone(), move |window, state_rc| {
            handle_worker_event(window, state_rc, event);
        });
    })?);

    let state = Rc::new(RefCell::new(build_initial_app_state(AppStateInit {
        storage,
        config,
        store,
        table_model,
        methods_model,
        worker,
        is_audit_mode,
        ipc_guard,
        window_weak: app.as_weak(),
    })));
    {
        let s = state.borrow();
        s.sync_methods_to_ui();
        s.refresh_undo_badge(app);
    }
    Ok(state)
}

struct AppStateInit {
    storage: StorageLayout,
    config: AppConfig,
    store: Rc<RefCell<TableStore>>,
    table_model: Rc<PreviewTableModel>,
    methods_model: Rc<VecModel<MethodCardData>>,
    worker: Rc<BackgroundWorker>,
    is_audit_mode: bool,
    ipc_guard: Option<IpcListenerGuard>,
    window_weak: Weak<AppWindow>,
}

fn build_initial_app_state(init: AppStateInit) -> AppState {
    let restored_methods = if init.config.restore_last_pipeline {
        init.config.last_methods.clone()
    } else {
        Vec::new()
    };
    let next_method_id = restored_methods
        .iter()
        .map(|m| m.id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let undo_store = UndoStore::with_dir(init.storage.undo_dir()).with_limits(
        init.config.undo_max_batches,
        init.config.undo_retention_days,
    );

    AppState {
        storage: init.storage,
        config: init.config,
        store: init.store,
        table_model: init.table_model,
        methods_model: init.methods_model,
        methods: restored_methods,
        pipeline_history: PipelineHistory::default(),
        last_text_edit_key: None,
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
        regex_helper_target: None,
        csv_table: None,
        csv_raw_source: None,
        pending_import_paths: Vec::new(),
        import_coalesce_timer: Timer::default(),
        toast_timer: Timer::default(),
        config_save_timer: Timer::default(),
        idle_trim_timer: Timer::default(),
        config_dirty: false,
        is_audit_mode: init.is_audit_mode,
        available_update: None,
        update_activity: UpdateActivity::Idle,
        update_cancel_flag: Arc::new(AtomicBool::new(false)),
        batch_cancel_flag: Arc::new(AtomicBool::new(false)),
        last_failed_src_paths: Vec::new(),
        worker: init.worker,
        ipc_guard: init.ipc_guard,
        window_weak: init.window_weak,
    }
}

fn handle_early_cli_action() -> Option<RunConfig> {
    match CliAction::parse() {
        CliAction::RegisterContextMenu => {
            if let Ok(exe) = std::env::current_exe() {
                drop(register_context_menu(&exe));
            }
            None
        }
        CliAction::UnregisterContextMenu => {
            drop(unregister_context_menu());
            None
        }
        CliAction::HeadlessCli(raw_args) => {
            run_cli_entrypoint(&raw_args);
            None
        }
        CliAction::Run(cfg) => Some(cfg),
    }
}

fn run_cli_entrypoint(raw_args: &[String]) {
    use std::io::Write;
    attach_parent_console_if_windows();
    let parsed = match parse_cli_args(raw_args) {
        Ok(a) => a,
        Err(msg) => {
            drop(writeln!(std::io::stderr(), "錯誤：{msg}"));
            std::process::exit(2);
        }
    };
    let storage = StorageLayout::detect_runtime(parsed.portable);
    match run_headless_cli(&parsed, &storage) {
        Ok(summary) => {
            let mut stdout = std::io::stdout().lock();
            for line in &summary.output_lines {
                drop(writeln!(stdout, "{line}"));
            }
            if summary.failed > 0 {
                std::process::exit(1);
            }
        }
        Err(msg) => {
            drop(writeln!(std::io::stderr(), "錯誤：{msg}"));
            std::process::exit(1);
        }
    }
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "AttachConsole lets windows-subsystem EXE print output when invoked from PowerShell/CMD with --cli"
)]
fn attach_parent_console_if_windows() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    // SAFETY: Standard Win32 call; non-zero means attached, zero is safely ignored (e.g. redirected stdout).
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}

#[cfg(not(windows))]
fn attach_parent_console_if_windows() {}

fn attach_app_window_hooks(app: &AppWindow, state: &Rc<RefCell<AppState>>, is_audit: bool) {
    let st_drop = Rc::clone(state);
    let st_geom = Rc::clone(state);
    let st_min = Rc::clone(state);
    let st_close = Rc::clone(state);
    let weak_min = app.as_weak();
    let weak_close = app.as_weak();
    attach_window_hooks(
        app,
        move |path| enqueue_coalesced_paths(&st_drop, vec![path]),
        move |geom| {
            if is_audit {
                return;
            }
            let mut s = st_geom.borrow_mut();
            if !s.config.remember_window_geometry {
                return;
            }
            s.config.window_maximized = geom.maximized;
            if !geom.maximized && geom.width >= 600.0 && geom.height >= 400.0 {
                s.config.window_width = geom.width;
                s.config.window_height = geom.height;
                if geom.x.is_some() && geom.y.is_some() {
                    s.config.window_x = geom.x;
                    s.config.window_y = geom.y;
                }
            }
        },
        move || {
            let win = weak_min.upgrade();
            st_min.borrow_mut().trim_idle_caches(win.as_ref());
        },
        move || {
            if let Some(w) = weak_close.upgrade()
                && w.get_is_busy()
            {
                st_close
                    .borrow()
                    .show_toast(&w, "批處理或還原正在進行中，請先取消或等待完成後再關閉視窗");
                return false;
            }
            true
        },
    );
}

fn schedule_startup_update_check(
    app: &AppWindow,
    state: &Rc<RefCell<AppState>>,
    is_audit_mode: bool,
) -> Option<Timer> {
    if is_audit_mode || !state.borrow().config.auto_check_updates {
        return None;
    }
    let timer = Timer::default();
    let weak_upd = app.as_weak();
    let st_upd = Rc::clone(state);
    timer.start(
        TimerMode::SingleShot,
        Duration::from_millis(1500),
        move || {
            if let Some(w) = weak_upd.upgrade() {
                dispatch_update_check(&w, &st_upd, false);
            }
        },
    );
    Some(timer)
}
