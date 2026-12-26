//! Slint callbacks and background event handling for GitHub Releases auto-updater.

use crate::AppWindow;
use crate::app::state::{AppState, UpdateActivity};
use crate::app::{invoke_with_window_and_state, open_url_in_browser};
use crate::ui_bridge::update_runner::{UpdateEvent, spawn_update_check, spawn_update_download};
use barenamer::core::updater::{
    CURRENT_VERSION, ReleaseInfo, UpdateCheckResult, apply_verified_staged_executable,
};
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub fn wire_update_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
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

pub fn dispatch_update_check(window: &AppWindow, state_rc: &Rc<RefCell<AppState>>, manual: bool) {
    {
        let mut s = state_rc.borrow_mut();
        if s.update_activity != UpdateActivity::Idle {
            if manual {
                s.show_toast(window, "更新作業正在進行中，請稍候…");
            }
            return;
        }
        s.update_activity = UpdateActivity::Checking;
        if manual {
            s.show_toast(window, "正在連線至 GitHub 檢查最新版本…");
        }
    }

    let weak = window.as_weak();
    spawn_update_check(manual, move |ev| {
        invoke_with_window_and_state(weak.clone(), move |win, st| {
            handle_update_event(win, st, ev);
        });
    });
}

fn start_update_download_action(state: &Rc<RefCell<AppState>>, weak: &slint::Weak<AppWindow>) {
    let Some(w) = weak.upgrade() else { return };
    let (info_opt, cancel_flag) = {
        let mut s = state.borrow_mut();
        if s.update_activity != UpdateActivity::Idle {
            s.show_toast(&w, "更新作業正在進行中，請稍候…");
            return;
        }
        let Some(info) = s.available_update.clone() else {
            return;
        };
        s.update_activity = UpdateActivity::Downloading;
        s.update_cancel_flag.store(false, Ordering::Relaxed);
        (Some(info), Arc::clone(&s.update_cancel_flag))
    };
    let Some(info) = info_opt else { return };
    let Ok(current_exe) = std::env::current_exe() else {
        state.borrow_mut().update_activity = UpdateActivity::Idle;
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
            expected_sha256,
        } => on_update_download_verified(
            window,
            state_rc,
            &new_version,
            &staged_path,
            &expected_sha256,
        ),
        UpdateEvent::DownloadFailed { message } => {
            state_rc.borrow_mut().update_activity = UpdateActivity::Idle;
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
    state_rc.borrow_mut().update_activity = UpdateActivity::Idle;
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
    expected_sha256: &str,
) {
    state_rc.borrow_mut().update_activity = UpdateActivity::Idle;
    window.set_update_progress(1.0);
    window.set_update_status_text(SharedString::from(format!(
        "SHA-256 校驗通過，正在套用 {new_version} 並重新啟動…"
    )));
    let Ok(current_exe) = std::env::current_exe() else {
        window.set_update_downloading(false);
        window.set_update_error_text(SharedString::from("無法取得目前執行檔路徑"));
        return;
    };
    if let Err(msg) = apply_verified_staged_executable(&current_exe, staged_path, expected_sha256) {
        window.set_update_downloading(false);
        window.set_update_error_text(SharedString::from(msg));
        return;
    }

    let forced_portable = {
        let mut s = state_rc.borrow_mut();
        s.config.skipped_update_version.clear();
        s.persist_config_now();
        s.storage.is_forced_by_cli()
    };
    let mut cmd = std::process::Command::new(&current_exe);
    cmd.arg("--updated");
    if forced_portable {
        cmd.arg("--portable");
    }
    match cmd.spawn() {
        Ok(_) => {
            // Release IPC endpoint & exit the Slint event loop cleanly so main() joins worker threads.
            state_rc.borrow_mut().shutdown_ipc();
            drop(window.hide());
            drop(slint::quit_event_loop());
        }
        Err(e) => {
            window.set_update_downloading(false);
            window.set_update_error_text(SharedString::from(format!(
                "更新已套用，但自動重啟失敗（請手動重新開啟程式）：{e}"
            )));
        }
    }
}
