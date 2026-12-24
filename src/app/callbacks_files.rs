//! Slint callbacks for file/folder import, batch mode, preview table filtering/sorting,
//! row selection, clipboard paste/copy, and per-row manual overrides.

use crate::AppWindow;
use crate::app::open_in_explorer;
use crate::app::state::AppState;
use crate::ui_bridge::table_model::{
    apply_stats_to_window, sort_column_from_id, status_filter_from_id, sync_inspector_to_window,
};
use crate::ui_bridge::worker::WorkerCommand;
use crate::ui_bridge::{clipboard, file_dialog};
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
    wire_row_mutation_callbacks(app, state);
    wire_inspector_and_clipboard_callbacks(app, state);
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
            s.config.last_folder_recursive = recursive;
            s.config.last_folder_extensions = ext_raw.to_string();
            s.config.last_folder_import_mode = import_mode;
            s.persist_config();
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
        s.config.left_panel_width = px.clamp(260.0, 580.0);
        s.persist_config();
    });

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
            store.selected_visual_row().and_then(|vis| {
                let entry_idx = *store.visible_indices.get(vis)? as usize;
                let entry = store.entries.get_mut(entry_idx)?;
                entry.set_enabled(!entry.is_enabled());
                Some(vis)
            })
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
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        let res = s.store.borrow_mut().batch_check_pattern(
            pattern.as_str(),
            mode,
            case_sensitive,
            enable,
        );
        match res {
            Ok(matched) => {
                s.table_model.notify_reset();
                s.trigger_preview();
                let verb = if enable { "勾選" } else { "取消勾選" };
                s.show_toast(&w, format!("已依條件{verb} {matched} 個符合項目"));
            }
            Err(err) => s.show_toast(&w, format!("條件語法錯誤：{err}")),
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_reverse_list_order(move || {
        let s = st.borrow();
        s.store.borrow_mut().reverse_entries();
        s.table_model.notify_reset();
        if let Some(w) = weak.upgrade() {
            w.set_sort_col(0);
            sync_inspector_to_window(&w, &s.store.borrow());
            s.show_toast(&w, "已反轉列表順序（流水號將依新順序重算）");
        }
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_shuffle_list_order(move || {
        let s = st.borrow();
        s.store.borrow_mut().shuffle_entries();
        s.table_model.notify_reset();
        if let Some(w) = weak.upgrade() {
            w.set_sort_col(0);
            sync_inspector_to_window(&w, &s.store.borrow());
            s.show_toast(&w, "已隨機打亂列表順序（流水號將依新順序重算）");
        }
        s.trigger_preview();
    });
}

fn update_visible_enabled(s: &AppState, next_state: impl Fn(bool) -> bool) {
    {
        let mut store = s.store.borrow_mut();
        let indices = store.visible_indices.clone();
        for idx in indices {
            if let Some(entry) = store.entries.get_mut(idx as usize) {
                entry.set_enabled(next_state(entry.is_enabled()));
            }
        }
    }
    s.table_model.notify_reset();
    s.trigger_preview();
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

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_copy_selected_orig(move || copy_selected_field(&st.borrow(), &weak, true));

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_copy_selected_new(move || copy_selected_field(&st.borrow(), &weak, false));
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
