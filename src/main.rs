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

use app::callbacks_system::dispatch_update_check;
use app::mem_audit::schedule_memory_audit;
use app::state::{AppState, enqueue_coalesced_paths};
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
    refresh_context_menu_if_registered, register_context_menu, unregister_context_menu,
};
use barenamer::core::undo::UndoStore;
use barenamer::core::updater::{CURRENT_VERSION, cleanup_update_artifacts};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::RefCell;
use std::error::Error;
use std::net::TcpListener;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ui_bridge::drag_drop::{apply_saved_window_geometry, attach_window_hooks};
use ui_bridge::method_mapper::{build_regex_recipes, build_tag_catalog_for_category};
use ui_bridge::single_instance::{InstanceRole, acquire_or_forward, start_ipc_listener};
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
                .map(PathBuf::from)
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

struct IpcBridge {
    early_buffer: Arc<Mutex<Vec<PathBuf>>>,
    ui_ready: Arc<AtomicBool>,
    weak_slot: Arc<Mutex<Option<Weak<AppWindow>>>>,
}

impl IpcBridge {
    fn start(listener: Option<TcpListener>) -> Self {
        let bridge = Self {
            early_buffer: Arc::new(Mutex::new(Vec::new())),
            ui_ready: Arc::new(AtomicBool::new(false)),
            weak_slot: Arc::new(Mutex::new(None)),
        };
        if let Some(listener) = listener {
            let early_buf = Arc::clone(&bridge.early_buffer);
            let ready_flag = Arc::clone(&bridge.ui_ready);
            let weak_holder = Arc::clone(&bridge.weak_slot);
            start_ipc_listener(listener, move |paths| {
                if !ready_flag.load(Ordering::Acquire) {
                    if let Ok(mut buf) = early_buf.lock() {
                        buf.extend(paths);
                    }
                    return;
                }
                let weak_opt = weak_holder.lock().ok().and_then(|g| g.clone());
                drop(slint::invoke_from_event_loop(move || {
                    let Some(st) = current_ui_state() else { return };
                    if let Some(window) = weak_opt.as_ref().and_then(Weak::upgrade) {
                        st.borrow().show_toast(
                            &window,
                            format!("已從右鍵選單接收 {} 個項目", paths.len()),
                        );
                    }
                    enqueue_coalesced_paths(&st, paths);
                }));
            });
        }
        bridge
    }

    fn bind_window(&self, weak: Weak<AppWindow>) {
        if let Ok(mut slot) = self.weak_slot.lock() {
            *slot = Some(weak);
        }
    }

    fn flush_initial_paths(&self, mut startup_paths: Vec<PathBuf>) -> Vec<PathBuf> {
        self.ui_ready.store(true, Ordering::Release);
        if let Ok(mut buf) = self.early_buffer.lock() {
            startup_paths.append(&mut *buf);
        }
        startup_paths
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let Some(run_cfg) = handle_early_cli_action() else {
        return Ok(());
    };

    let is_audit_mode = run_cfg.audit_report_path.is_some();
    let ipc_listener = if is_audit_mode {
        None
    } else {
        match acquire_or_forward(&run_cfg.startup_paths, run_cfg.is_post_update_relaunch) {
            InstanceRole::Primary(listener) => Some(listener),
            InstanceRole::ForwardedToExisting => return Ok(()),
        }
    };

    // Start accepting IPC paths BEFORE Slint initializes so Explorer multi-select launches never drop a path.
    let ipc = IpcBridge::start(ipc_listener);

    if !is_audit_mode && let Ok(exe) = std::env::current_exe() {
        cleanup_update_artifacts(&exe);
        refresh_context_menu_if_registered(&exe);
    }

    let storage = StorageLayout::detect_runtime(run_cfg.force_portable);
    let config = if is_audit_mode {
        AppConfig::default()
    } else {
        AppConfig::load_from(&storage.config_path())
    };

    let app = AppWindow::new()?;
    ipc.bind_window(app.as_weak());

    let state = initialize_app_state(&app, storage, config)?;
    set_ui_state(Rc::clone(&state));
    wire_all_callbacks(&app, &state);
    attach_app_window_hooks(&app, &state, is_audit_mode);

    let initial_paths = ipc.flush_initial_paths(run_cfg.startup_paths);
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

    if !is_audit_mode {
        state.borrow_mut().persist_config();
    }
    clear_ui_state();
    Ok(())
}

fn initialize_app_state(
    app: &AppWindow,
    storage: StorageLayout,
    config: AppConfig,
) -> Result<Rc<RefCell<AppState>>, Box<dyn Error>> {
    app.set_portable_mode(storage.is_portable());
    let (_, _, saved_left) = config.sanitized_dimensions();
    app.set_left_panel_width(saved_left);
    apply_saved_window_geometry(app, &config);

    let store = Rc::new(RefCell::new(TableStore {
        natural_sort: config.natural_sort,
        ..Default::default()
    }));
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

    let state = Rc::new(RefCell::new(build_initial_app_state(
        storage,
        config,
        store,
        table_model,
        methods_model,
        worker,
    )));
    {
        let s = state.borrow();
        s.sync_methods_to_ui();
        s.refresh_undo_badge(app);
    }
    Ok(state)
}

fn build_initial_app_state(
    storage: StorageLayout,
    config: AppConfig,
    store: Rc<RefCell<TableStore>>,
    table_model: Rc<PreviewTableModel>,
    methods_model: Rc<VecModel<MethodCardData>>,
    worker: Rc<BackgroundWorker>,
) -> AppState {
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

    AppState {
        storage,
        config,
        store,
        table_model,
        methods_model,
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
        available_update: None,
        update_check_in_flight: false,
        update_cancel_flag: Arc::new(AtomicBool::new(false)),
        batch_cancel_flag: Arc::new(AtomicBool::new(false)),
        last_failed_src_paths: Vec::new(),
        worker,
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
    let st_close = Rc::clone(state);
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
            if !is_audit {
                st_close.borrow_mut().persist_config();
            }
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
