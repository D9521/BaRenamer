//! Slint callbacks for Settings, Portable mode, Windows context menu,
//! Auto-Updater, Batch execution confirmation, and Undo dialog.

use crate::app::state::AppState;
use crate::app::{
    batch_mode_label, invoke_with_window_and_state, open_in_explorer, open_url_in_browser,
};
use crate::ui_bridge::table_model::sync_inspector_to_window;
use crate::ui_bridge::update_runner::{UpdateEvent, spawn_update_check, spawn_update_download};
use crate::ui_bridge::worker::WorkerCommand;
use crate::{AppWindow, FailureItem};
use barenamer::core::config::StorageMode;
use barenamer::core::error::CoreError;
use barenamer::core::model::BatchMode;
use barenamer::core::shell_ext::{
    is_context_menu_registered, register_context_menu, unregister_context_menu,
};
use barenamer::core::undo::{UndoItemCheck, UndoStore};
use barenamer::core::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateCheckResult, apply_staged_executable,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub fn wire_system_and_execution_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_settings_callbacks(app, state);
    wire_update_callbacks(app, state);
    wire_batch_callbacks(app, state);
    wire_undo_dialog_callbacks(app, state);
}

fn wire_settings_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_settings(move || {
        let Some(w) = weak.upgrade() else { return };
        w.set_settings_draft(st.borrow().to_settings_data());
        w.set_show_settings(true);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_save_settings(move |draft| {
        let mut s = st.borrow_mut();
        s.apply_settings_data(&draft);
        s.trigger_preview();
        if let Some(w) = weak.upgrade() {
            s.refresh_undo_badge(&w);
            s.show_toast(&w, "系統設定已儲存並套用");
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_context_menu(move || handle_toggle_context_menu(&st, &weak));

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_portable_mode(move || handle_toggle_portable_mode(&st, &weak));

    let st = Rc::clone(state);
    app.on_open_config_folder(move || {
        let dir = st.borrow().storage.active_data_dir();
        drop(std::fs::create_dir_all(&dir));
        open_in_explorer(&dir, false);
    });

    let st = Rc::clone(state);
    app.on_open_undo_folder(move || {
        let dir = st.borrow().undo_store.root_dir().to_path_buf();
        drop(std::fs::create_dir_all(&dir));
        open_in_explorer(&dir, false);
    });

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

fn handle_toggle_context_menu(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let result = if is_context_menu_registered() {
        unregister_context_menu().map(|()| (false, "已移除 Windows 右鍵選單項目"))
    } else {
        match std::env::current_exe() {
            Ok(exe) => register_context_menu(&exe)
                .map(|()| (true, "已註冊至 Windows 檔案／資料夾右鍵選單")),
            Err(e) => Err(CoreError::Registry(e.to_string())),
        }
    };
    match result {
        Ok((registered, msg)) => {
            let mut draft = w.get_settings_draft();
            draft.context_menu_registered = registered;
            w.set_settings_draft(draft);
            state.borrow().show_toast(&w, msg);
        }
        Err(e) => state
            .borrow()
            .show_toast(&w, format!("右鍵選單設定失敗：{e}")),
    }
}

fn handle_toggle_portable_mode(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let mut s = state.borrow_mut();
    let target_mode = if s.storage.is_portable() {
        StorageMode::Standard
    } else {
        StorageMode::Portable
    };
    {
        let AppState {
            config, methods, ..
        } = &mut *s;
        if config.restore_last_pipeline {
            config.last_methods.clone_from(methods);
        } else {
            config.last_methods.clear();
        }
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
            draft.config_path_display = SharedString::from(s.storage.display_config_path());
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
        Err(e) => s.show_toast(&w, format!("切換便攜模式失敗：{e}")),
    }
}

fn wire_update_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_check_for_updates(move || {
        if let Some(w) = weak.upgrade() {
            dispatch_update_check(&w, &st, true);
        }
    });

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

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_start_update_download(move || start_update_download_action(&st, &weak));

    let st = Rc::clone(state);
    app.on_cancel_update_download(move || {
        st.borrow()
            .update_cancel_flag
            .store(true, Ordering::Relaxed);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_skip_update_version(move || {
        let mut s = st.borrow_mut();
        if let Some(info) = s.available_update.clone() {
            s.config.skipped_update_version.clone_from(&info.tag_name);
            s.persist_config();
            if let Some(w) = weak.upgrade() {
                w.set_available_update_tag(SharedString::default());
                s.show_toast(
                    &w,
                    format!("已略過版本 {}（之後仍可於設定手動檢查）", info.tag_name),
                );
            }
        }
    });

    let st = Rc::clone(state);
    app.on_open_update_github(move || {
        let url = st.borrow().available_update.as_ref().map_or_else(
            || "https://github.com/D9521/BaRenamer/releases".to_string(),
            |i| i.html_url.clone(),
        );
        open_url_in_browser(&url);
    });
}

fn start_update_download_action(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let (info_opt, cancel_flag) = {
        let s = state.borrow();
        s.update_cancel_flag.store(false, Ordering::Relaxed);
        (
            s.available_update.clone(),
            Arc::clone(&s.update_cancel_flag),
        )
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
        invoke_with_window_and_state(weak_cb.clone(), move |win, st| {
            handle_update_event(win, st, ev);
        });
    });
}

fn wire_batch_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_request_start_batch(move || {
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        if !s.config.confirm_before_batch {
            s.dispatch_batch_execution(&w);
            return;
        }
        w.set_confirm_mode_label(SharedString::from(batch_mode_label(s.batch_mode)));
        w.set_confirm_change_count(w.get_stat_changed());
        let target_info = if s.batch_mode == BatchMode::Rename {
            String::new()
        } else {
            s.target_dir.as_ref().map_or_else(
                || "（與原資料夾相同）".to_string(),
                |p| p.to_string_lossy().into_owned(),
            )
        };
        w.set_confirm_target_info(SharedString::from(target_info));
        w.set_show_batch_confirm(true);
    });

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

    wire_batch_cancel_and_retry_callbacks(app, state);

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_quick_undo_last_batch(move || handle_quick_undo(&st, &weak));
}

fn wire_batch_cancel_and_retry_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_cancel_running_batch(move || {
        st.borrow().batch_cancel_flag.store(true, Ordering::Relaxed);
        if let Some(w) = weak.upgrade() {
            w.set_progress_cancelling(true);
            w.set_progress_message(SharedString::from("正在等待當前原子步驟安全完成並中止…"));
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_retry_failed_only(move || {
        let Some(w) = weak.upgrade() else { return };
        let failed = {
            let mut s = st.borrow_mut();
            std::mem::take(&mut s.last_failed_src_paths)
        };
        if failed.is_empty() {
            return;
        }
        let s = st.borrow();
        let kept = s.store.borrow_mut().keep_only_failed_paths(&failed);
        w.set_filter_text(SharedString::default());
        w.set_status_filter(0);
        s.table_model.notify_reset();
        s.sync_ext_chips_to_ui(&w);
        sync_inspector_to_window(&w, &s.store.borrow());
        s.trigger_preview();
        s.show_toast(
            &w,
            format!("已僅保留 {kept} 個失敗項目，解除佔用後按 Ctrl+Enter 重試"),
        );
    });
}

fn handle_quick_undo(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let s = state.borrow();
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
    begin_undo_progress(&w, "正在快速撤銷上次批處理…", ready_indices.len());
    s.worker.send(WorkerCommand::ExecuteUndo {
        batch,
        selected_indices: ready_indices,
        undo_store: s.undo_store.clone(),
    });
}

fn wire_undo_dialog_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_undo_dialog(move || {
        let Some(w) = weak.upgrade() else { return };
        st.borrow_mut().populate_undo_dialog(&w);
        w.set_show_undo_dialog(true);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_select_undo_batch(move |idx| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(idx) else { return };
        st.borrow_mut().select_undo_batch(&w, i);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_undo_op(move |idx| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if let Some(flag) = s.undo_selected_flags.get_mut(i) {
            *flag = !*flag;
        }
        s.sync_undo_ops_to_ui(&w);
    });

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

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_deselect_all_undo_ops(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.undo_selected_flags.fill(false);
        s.sync_undo_ops_to_ui(&w);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_execute_undo(move || execute_selected_undo(&st, &weak));
}

fn execute_selected_undo(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let s = state.borrow();
    let Some(batch) = s.loaded_undo_batch.clone() else {
        return;
    };
    let selected: Vec<usize> = s
        .undo_selected_flags
        .iter()
        .enumerate()
        .filter_map(|(i, &sel)| {
            (sel && s.undo_checks.get(i) == Some(&UndoItemCheck::Ready)).then_some(i)
        })
        .collect();
    if selected.is_empty() {
        return;
    }
    w.set_show_undo_dialog(false);
    begin_undo_progress(&w, "正在安全還原批處理…", selected.len());
    s.worker.send(WorkerCommand::ExecuteUndo {
        batch,
        selected_indices: selected,
        undo_store: s.undo_store.clone(),
    });
}

fn begin_undo_progress(window: &AppWindow, title: &str, count: usize) {
    window.set_is_busy(true);
    window.set_show_progress(true);
    window.set_progress_done(false);
    window.set_progress_can_quick_undo(false);
    window.set_progress_failures(ModelRc::new(VecModel::<FailureItem>::default()));
    window.set_progress_title(SharedString::from(title));
    window.set_progress_message(SharedString::from(format!("正在還原 {count} 個項目…")));
    window.set_progress_value(0.0);
}

pub fn dispatch_update_check(window: &AppWindow, state_rc: &Rc<RefCell<AppState>>, manual: bool) {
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
        invoke_with_window_and_state(weak, move |win, st| handle_update_event(win, st, ev));
    });
}

fn open_update_dialog_for(window: &AppWindow, info: &ReleaseInfo) {
    #[expect(
        clippy::cast_precision_loss,
        reason = "MB size display only needs 2 decimal digits"
    )]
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
            on_update_check_completed(window, state_rc, manual, result);
        }
        UpdateEvent::DownloadProgress { downloaded, total } => {
            on_update_download_progress(window, downloaded, total);
        }
        UpdateEvent::DownloadVerified {
            new_version,
            staged_path,
        } => on_update_download_verified(window, state_rc, &new_version, &staged_path),
        UpdateEvent::DownloadFailed { message } => {
            window.set_update_downloading(false);
            window.set_update_error_text(SharedString::from(message));
        }
    }
}

fn on_update_check_completed(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    manual: bool,
    result: Result<UpdateCheckResult, String>,
) {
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
        Ok(UpdateCheckResult::UpToDate { current }) if manual => {
            state_rc
                .borrow()
                .show_toast(window, format!("目前 v{current} 已是最新版本"));
        }
        Err(msg) if manual => {
            state_rc
                .borrow()
                .show_toast(window, format!("檢查更新失敗：{msg}"));
        }
        Ok(UpdateCheckResult::UpToDate { .. }) | Err(_) => {}
    }
}

fn on_update_download_progress(window: &AppWindow, downloaded: u64, total: u64) {
    #[expect(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        reason = "download progress bar and MB readout only need ~2 decimal digits"
    )]
    let (ratio, done_mb, total_mb) = (
        if total > 0 {
            (downloaded as f64 / total as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        },
        downloaded as f64 / (1024.0 * 1024.0),
        total as f64 / (1024.0 * 1024.0),
    );
    window.set_update_progress(ratio);
    let status = if total > 0 {
        format!(
            "正在下載更新… {done_mb:.2} MB / {total_mb:.2} MB ({:.0}%)",
            ratio * 100.0
        )
    } else {
        format!("正在下載更新… {done_mb:.2} MB")
    };
    window.set_update_status_text(SharedString::from(status));
}

fn on_update_download_verified(
    window: &AppWindow,
    state_rc: &Rc<RefCell<AppState>>,
    new_version: &str,
    staged_path: &std::path::Path,
) {
    window.set_update_progress(1.0);
    window.set_update_status_text(SharedString::from(format!(
        "SHA-256 校驗通過，正在套用 {new_version} 並重新啟動…"
    )));
    let Ok(current_exe) = std::env::current_exe() else {
        window.set_update_downloading(false);
        window.set_update_error_text(SharedString::from("無法取得目前執行檔路徑"));
        return;
    };
    if let Err(msg) = apply_staged_executable(&current_exe, staged_path) {
        window.set_update_downloading(false);
        window.set_update_error_text(SharedString::from(msg));
        return;
    }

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
