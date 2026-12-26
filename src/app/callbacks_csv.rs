//! CSV data import (`<CSV:col>` & direct 2-column rename overrides) and preview CSV export callbacks.

use crate::AppWindow;
use crate::app::state::AppState;
use crate::ui_bridge::file_dialog;
use barenamer::core::csv_io::{CsvMatchMode, CsvTable, export_preview_csv, read_csv_file_bounded};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub fn wire_csv_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_csv_dialog_open_and_clear(app, state);
    wire_csv_import_and_options(app, state);
    wire_csv_apply_and_export(app, state);
}

fn wire_csv_dialog_open_and_clear(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_open_csv_dialog(move || {
        let Some(w) = weak.upgrade() else { return };
        st.borrow().sync_csv_to_ui(&w);
        w.set_show_csv_dialog(true);
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_csv_clear(move || {
        let Some(w) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        s.csv_table = None;
        s.csv_raw_source = None;
        s.sync_csv_to_ui(&w);
        s.trigger_preview();
        s.show_toast(&w, "已清除匯入的 CSV 資料");
    });
}

fn wire_csv_import_and_options(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_csv_import_callback(app, state);
    wire_csv_options_callback(app, state);
}

fn wire_csv_import_callback(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_csv_import(move || {
        let Some(w) = weak.upgrade() else { return };
        let Some(path) = file_dialog::pick_csv_file("匯入 CSV / TSV 表格檔案") else {
            return;
        };
        let raw_text = match read_csv_file_bounded(&path) {
            Ok(t) => t,
            Err(e) => {
                st.borrow().show_toast(&w, format!("讀取 CSV 失敗：{e}"));
                return;
            }
        };
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("data.csv")
            .to_string();
        let has_header = w.get_csv_has_header();
        let match_mode = csv_match_mode_from_int(w.get_csv_match_mode());
        let table = CsvTable::parse(&name, &raw_text, has_header, match_mode);
        let rows = table.row_count();
        let cols = table.col_count();

        let mut s = st.borrow_mut();
        s.csv_raw_source = Some((name, raw_text));
        s.csv_table = Some(Arc::new(table));
        s.sync_csv_to_ui(&w);
        s.trigger_preview();
        s.show_toast(
            &w,
            format!("已匯入 CSV（{rows} 列 × {cols} 欄），可使用 <CSV:1> 等標籤"),
        );
    });
}

fn wire_csv_options_callback(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_csv_options_changed(move |has_header, mode_int| {
        let Some(w) = weak.upgrade() else { return };
        let mut s = st.borrow_mut();
        let match_mode = csv_match_mode_from_int(mode_int);

        // Reuse the already-parsed table when only `match_mode` changed (no re-parse or raw clone).
        if let Some(table_arc) = s.csv_table.as_mut()
            && table_arc.has_header == has_header
        {
            Arc::make_mut(table_arc).set_match_mode(match_mode);
            s.sync_csv_to_ui(&w);
            s.trigger_preview();
            return;
        }

        let Some((name, raw)) = s.csv_raw_source.as_ref() else {
            return;
        };
        let table = CsvTable::parse(name.as_str(), raw.as_str(), has_header, match_mode);
        s.csv_table = Some(Arc::new(table));
        s.sync_csv_to_ui(&w);
        s.trigger_preview();
    });
}

fn wire_csv_apply_and_export(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_csv_apply_overrides(move || {
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        let Some(tbl) = s.csv_table.as_deref() else {
            return;
        };
        let applied = {
            let mut store = s.store.borrow_mut();
            let overrides = tbl.build_rename_overrides(&store.entries);
            let count = overrides.len();
            for (id, new_name) in overrides {
                store.manual_overrides.insert(id, new_name);
            }
            if count > 0 {
                store.invalidate_snapshot();
            }
            count
        };
        s.trigger_preview();
        w.set_show_csv_dialog(false);
        s.show_toast(&w, format!("已將 CSV 套用至 {applied} 個檔案（手動覆寫）"));
    });

    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_csv_export_preview(move || {
        let Some(w) = weak.upgrade() else { return };
        let Some(path) = file_dialog::save_csv_file("匯出預覽清單為 CSV", "barenamer_preview.csv")
        else {
            return;
        };
        let s = st.borrow();
        let store = s.store.borrow();
        let default_target = (s.batch_mode != barenamer::core::model::BatchMode::Rename)
            .then(|| s.target_dir.as_deref())
            .flatten();
        match export_preview_csv(
            &path,
            &store.entries,
            &store.dirs,
            &store.previews,
            default_target,
        ) {
            Ok(()) => s.show_toast(&w, format!("已匯出 {} 筆預覽至 CSV", store.entries.len())),
            Err(e) => s.show_toast(&w, format!("匯出 CSV 失敗：{e}")),
        }
    });
}

fn csv_match_mode_from_int(val: i32) -> CsvMatchMode {
    if val == 1 {
        CsvMatchMode::ByFilenameColumn
    } else {
        CsvMatchMode::ByRowOrder
    }
}
