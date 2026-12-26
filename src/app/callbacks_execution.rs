//! Slint callbacks for batch execution confirmation, mid-batch cancel/retry, and Undo dialog.

use crate::app::batch_mode_label;
use crate::app::state::AppState;
use crate::ui_bridge::table_model::sync_inspector_to_window;
use crate::ui_bridge::worker::WorkerCommand;
use crate::{AppWindow, FailureItem};
use barenamer::core::model::BatchMode;
use barenamer::core::undo::UndoItemCheck;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;

pub fn wire_execution_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    wire_batch_callbacks(app, state);
    wire_undo_dialog_callbacks(app, state);
}

fn wire_batch_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let st = Rc::clone(state);
    let weak = app.as_weak();
    app.on_request_start_batch(move || {
        let Some(w) = weak.upgrade() else { return };
        let s = st.borrow();
        if w.get_is_busy() {
            s.show_toast(&w, "批處理或還原正在進行中，請稍候…");
            return;
        }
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
    if w.get_is_busy() {
        s.show_toast(&w, "批處理或還原正在進行中，請稍候…");
        return;
    }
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
    if w.get_is_busy() {
        state
            .borrow()
            .show_toast(&w, "批處理或還原正在進行中，請稍候…");
        return;
    }
    let (batch, selected, undo_store, worker) = {
        let mut s = state.borrow_mut();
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
        s.release_undo_dialog_cache();
        (batch, selected, s.undo_store.clone(), Rc::clone(&s.worker))
    };
    w.set_show_undo_dialog(false);
    begin_undo_progress(&w, "正在安全還原批處理…", selected.len());
    worker.send(WorkerCommand::ExecuteUndo {
        batch,
        selected_indices: selected,
        undo_store,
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
