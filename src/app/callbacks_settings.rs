//! Slint callbacks for Settings dialog, Portable mode, Windows context menu, and data folders.

use crate::AppWindow;
use crate::app::open_in_explorer;
use crate::app::state::AppState;
use barenamer::core::config::StorageMode;
use barenamer::core::error::CoreError;
use barenamer::core::shell_ext::{
    is_context_menu_registered, register_context_menu, unregister_context_menu,
};
use barenamer::core::undo::UndoStore;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;

pub fn wire_settings_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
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

    wire_data_folder_callbacks(app, state);
}

fn wire_data_folder_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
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
    s.sync_last_methods_to_config();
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
