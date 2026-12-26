//! Configuration persistence (dirty-checked & debounced), `SettingsData` projection,
//! toast notifications, and incremental scan dispatch helpers.

use super::AppState;
use crate::app::current_ui_state;
use crate::ui_bridge::worker::WorkerCommand;
use crate::{AppWindow, SettingsData};
use barenamer::core::collision::{normalize_dir_key, normalize_name_key};
use barenamer::core::config::IllegalCharPolicy;
use barenamer::core::scanner::ScanOptions;
use barenamer::core::shell_ext::is_context_menu_registered;
use barenamer::core::undo::UndoStore;
use barenamer::core::updater::CURRENT_VERSION;
use slint::{ComponentHandle, SharedString, TimerMode};
use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

impl AppState {
    pub fn existing_dedup_keys(&self) -> HashSet<(String, String)> {
        let store = self.store.borrow();
        let mut keys = HashSet::with_capacity(store.entries.len());
        for entry in &store.entries {
            if let Some(dir) = store.dirs.get(entry.dir_id) {
                keys.insert((normalize_dir_key(dir), normalize_name_key(&entry.name)));
            }
        }
        keys
    }

    pub fn scan_paths_incremental_async(&self, inputs: Vec<PathBuf>, options: ScanOptions) {
        if inputs.is_empty() {
            return;
        }
        self.worker.send(WorkerCommand::ScanPathsIncremental {
            inputs,
            options,
            existing_keys: self.existing_dedup_keys(),
        });
    }

    pub fn default_drop_scan_options(&self) -> ScanOptions {
        ScanOptions {
            recursive: self.config.drop_recursive,
            extensions: Vec::new(),
            include_files: true,
            include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
        }
    }

    pub fn show_toast(&self, window: &AppWindow, msg: impl Into<SharedString>) {
        window.set_toast_text(msg.into());
        let weak = window.as_weak();
        self.toast_timer
            .start(TimerMode::SingleShot, Duration::from_secs(4), move || {
                if let Some(w) = weak.upgrade() {
                    w.set_toast_text(SharedString::default());
                }
            });
    }

    /// Synchronizes `config.last_methods` with `self.methods` based on `restore_last_pipeline`.
    pub fn sync_last_methods_to_config(&mut self) {
        if self.config.restore_last_pipeline {
            self.config.last_methods.clone_from(&self.methods);
        } else {
            self.config.last_methods.clear();
        }
    }

    /// Marks configuration dirty and schedules a single-shot 500ms debounced disk write.
    pub fn persist_config(&mut self) {
        if self.is_audit_mode {
            return;
        }
        self.config_dirty = true;
        self.config_save_timer
            .start(TimerMode::SingleShot, Duration::from_millis(500), || {
                if let Some(st) = current_ui_state() {
                    st.borrow_mut().flush_config_if_dirty();
                }
            });
    }

    /// Immediately persists pending configuration changes if dirty (cancels debounce timer).
    pub fn flush_config_if_dirty(&mut self) {
        if self.is_audit_mode || !self.config_dirty {
            return;
        }
        self.config_save_timer.stop();
        self.config_dirty = false;
        self.persist_config_now();
    }

    /// Persists current configuration (including `last_methods`) immediately; underlying
    /// `AppConfig::save_to` performs a content comparison and skips disk I/O when unchanged.
    pub fn persist_config_now(&mut self) {
        if self.is_audit_mode {
            return;
        }
        self.config_save_timer.stop();
        self.config_dirty = false;
        self.sync_last_methods_to_config();
        // Best-effort persistence on UI state changes; read-only environments remain usable.
        drop(self.config.save_to(&self.storage.config_path()));
    }

    pub fn to_settings_data(&self) -> SettingsData {
        SettingsData {
            remember_window_geometry: self.config.remember_window_geometry,
            restore_last_pipeline: self.config.restore_last_pipeline,
            confirm_before_batch: self.config.confirm_before_batch,
            clear_after_batch: self.config.clear_after_batch,
            debounce_ms: i32::try_from(self.config.debounce_ms).unwrap_or(70),
            conflict_sep_idx: self.config.conflict_sep_index(),
            conflict_start: i32::try_from(self.config.conflict_start).unwrap_or(1),
            conflict_pad: i32::try_from(self.config.conflict_pad).unwrap_or(1),
            illegal_char_policy: self.config.illegal_char_policy.to_index(),
            illegal_char_repl: SharedString::from(self.config.illegal_char_replacement.as_str()),
            natural_sort: self.config.natural_sort,
            pair_renaming: self.config.pair_renaming,
            drop_recursive: self.config.drop_recursive,
            drop_include_dirs: self.config.drop_include_dirs,
            ignore_system_hidden: self.config.ignore_system_hidden,
            undo_max_batches: i32::try_from(self.config.undo_max_batches).unwrap_or(50),
            undo_retention_days: i32::try_from(self.config.undo_retention_days).unwrap_or(30),
            live_disk_check: self.config.live_disk_check,
            context_menu_registered: is_context_menu_registered(),
            portable_mode: self.storage.is_portable(),
            portable_forced_cli: self.storage.is_forced_by_cli(),
            config_path_display: SharedString::from(self.storage.display_config_path()),
            auto_check_updates: self.config.auto_check_updates,
            current_version: SharedString::from(CURRENT_VERSION),
        }
    }

    pub fn apply_settings_data(&mut self, data: &SettingsData) {
        self.config.remember_window_geometry = data.remember_window_geometry;
        self.config.restore_last_pipeline = data.restore_last_pipeline;
        self.config.confirm_before_batch = data.confirm_before_batch;
        self.config.clear_after_batch = data.clear_after_batch;
        self.config.debounce_ms = u64::try_from(data.debounce_ms.clamp(20, 400)).unwrap_or(70);
        self.config.set_conflict_sep_index(data.conflict_sep_idx);
        self.config.conflict_start = usize::try_from(data.conflict_start.clamp(1, 99)).unwrap_or(1);
        self.config.conflict_pad = usize::try_from(data.conflict_pad.clamp(1, 4)).unwrap_or(1);
        self.config.illegal_char_policy = IllegalCharPolicy::from_index(data.illegal_char_policy);
        self.config.illegal_char_replacement = data.illegal_char_repl.to_string();
        self.config.natural_sort = data.natural_sort;
        self.config.pair_renaming = data.pair_renaming;
        self.config.drop_recursive = data.drop_recursive;
        self.config.drop_include_dirs = data.drop_include_dirs;
        self.config.ignore_system_hidden = data.ignore_system_hidden;
        self.config.undo_max_batches =
            usize::try_from(data.undo_max_batches.clamp(5, 500)).unwrap_or(50);
        self.config.undo_retention_days =
            u64::try_from(data.undo_retention_days.clamp(1, 365)).unwrap_or(30);
        self.config.live_disk_check = data.live_disk_check;
        self.config.auto_check_updates = data.auto_check_updates;

        self.undo_store = UndoStore::with_dir(self.storage.undo_dir()).with_limits(
            self.config.undo_max_batches,
            self.config.undo_retention_days,
        );
        {
            let mut store = self.store.borrow_mut();
            store.natural_sort = self.config.natural_sort;
            store.rebuild_view_indices();
        }
        self.table_model.notify_reset();
        self.persist_config();
    }
}
