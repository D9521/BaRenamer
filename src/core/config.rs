//! Persistent user configuration & window geometry stored at `%LOCALAPPDATA%\BaRenamer\config.json`.

use crate::core::error::CoreError;
use crate::core::pipeline::MethodNode;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// How to handle illegal Windows filename characters (`<>:"/\|?*`) produced by tags/rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum IllegalCharPolicy {
    /// Block execution and highlight the row as invalid.
    #[default]
    Fail,
    /// Automatically strip illegal characters.
    Remove,
    /// Automatically replace illegal characters with `illegal_char_replacement`.
    Replace,
}

impl IllegalCharPolicy {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Remove,
            2 => Self::Replace,
            _ => Self::Fail,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Fail => 0,
            Self::Remove => 1,
            Self::Replace => 2,
        }
    }
}

/// Persistent application settings & window geometry.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    // --- Window Geometry & Layout ---
    pub remember_window_geometry: bool,
    pub window_width: f32,
    pub window_height: f32,
    pub window_x: Option<i32>,
    pub window_y: Option<i32>,
    pub window_maximized: bool,
    pub left_panel_width: f32,

    // --- General Behavior ---
    pub restore_last_pipeline: bool,
    pub confirm_before_batch: bool,
    pub clear_after_batch: bool,
    pub debounce_ms: u64,
    pub last_methods: Vec<MethodNode>,

    // --- Renaming & Collision Details ---
    /// Separator format for `AppendNumber`: `"_"`, `"-"`, `" "`, or `"()"`.
    pub conflict_sep: String,
    pub conflict_start: usize,
    pub conflict_pad: usize,
    pub illegal_char_policy: IllegalCharPolicy,
    pub illegal_char_replacement: String,
    pub natural_sort: bool,
    pub pair_renaming: bool,

    // --- Import & Scan Defaults ---
    pub drop_recursive: bool,
    pub drop_include_dirs: bool,
    pub ignore_system_hidden: bool,

    // --- Undo & Performance ---
    pub undo_max_batches: usize,
    pub undo_retention_days: u64,
    pub live_disk_check: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            remember_window_geometry: true,
            window_width: 1280.0,
            window_height: 780.0,
            window_x: None,
            window_y: None,
            window_maximized: false,
            left_panel_width: 330.0,
            restore_last_pipeline: true,
            confirm_before_batch: true,
            clear_after_batch: false,
            debounce_ms: 70,
            last_methods: Vec::new(),
            conflict_sep: "_".to_string(),
            conflict_start: 1,
            conflict_pad: 1,
            illegal_char_policy: IllegalCharPolicy::Fail,
            illegal_char_replacement: "_".to_string(),
            natural_sort: true,
            pair_renaming: false,
            drop_recursive: true,
            drop_include_dirs: false,
            ignore_system_hidden: true,
            undo_max_batches: 50,
            undo_retention_days: 30,
            live_disk_check: true,
        }
    }
}

impl AppConfig {
    /// Returns the default config file path (`%LOCALAPPDATA%\BaRenamer\config.json` on Windows).
    pub fn default_path() -> PathBuf {
        ProjectDirs::from("com", "BaRenamer", "BaRenamer")
            .map(|p| p.data_local_dir().join("config.json"))
            .unwrap_or_else(|| PathBuf::from(".barenamer_config.json"))
    }

    /// Loads config from `path`, gracefully falling back to defaults if missing or corrupt.
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn load_default() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Persists config to `path` cleanly.
    pub fn save_to(&self, path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|e| CoreError::io(parent, e))?;
        }
        let json = serde_json::to_string_pretty(self)?;
        fs::write(path, json).map_err(|e| CoreError::io(path, e))
    }

    pub fn save_default(&self) -> Result<(), CoreError> {
        self.save_to(&Self::default_path())
    }

    /// Clamps window dimensions and panel width to safe ergonomic bounds.
    pub fn sanitized_dimensions(&self) -> (f32, f32, f32) {
        let w = self.window_width.clamp(960.0, 3840.0);
        let h = self.window_height.clamp(600.0, 2160.0);
        let left = self.left_panel_width.clamp(260.0, 580.0);
        (w, h, left)
    }

    /// Maps `conflict_sep` to UI segmented index: `0="_"`, `1="-"`, `2=" "`, `3="()"`.
    pub fn conflict_sep_index(&self) -> i32 {
        match self.conflict_sep.as_str() {
            "-" => 1,
            " " => 2,
            "()" => 3,
            _ => 0,
        }
    }

    pub fn set_conflict_sep_index(&mut self, idx: i32) {
        self.conflict_sep = match idx {
            1 => "-".to_string(),
            2 => " ".to_string(),
            3 => "()".to_string(),
            _ => "_".to_string(),
        };
    }
}
