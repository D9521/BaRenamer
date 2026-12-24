//! Slint callbacks for method pipeline editing, preset manager/import/export,
//! Regex Helper dialog, and Tag Browser dialog.

use crate::AppWindow;
use crate::app::state::AppState;
use crate::ui_bridge::clipboard;
use crate::ui_bridge::file_dialog;
use crate::ui_bridge::method_mapper::{
    append_tag_to_field, apply_flag_edit, apply_int_edit, apply_regex_recipe_to_node,
    apply_text_edit, build_quick_starter, build_tag_catalog_for_category, default_method_node,
};
use barenamer::core::pipeline::RenameMethod;
use barenamer::core::preset::{
    PresetFile, delete_saved_preset, load_preset, save_named_preset, save_preset,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

pub fn wire_pipeline_and_preset_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_preset_manager_callbacks(app, state);
    wire_preset_file_callbacks(app, state);
    wire_method_structure_callbacks(app, state);
    wire_method_card_toggle_callbacks(app, state);
    wire_method_card_reorder_callbacks(app, state);
    wire_method_field_callbacks(app, state);
    wire_regex_helper_callbacks(app, state);
    wire_tag_browser_callbacks(app, state);
}

fn wire_preset_manager_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_preset_manager(move || {
        let Some(w) = weak.upgrade() else { return };
        st.borrow_mut().refresh_saved_presets_ui(&w);
        w.set_show_preset_manager(true);
    });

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
            Err(e) => s.show_toast(&w, format!("儲存預設失敗：{e}")),
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_apply_saved_preset(move |idx| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        let Some(info) = s.saved_presets_cache.get(i).cloned() else {
            return;
        };
        match load_preset(&info.path) {
            Ok(preset) => {
                s.replace_methods(preset.methods, Some(&w));
                s.show_toast(&w, format!("已套用預設：{}", preset.name));
            }
            Err(e) => s.show_toast(&w, format!("載入預設失敗：{e}")),
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_delete_saved_preset(move |idx| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        let Some(info) = s.saved_presets_cache.get(i).cloned() else {
            return;
        };
        let dir = s.storage.presets_dir();
        match delete_saved_preset(&dir, &info.path) {
            Ok(()) => {
                s.refresh_saved_presets_ui(&w);
                s.show_toast(&w, format!("已刪除預設：{}", info.name));
            }
            Err(e) => s.show_toast(&w, format!("刪除失敗：{e}")),
        }
    });
}

