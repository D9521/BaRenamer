//! Slint callbacks for file/folder import, batch mode, preview table filtering/sorting,
//! row selection, and bulk ordering.

use crate::AppWindow;
use crate::app::callbacks_rows::wire_row_and_clipboard_callbacks;
use crate::app::state::AppState;
use crate::ui_bridge::file_dialog;
use crate::ui_bridge::table_model::{
    TableStore, sort_column_from_id, status_filter_from_id, sync_inspector_to_window,
};
use barenamer::core::model::{BatchMode, ConflictPolicy, SortDirection};
use barenamer::core::scanner::ScanOptions;
use slint::{ComponentHandle, SharedString};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

pub fn wire_file_and_table_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_import_callbacks(app, state);
    wire_clear_and_layout_callbacks(app, state);
    wire_mode_and_target_callbacks(app, state);
    wire_filter_callbacks(app, state);
    wire_sort_callback(app, state);
    wire_selection_callbacks(app, state);
    wire_bulk_toggle_callbacks(app, state);
    wire_row_and_clipboard_callbacks(app, state);
}

fn wire_import_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    app.on_add_files(move || {
        let Some(files) = file_dialog::pick_files("選擇要批量重命名的檔案") else {
            return;
        };
        let s = st.borrow();
        let opts = ScanOptions {
            ignore_system_hidden: s.config.ignore_system_hidden,
            ..ScanOptions::default()
        };
        s.scan_paths_incremental_async(files, opts);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_add_folder(move || {
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        w.set_folder_opt_recursive(s.config.last_folder_recursive);
        w.set_folder_opt_extensions(SharedString::from(s.config.last_folder_extensions.as_str()));
        w.set_folder_opt_mode(s.config.last_folder_import_mode);
        w.set_show_add_folder(true);
    });

    let st = Rc::clone(state);
    app.on_confirm_add_folder(move |recursive, ext_raw, import_mode| {
        {
            let mut s = st.borrow_mut();
            let changed = s.config.last_folder_recursive != recursive
                || s.config.last_folder_extensions != ext_raw.as_str()
                || s.config.last_folder_import_mode != import_mode;
            if changed {
                s.config.last_folder_recursive = recursive;
                s.config.last_folder_extensions = ext_raw.to_string();
                s.config.last_folder_import_mode = import_mode;
                s.persist_config();
            }
        }
        let Some(folder) = file_dialog::pick_folder("選擇要加入的資料夾") else {
            return;
        };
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
    });
}

fn wire_clear_and_layout_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    app.on_splitter_committed(move |px| {
        let mut s = st.borrow_mut();
        let clamped = px.clamp(260.0, 580.0);
        if (s.config.left_panel_width - clamped).abs() >= 0.5 {
            s.config.left_panel_width = clamped;
            s.persist_config();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_clear_list(move || {
        let mut s = st.borrow_mut();
        let win = weak.upgrade();
        s.clear_file_list_and_reset(win.as_ref());
        if let Some(w) = win {
            s.show_toast(&w, "已清空列表並釋放記憶體");
        }
    });
}

fn wire_mode_and_target_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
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

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_browse_target_dir(move || {
        let Some(dir) = file_dialog::pick_folder("選擇目標資料夾") else {
            return;
        };
        if let Some(w) = weak.upgrade() {
            w.set_target_dir(SharedString::from(dir.to_string_lossy().as_ref()));
        }
        let mut s = st.borrow_mut();
        s.target_dir = Some(dir);
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    app.on_target_dir_edited(move |txt| {
        let mut s = st.borrow_mut();
        let trimmed = txt.trim();
        s.target_dir = (!trimmed.is_empty()).then(|| PathBuf::from(trimmed));
        s.trigger_preview();
    });
}

fn wire_filter_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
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
            w.set_stat_visible(i32::try_from(vis).unwrap_or(i32::MAX));
            sync_inspector_to_window(&w, &s.store.borrow());
        }
    });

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
            w.set_stat_visible(i32::try_from(vis).unwrap_or(i32::MAX));
            sync_inspector_to_window(&w, &s.store.borrow());
        }
    });
}

