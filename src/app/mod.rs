//! Application UI controller modules (binary-crate only; keeps `core` UI-free).

pub mod callbacks_csv;
pub mod callbacks_execution;
pub mod callbacks_files;
pub mod callbacks_pipeline;
pub mod callbacks_rows;
pub mod callbacks_settings;
pub mod callbacks_update;
pub mod mem_audit;
pub mod state;
pub mod worker_events;

use crate::AppWindow;
use crate::ui_bridge::table_model::format_unix_time_with_fmt;
use barenamer::core::model::BatchMode;
use slint::Weak;
use state::AppState;
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

thread_local! {
    static UI_STATE: RefCell<Option<Rc<RefCell<AppState>>>> = const { RefCell::new(None) };
}

pub fn set_ui_state(state: Rc<RefCell<AppState>>) {
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });
}

pub fn clear_ui_state() {
    UI_STATE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}

pub fn current_ui_state() -> Option<Rc<RefCell<AppState>>> {
    UI_STATE.with(|cell| cell.borrow().clone())
}

/// Posts a closure to the Slint event loop that runs only when both `AppWindow` and `UI_STATE` exist.
pub fn invoke_with_window_and_state<F>(weak: Weak<AppWindow>, f: F)
where
    F: FnOnce(&AppWindow, &Rc<RefCell<AppState>>) + Send + 'static,
{
    drop(slint::invoke_from_event_loop(move || {
        let Some(window) = weak.upgrade() else { return };
        let Some(state_rc) = current_ui_state() else {
            return;
        };
        f(&window, &state_rc);
    }));
}

pub fn format_unix_time(unix_secs: i64) -> String {
    let fallback = unix_secs.to_string();
    format_unix_time_with_fmt(unix_secs, "%Y-%m-%d %H:%M:%S", &fallback)
}

pub fn batch_mode_label(mode: BatchMode) -> &'static str {
    match mode {
        BatchMode::Rename => "重新命名",
        BatchMode::Copy => "複製",
        BatchMode::Move => "移動",
    }
}

pub fn open_in_explorer(path: &Path, select_item: bool) {
    #[cfg(windows)]
    {
        use std::ffi::OsString;
        use std::os::windows::process::CommandExt;

        let mut cmd = std::process::Command::new("explorer.exe");
        let has_quote = path.to_string_lossy().contains('"');
        if select_item && !has_quote {
            // Quote the target path inside `/select,"<path>"` so filenames containing commas work.
            let mut raw = OsString::from("/select,\"");
            raw.push(path.as_os_str());
            raw.push("\"");
            cmd.raw_arg(raw);
        } else {
            cmd.arg(path);
        }
        drop(cmd.spawn());
    }
    #[cfg(not(windows))]
    {
        let _ = (path, select_item);
    }
}

pub fn open_url_in_browser(url: &str) {
    if !url.starts_with("https://github.com/") {
        return;
    }
    #[cfg(windows)]
    {
        drop(std::process::Command::new("explorer.exe").arg(url).spawn());
    }
    #[cfg(not(windows))]
    {
        let _ = url;
    }
}

pub fn wire_all_callbacks(app: &AppWindow, state: &Rc<RefCell<AppState>>) {
    callbacks_files::wire_file_and_table_callbacks(app, state);
    callbacks_pipeline::wire_pipeline_and_preset_callbacks(app, state);
    callbacks_csv::wire_csv_callbacks(app, state);
    callbacks_settings::wire_settings_callbacks(app, state);
    callbacks_update::wire_update_callbacks(app, state);
    callbacks_execution::wire_execution_callbacks(app, state);
}
