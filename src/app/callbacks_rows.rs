//! Slint callbacks for per-row mutations (remove, reorder, disk refresh, extension filter),
//! manual rename overrides, Explorer reveal, and clipboard copy/paste.

use crate::AppWindow;
use crate::app::open_in_explorer;
use crate::app::state::AppState;
use crate::ui_bridge::clipboard;
use crate::ui_bridge::table_model::sync_inspector_to_window;
use crate::ui_bridge::worker::WorkerCommand;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::rc::Rc;

pub fn wire_row_and_clipboard_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_row_mutation_callbacks(app, state);
    wire_inspector_and_clipboard_callbacks(app, state);
}

fn wire_row_mutation_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_remove_selected_row(move || {
        let s = st.borrow();
        if !s.store.borrow_mut().remove_selected() {
            return;
        }
        s.table_model.notify_reset();
        if let Some(w) = weak.upgrade() {
            s.sync_ext_chips_to_ui(&w);
            sync_inspector_to_window(&w, &s.store.borrow());
        }
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_remove_unchanged_rows(move || {
        let s = st.borrow();
        let removed = s.store.borrow_mut().remove_unchanged();
        if removed == 0 {
            return;
        }
        s.table_model.notify_reset();
        if let Some(w) = weak.upgrade() {
            s.sync_ext_chips_to_ui(&w);
            sync_inspector_to_window(&w, &s.store.borrow());
            s.show_toast(&w, format!("已移除 {removed} 個無變更項目"));
        }
        s.trigger_preview();
    });

    wire_move_selected_callback(app, state, -1);
    wire_move_selected_callback(app, state, 1);

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_keep_only_selected_ext(move || apply_extension_filter(&st.borrow(), &weak, true));

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_exclude_selected_ext(move || apply_extension_filter(&st.borrow(), &weak, false));

    wire_refresh_disk_callback(app, state);
}

fn wire_refresh_disk_callback(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_refresh_disk(move || {
        let s = st.borrow();
        let snapshot = s.store.borrow().preview_snapshot();
        if snapshot.entries.is_empty() {
            return;
        }
        if let Some(w) = weak.upgrade() {
            s.show_toast(&w, "正在背景刷新磁碟狀態與清除元資料快取…");
        }
        s.worker.send(WorkerCommand::RefreshDisk { snapshot });
    });
}

fn wire_move_selected_callback(app: &AppWindow, state: &Rc<RefCell<AppState>>, delta: isize) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    let handler = move || {
        let s = st.borrow();
        if !s.store.borrow_mut().move_selected(delta) {
            return;
        }
        s.table_model.notify_reset();
        if let Some(w) = weak.upgrade() {
            w.set_sort_col(0);
            sync_inspector_to_window(&w, &s.store.borrow());
        }
        s.trigger_preview();
    };
    if delta < 0 {
        app.on_move_selected_up(handler);
    } else {
        app.on_move_selected_down(handler);
    }
}

fn apply_extension_filter(s: &AppState, weak: &slint::Weak<AppWindow>, keep_only: bool) {
    let ext_opt = s.store.borrow().selected_extension();
    let Some(ext) = ext_opt else {
        if let Some(w) = weak.upgrade() {
            s.show_toast(&w, "此項目沒有副檔名");
        }
        return;
    };
    let removed = if keep_only {
        s.store.borrow_mut().keep_only_extension(&ext)
    } else {
        s.store.borrow_mut().exclude_extension(&ext)
    };
    s.table_model.notify_reset();
    if let Some(w) = weak.upgrade() {
        s.sync_ext_chips_to_ui(&w);
        sync_inspector_to_window(&w, &s.store.borrow());
        let msg = if keep_only {
            format!("已僅保留 .{ext}（移除其他 {removed} 項）")
        } else {
            format!("已排除所有 .{ext}（共 {removed} 項）")
        };
        s.show_toast(&w, msg);
    }
    s.trigger_preview();
}

fn wire_inspector_and_clipboard_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    app.on_reveal_selected_in_explorer(move || {
        if let Some(p) = st.borrow().store.borrow().selected_full_path() {
            open_in_explorer(&p, true);
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_paste_from_clipboard(move || {
        let paths = clipboard::read_paths();
        let s = st.borrow();
        if paths.is_empty() {
            if let Some(w) = weak.upgrade() {
                s.show_toast(&w, "剪貼簿中沒有可匯入的檔案或路徑");
            }
            return;
        }
        s.scan_paths_incremental_async(paths, s.default_drop_scan_options());
    });

    wire_manual_rename_callbacks(app, state);

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_copy_selected_orig(move || copy_selected_field(&st.borrow(), &weak, true));

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_copy_selected_new(move || copy_selected_field(&st.borrow(), &weak, false));
}

fn wire_manual_rename_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_manual_rename(move || {
        let Some(w) = weak.upgrade() else { return };
        if let Some((_, new_name, _, _)) = st.borrow().store.borrow().selected_inspector_details() {
            w.set_manual_rename_draft(SharedString::from(new_name));
            w.set_show_manual_rename(true);
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_commit_manual_rename(move |new_name| {
        let s = st.borrow();
        if s.store
            .borrow_mut()
            .set_selected_manual_override(Some(new_name.as_str()))
        {
            s.trigger_preview();
            if let Some(w) = weak.upgrade() {
                s.show_toast(&w, "已套用此列手動微調檔名");
            }
        }
    });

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

fn copy_selected_field(s: &AppState, weak: &slint::Weak<AppWindow>, copy_orig: bool) {
    let Some((orig, new_name, _, _)) = s.store.borrow().selected_inspector_details() else {
        return;
    };
    let Some(w) = weak.upgrade() else { return };
    let (label, text) = if copy_orig {
        ("原檔名", orig)
    } else {
        ("新檔名", new_name)
    };
    match clipboard::copy_text(&text) {
        Ok(()) => s.show_toast(&w, format!("已複製{label}：{text}")),
        Err(e) => s.show_toast(&w, e),
    }
}