fn wire_preset_file_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_save_preset(move || {
        let Some(path) = file_dialog::save_json_file("儲存預設方案 (.json)", "preset.json")
        else {
            return;
        };
        let s = st.borrow();
        let name = path.file_stem().map_or_else(
            || "預設方案".to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let preset = PresetFile::new(name, s.methods.clone());
        let msg = match save_preset(&path, &preset) {
            Ok(()) => format!("已儲存預設方案：{}", path.display()),
            Err(e) => format!("儲存失敗：{e}"),
        };
        if let Some(w) = weak.upgrade() {
            s.show_toast(&w, msg);
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_load_preset(move || {
        let Some(path) = file_dialog::pick_json_file("載入預設方案 (.json)") else {
            return;
        };
        match load_preset(&path) {
            Ok(preset) => {
                let mut s = st.borrow_mut();
                let win = weak.upgrade();
                s.replace_methods(preset.methods, win.as_ref());
                if let Some(w) = win {
                    s.show_toast(&w, format!("已載入預設：{}", preset.name));
                }
            }
            Err(e) => {
                if let Some(w) = weak.upgrade() {
                    st.borrow().show_toast(&w, format!("載入失敗：{e}"));
                }
            }
        }
    });
}

fn wire_method_structure_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_add_method(move |kind| {
        let mut s = st.borrow_mut();
        s.record_methods_snapshot(weak.upgrade().as_ref());
        let id = s.next_method_id;
        s.next_method_id = s.next_method_id.saturating_add(1);
        s.methods.push(default_method_node(id, kind));
        s.sync_methods_to_ui();
        s.trigger_preview();
    });

    wire_pipeline_history_callbacks(app, state);
    wire_pipeline_bulk_callbacks(app, state);
}

fn wire_pipeline_history_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_undo_methods(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        if s.undo_methods(&w) {
            s.show_toast(&w, "已復原上一步規則修改");
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_redo_methods(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        if s.redo_methods(&w) {
            s.show_toast(&w, "已重做規則修改");
        }
    });
}

fn wire_pipeline_bulk_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_clear_methods(move || {
        let mut s = st.borrow_mut();
        let win = weak.upgrade();
        if !s.methods.is_empty() {
            s.record_methods_snapshot(win.as_ref());
        }
        s.methods.clear();
        s.invalidate_dialog_targets();
        s.sync_methods_to_ui();
        if let Some(w) = win {
            w.set_regex_error_idx(-1);
            w.set_regex_error_msg(SharedString::default());
        }
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_apply_quick_starter(move |starter_id| {
        let mut s = st.borrow_mut();
        let win = weak.upgrade();
        s.record_methods_snapshot(win.as_ref());
        let mut next_id = s.next_method_id;
        let (label, nodes) = build_quick_starter(starter_id, &mut next_id);
        s.next_method_id = next_id;
        s.methods = nodes;
        s.invalidate_dialog_targets();
        s.sync_methods_to_ui();
        s.trigger_preview();
        if let Some(w) = win {
            s.show_toast(&w, format!("已套用快速範本：{label}"));
        }
    });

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

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_all_methods(move || {
        let mut s = st.borrow_mut();
        s.record_methods_snapshot(weak.upgrade().as_ref());
        let any_enabled = s.methods.iter().any(|m| m.enabled);
        for m in &mut s.methods {
            m.enabled = !any_enabled;
        }
        s.sync_methods_to_ui();
        s.trigger_preview();
    });
}

fn wire_method_card_toggle_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_method_enabled(move |idx, enabled| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                m.enabled = enabled;
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_toggle_method_collapsed(move |idx| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if let Some(m) = s.methods.get_mut(i) {
            m.collapsed = !m.collapsed;
            s.sync_methods_to_ui();
            if let Some(w) = weak.upgrade() {
                let all_collapsed = !s.methods.is_empty() && s.methods.iter().all(|c| c.collapsed);
                w.set_all_methods_collapsed(all_collapsed);
            }
        }
    });
}

fn wire_method_card_reorder_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_move_method_up(move |idx| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i > 0 && i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            s.methods.swap(i - 1, i);
            s.invalidate_dialog_targets();
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_move_method_down(move |idx| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i + 1 < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            s.methods.swap(i, i + 1);
            s.invalidate_dialog_targets();
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_duplicate_method(move |idx| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        let Some(mut copy) = s.methods.get(i).cloned() else {
            return;
        };
        s.record_methods_snapshot(weak.upgrade().as_ref());
        copy.id = s.next_method_id;
        s.next_method_id = s.next_method_id.saturating_add(1);
        s.methods.insert(i + 1, copy);
        s.invalidate_dialog_targets();
        s.sync_methods_to_ui();
        s.trigger_preview();
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_remove_method(move |idx| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            s.methods.remove(i);
            s.invalidate_dialog_targets();
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });
}

fn wire_method_field_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_edit_method_text(move |idx, field, val| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_text_edit_snapshot(i, field.as_str(), weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                apply_text_edit(m, field.as_str(), val.as_str());
            }
            // Intentionally DO NOT call sync_methods_to_ui() here to keep TextInput focus.
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_edit_method_flag(move |idx, field, val| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                apply_flag_edit(m, field.as_str(), val);
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_edit_method_int(move |idx, field, val| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                apply_int_edit(m, field.as_str(), val);
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    wire_method_tag_field_callbacks(app, state);
}

fn wire_method_tag_field_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_append_method_tag(move |idx, field, tag| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                append_tag_to_field(m, field.as_str(), tag.as_str());
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_clear_method_field(move |idx, field| {
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        if i < s.methods.len() {
            s.record_methods_snapshot(weak.upgrade().as_ref());
            if let Some(m) = s.methods.get_mut(i) {
                apply_text_edit(m, field.as_str(), "");
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
        }
    });
}

fn wire_regex_helper_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_regex_helper(move |idx| {
        let Some(w) = weak.upgrade() else { return };
        let Ok(i) = usize::try_from(idx) else { return };
        let mut s = st.borrow_mut();
        s.regex_helper_target = Some(i);
        let (pat, repl) = extract_regex_fields(s.methods.get(i));
        let sample = pick_regex_sample(&s);
        w.set_regex_test_pattern(SharedString::from(pat.as_str()));
        w.set_regex_test_replace(SharedString::from(repl.as_str()));
        w.set_regex_test_sample(SharedString::from(sample.as_str()));
        w.set_regex_helper_tab(i32::from(!pat.is_empty()));
        s.update_regex_tester_ui(&w, &pat, &repl, &sample);
        w.set_show_regex_helper(true);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_regex_test_changed(move |pat, repl, sample| {
        let Some(w) = weak.upgrade() else { return };
        st.borrow()
            .update_regex_tester_ui(&w, pat.as_str(), repl.as_str(), sample.as_str());
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_apply_regex_recipe(move |pat, repl| {
        let mut s = st.borrow_mut();
        if let Some(idx) = s.regex_helper_target.take()
            && idx < s.methods.len()
        {
            let win = weak.upgrade();
            s.record_methods_snapshot(win.as_ref());
            if let Some(m) = s.methods.get_mut(idx) {
                apply_regex_recipe_to_node(m, pat.as_str(), repl.as_str());
            }
            s.sync_methods_to_ui();
            s.trigger_preview();
            if let Some(w) = win {
                s.show_toast(&w, "已套用正則表達式規則");
            }
        }
    });
}

fn wire_tag_browser_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let weak = app.as_weak();
    app.on_open_tag_browser(move |_idx, _field| {
        if let Some(w) = weak.upgrade() {
            open_tag_browser_window(&w);
        }
    });

    let weak = app.as_weak();
    app.on_open_tag_browser_global(move || {
        if let Some(w) = weak.upgrade() {
            open_tag_browser_window(&w);
        }
    });

    let weak = app.as_weak();
    app.on_tag_browser_category_changed(move |cat| {
        if let Some(w) = weak.upgrade() {
            w.set_tag_catalog(ModelRc::new(VecModel::from(
                build_tag_catalog_for_category(cat),
            )));
        }
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_copy_tag_from_browser(move |tag| {
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        match clipboard::copy_text(tag.as_str()) {
            Ok(()) => {
                w.set_show_tag_browser(false);
                s.show_toast(&w, format!("已複製標籤：{tag}（Ctrl+V 貼至任意欄位）"));
            }
            Err(e) => s.show_toast(&w, format!("複製失敗：{e}")),
        }
    });
}

fn open_tag_browser_window(w: &AppWindow) {
    let cat = w.get_tag_browser_cat();
    w.set_tag_catalog(ModelRc::new(VecModel::from(
        build_tag_catalog_for_category(cat),
    )));
    w.set_show_tag_browser(true);
}

fn extract_regex_fields(node: Option<&barenamer::core::pipeline::MethodNode>) -> (String, String) {
    node.map_or_else(Default::default, |m| match &m.method {
        RenameMethod::Replace {
            find, replace_with, ..
        } => (find.clone(), replace_with.clone()),
        RenameMethod::RemovePattern { pattern, .. } => (pattern.clone(), String::new()),
        _ => (String::new(), String::new()),
    })
}

fn pick_regex_sample(s: &AppState) -> String {
    let store = s.store.borrow();
    store
        .selected_visual_row()
        .and_then(|v| store.visible_indices.get(v))
        .and_then(|&ei| store.entries.get(ei as usize))
        .or_else(|| store.entries.first())
        .map_or_else(
            || "[Sub] IMG_2025-08-14_001".to_string(),
            |e| e.stem().to_string(),
        )
}