fn wire_sort_callback(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_sort_clicked(move |col_id| {
        let s = st.borrow();
        let (asc, reordered_entries) = toggle_sort_column(&s, col_id);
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

fn toggle_sort_column(s: &AppState, col_id: i32) -> (bool, bool) {
    let col = sort_column_from_id(col_id);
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
}

fn wire_selection_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_move_selection_delta(move |delta| {
        let s = st.borrow();
        let Some((old_v, new_v)) = s.store.borrow_mut().move_selection_delta(delta as isize) else {
            return;
        };
        if let Some(ov) = old_v {
            s.table_model.notify_row_changed(ov);
        }
        s.table_model.notify_row_changed(new_v);
        if let Some(w) = weak.upgrade() {
            sync_inspector_to_window(&w, &s.store.borrow());
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_select_row(move |visual_row| {
        let Ok(row) = usize::try_from(visual_row) else {
            return;
        };
        let s = st.borrow();
        let prev_vis = s.store.borrow().selected_visual_row();
        s.store.borrow_mut().select_visual_row(row);
        if let Some(old_v) = prev_vis {
            s.table_model.notify_row_changed(old_v);
        }
        s.table_model.notify_row_changed(row);
        if let Some(w) = weak.upgrade() {
            sync_inspector_to_window(&w, &s.store.borrow());
        }
    });

    let st = Rc::clone(state);
    app.on_toggle_selected_row_enabled(move || {
        let s = st.borrow();
        let toggled_vis = {
            let mut store = s.store.borrow_mut();
            let vis = store.selected_visual_row().and_then(|vis| {
                let entry_idx = *store.visible_indices.get(vis)? as usize;
                let entry = store.entries.get_mut(entry_idx)?;
                entry.set_enabled(!entry.is_enabled());
                Some(vis)
            });
            if vis.is_some() {
                store.invalidate_snapshot();
            }
            vis
        };
        if let Some(vis) = toggled_vis {
            s.table_model.notify_row_changed(vis);
            s.trigger_preview();
        }
    });
}

fn wire_bulk_toggle_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    app.on_toggle_row_enabled(move |visual_row| {
        let Ok(row) = usize::try_from(visual_row) else {
            return;
        };
        let s = st.borrow();
        {
            let mut store = s.store.borrow_mut();
            if let Some(&entry_idx) = store.visible_indices.get(row)
                && let Some(entry) = store.entries.get_mut(entry_idx as usize)
            {
                entry.set_enabled(!entry.is_enabled());
                store.invalidate_snapshot();
            }
        }
        s.table_model.notify_row_changed(row);
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    app.on_select_all_rows(move || update_visible_enabled(&st.borrow(), |_| true));

    let st = Rc::clone(state);
    app.on_deselect_all_rows(move || update_visible_enabled(&st.borrow(), |_| false));

    let st = Rc::clone(state);
    app.on_invert_row_selection(move || update_visible_enabled(&st.borrow(), |cur| !cur));

    wire_batch_select_and_order_callbacks(app, state);
}

fn wire_batch_select_and_order_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_apply_batch_select(move |pattern, mode, case_sensitive, enable| {
        if let Some(w) = weak.upgrade() {
            handle_batch_select(
                &st.borrow(),
                &w,
                pattern.as_str(),
                mode,
                case_sensitive,
                enable,
            );
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_reverse_list_order(move || {
        let s = st.borrow();
        s.store.borrow_mut().reverse_entries();
        finish_list_reorder(&s, &weak, "已反轉列表順序（流水號將依新順序重算）");
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_shuffle_list_order(move || {
        let s = st.borrow();
        s.store.borrow_mut().shuffle_entries();
        finish_list_reorder(&s, &weak, "已隨機打亂列表順序（流水號將依新順序重算）");
    });
}

fn handle_batch_select(
    s: &AppState,
    w: &AppWindow,
    pattern: &str,
    mode: i32,
    case_sensitive: bool,
    enable: bool,
) {
    match s
        .store
        .borrow_mut()
        .batch_check_pattern(pattern, mode, case_sensitive, enable)
    {
        Ok(matched) => {
            s.table_model.notify_reset();
            s.trigger_preview();
            let verb = if enable { "勾選" } else { "取消勾選" };
            s.show_toast(w, format!("已依條件{verb} {matched} 個符合項目"));
        }
        Err(err) => s.show_toast(w, format!("條件語法錯誤：{err}")),
    }
}

fn finish_list_reorder(s: &AppState, weak: &slint::Weak<AppWindow>, msg: &str) {
    s.table_model.notify_reset();
    if let Some(w) = weak.upgrade() {
        w.set_sort_col(0);
        sync_inspector_to_window(&w, &s.store.borrow());
        s.show_toast(&w, msg);
    }
    s.trigger_preview();
}

fn update_visible_enabled(s: &AppState, next_state: impl Fn(bool) -> bool) {
    {
        let mut store = s.store.borrow_mut();
        let TableStore {
            entries,
            visible_indices,
            ..
        } = &mut *store;
        for &idx in visible_indices.iter() {
            if let Some(entry) = entries.get_mut(idx as usize) {
                entry.set_enabled(next_state(entry.is_enabled()));
            }
        }
        store.invalidate_snapshot();
    }
    s.table_model.notify_reset();
    s.trigger_preview();
}
