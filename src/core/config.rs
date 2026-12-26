//! Persistent user configuration, window geometry, and Standard/Portable storage layout.
//!
//! - Standard mode: `%LOCALAPPDATA%\BaRenamer\{config.json, undo\}`
//! - Portable mode: `<exe_dir>\data\{config.json, undo\}` (enabled via UI toggle,
//!   a `portable` / `portable.flag` marker beside the executable, existing `data/config.json`,
//!   or `--portable` CLI flag).

use crate::core::error::CoreError;
use crate::core::pipeline::MethodNode;
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_CONFIG_FILE_BYTES: u64 = 4 * 1024 * 1024;
static ATOMIC_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Marker file placed beside `BaRenamer.exe` to enable Portable Mode.
pub const PORTABLE_MARKER_FILE: &str = "portable";
/// Alternative marker file name recognized for Portable Mode.
pub const PORTABLE_MARKER_ALT_FILE: &str = "portable.flag";
/// Subdirectory beside `BaRenamer.exe` storing portable `config.json` and `undo/`.
pub const PORTABLE_DATA_DIR_NAME: &str = "data";
pub const CONFIG_FILE_NAME: &str = "config.json";
pub const UNDO_DIR_NAME: &str = "undo";
pub const PRESETS_DIR_NAME: &str = "presets";

/// Where `BaRenamer` stores its configuration and undo journal files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageMode {
    /// OS per-user application data directory (`%LOCALAPPDATA%\BaRenamer` on Windows).
    Standard,
    /// Self-contained `<exe_dir>\data` directory beside the executable.
    Portable,
}

/// Immutable descriptor of active Standard vs. Portable storage locations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageLayout {
    mode: StorageMode,
    exe_dir: Option<PathBuf>,
    standard_data_dir: PathBuf,
    portable_forced_by_cli: bool,
}

impl StorageLayout {
    /// Returns the OS standard per-user data directory (`%LOCALAPPDATA%\BaRenamer` on Windows).
    #[must_use]
    pub fn standard_data_dir_default() -> PathBuf {
        ProjectDirs::from("com", "BaRenamer", "BaRenamer").map_or_else(
            || PathBuf::from(".barenamer_data"),
            |p| p.data_local_dir().to_path_buf(),
        )
    }

    /// Deterministically resolves the active storage layout from explicit inputs.
    #[must_use]
    pub fn resolve(
        exe_dir: Option<PathBuf>,
        standard_data_dir: PathBuf,
        force_portable_cli: bool,
    ) -> Self {
        let has_portable_trigger = exe_dir.as_deref().is_some_and(has_portable_markers);
        let mode = if exe_dir.is_some() && (force_portable_cli || has_portable_trigger) {
            StorageMode::Portable
        } else {
            StorageMode::Standard
        };
        Self {
            mode,
            exe_dir,
            standard_data_dir,
            portable_forced_by_cli: force_portable_cli && mode == StorageMode::Portable,
        }
    }

    /// Detects the active storage layout for the running executable.
    #[must_use]
    pub fn detect_runtime(force_portable_cli: bool) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        Self::resolve(
            exe_dir,
            Self::standard_data_dir_default(),
            force_portable_cli,
        )
    }

    #[must_use]
    pub fn mode(&self) -> StorageMode {
        self.mode
    }

    #[must_use]
    pub fn is_portable(&self) -> bool {
        self.mode == StorageMode::Portable
    }

    #[must_use]
    pub fn is_forced_by_cli(&self) -> bool {
        self.portable_forced_by_cli
    }

    #[must_use]
    pub fn portable_data_dir(&self) -> Option<PathBuf> {
        self.exe_dir
            .as_ref()
            .map(|dir| dir.join(PORTABLE_DATA_DIR_NAME))
    }

    #[must_use]
    pub fn portable_marker_path(&self) -> Option<PathBuf> {
        self.exe_dir
            .as_ref()
            .map(|dir| dir.join(PORTABLE_MARKER_FILE))
    }

    #[must_use]
    pub fn standard_data_dir(&self) -> &Path {
        &self.standard_data_dir
    }

    /// Active root data directory for config and undo journals.
    #[must_use]
    pub fn active_data_dir(&self) -> PathBuf {
        match self.mode {
            StorageMode::Portable => self
                .portable_data_dir()
                .unwrap_or_else(|| self.standard_data_dir.clone()),
            StorageMode::Standard => self.standard_data_dir.clone(),
        }
    }

    #[must_use]
    pub fn config_path(&self) -> PathBuf {
        self.active_data_dir().join(CONFIG_FILE_NAME)
    }

    #[must_use]
    pub fn undo_dir(&self) -> PathBuf {
        self.active_data_dir().join(UNDO_DIR_NAME)
    }

    #[must_use]
    pub fn presets_dir(&self) -> PathBuf {
        self.active_data_dir().join(PRESETS_DIR_NAME)
    }

    /// Human-readable label for Settings footer display.
    #[must_use]
    pub fn display_config_path(&self) -> String {
        let prefix = if self.is_portable() {
            "便攜模式"
        } else {
            "本機模式"
        };
        format!("{prefix} · {}", self.config_path().display())
    }

    /// Switches between `Standard` and `Portable` storage, persisting `current_config` and
    /// migrating `.jsonl` undo journals & `.json` presets non-destructively.
    ///
    /// # Errors
    /// Returns `CoreError` if directory creation, marker update, config save, or file migration fails.
    pub fn switch_mode(
        &self,
        target_mode: StorageMode,
        current_config: &AppConfig,
    ) -> Result<Self, CoreError> {
        match target_mode {
            StorageMode::Portable => self.switch_to_portable(current_config),
            StorageMode::Standard => self.switch_to_standard(current_config),
        }
    }

    fn switch_to_portable(&self, current_config: &AppConfig) -> Result<Self, CoreError> {
        let exe_dir = self.exe_dir.as_ref().ok_or_else(|| {
            CoreError::io(
                Path::new("."),
                std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "無法取得程式所在目錄以啟用便攜模式",
                ),
            )
        })?;
        let data_dir = exe_dir.join(PORTABLE_DATA_DIR_NAME);
        fs::create_dir_all(&data_dir).map_err(|e| CoreError::io(&data_dir, e))?;

        let marker_path = exe_dir.join(PORTABLE_MARKER_FILE);
        if !marker_path.exists() {
            fs::write(
                &marker_path,
                "BaRenamer Portable Mode marker. Delete this file (and data/config.json) to return to Standard Mode.\n",
            )
            .map_err(|e| CoreError::io(&marker_path, e))?;
        }

        current_config.save_to(&data_dir.join(CONFIG_FILE_NAME))?;
        migrate_user_assets(&self.standard_data_dir, &data_dir)?;

        Ok(Self {
            mode: StorageMode::Portable,
            exe_dir: self.exe_dir.clone(),
            standard_data_dir: self.standard_data_dir.clone(),
            portable_forced_by_cli: self.portable_forced_by_cli,
        })
    }

    fn switch_to_standard(&self, current_config: &AppConfig) -> Result<Self, CoreError> {
        current_config.save_to(&self.standard_data_dir.join(CONFIG_FILE_NAME))?;

        if let Some(exe_dir) = &self.exe_dir {
            let portable_data = exe_dir.join(PORTABLE_DATA_DIR_NAME);
            migrate_user_assets(&portable_data, &self.standard_data_dir)?;

            for removable in [
                exe_dir.join(PORTABLE_MARKER_FILE),
                exe_dir.join(PORTABLE_MARKER_ALT_FILE),
                portable_data.join(CONFIG_FILE_NAME),
            ] {
                remove_file_if_exists(&removable)?;
            }
        }

        Ok(Self {
            mode: StorageMode::Standard,
            exe_dir: self.exe_dir.clone(),
            standard_data_dir: self.standard_data_dir.clone(),
            portable_forced_by_cli: false,
        })
    }
}

fn migrate_user_assets(src_root: &Path, dst_root: &Path) -> Result<(), CoreError> {
    copy_missing_files_with_ext(
        &src_root.join(UNDO_DIR_NAME),
        &dst_root.join(UNDO_DIR_NAME),
        "jsonl",
    )?;
    copy_missing_files_with_ext(
        &src_root.join(PRESETS_DIR_NAME),
        &dst_root.join(PRESETS_DIR_NAME),
        "json",
    )
}

fn has_portable_markers(exe_dir: &Path) -> bool {
    exe_dir.join(PORTABLE_MARKER_FILE).is_file()
        || exe_dir.join(PORTABLE_MARKER_ALT_FILE).is_file()
        || exe_dir
            .join(PORTABLE_DATA_DIR_NAME)
            .join(CONFIG_FILE_NAME)
            .is_file()
}

fn remove_file_if_exists(path: &Path) -> Result<(), CoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::io(path, e)),
    }
}

fn copy_missing_files_with_ext(src_dir: &Path, dst_dir: &Path, ext: &str) -> Result<(), CoreError> {
    if !src_dir.is_dir() {
        return Ok(());
    }
    let entries = fs::read_dir(src_dir).map_err(|e| CoreError::io(src_dir, e))?;
    let mut created_dst = false;
    for entry in entries.flatten() {
        let src_path = entry.path();
        if !src_path.is_file() || src_path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let Some(file_name) = src_path.file_name() else {
            continue;
        };
        if !created_dst {
            fs::create_dir_all(dst_dir).map_err(|e| CoreError::io(dst_dir, e))?;
            created_dst = true;
        }
        let dst_path = dst_dir.join(file_name);
        if !dst_path.exists() {
            fs::copy(&src_path, &dst_path).map_err(|e| CoreError::io(&dst_path, e))?;
        }
    }
    Ok(())
}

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
    #[must_use]
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Remove,
            2 => Self::Replace,
            _ => Self::Fail,
        }
    }

    #[must_use]
    pub fn to_index(self) -> i32 {
        match self {
            Self::Fail => 0,
            Self::Remove => 1,
            Self::Replace => 2,
        }
    }
}

/// Persistent application settings & window geometry.
#[expect(
    clippy::struct_excessive_bools,
    reason = "flat JSON-serialized user preference schema mapped directly to Settings UI checkboxes"
)]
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
    pub last_folder_recursive: bool,
    pub last_folder_extensions: String,
    pub last_folder_import_mode: i32,

    // --- Undo & Performance ---
    pub undo_max_batches: usize,
    pub undo_retention_days: u64,
    pub live_disk_check: bool,

    // --- Auto-Update ---
    pub auto_check_updates: bool,
    pub skipped_update_version: String,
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
            last_folder_recursive: true,
            last_folder_extensions: String::new(),
            last_folder_import_mode: 0,
            undo_max_batches: 50,
            undo_retention_days: 30,
            live_disk_check: true,
            auto_check_updates: true,
            skipped_update_version: String::new(),
        }
    }
}

impl AppConfig {
    /// Returns the default standard config file path (`%LOCALAPPDATA%\BaRenamer\config.json` on Windows).
    #[must_use]
    pub fn default_path() -> PathBuf {
        StorageLayout::standard_data_dir_default().join(CONFIG_FILE_NAME)
    }

    /// Loads config from `path`, gracefully falling back to defaults if missing, oversized, or corrupt.
    #[must_use]
    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = read_utf8_bounded(path, MAX_CONFIG_FILE_BYTES) else {
            return Self::default();
        };
        let mut cfg: Self = serde_json::from_str(&raw).unwrap_or_default();
        cfg.sanitize_bounds();
        cfg
    }

    /// Clamps persisted numeric settings to safe ergonomic bounds after deserialization.
    pub fn sanitize_bounds(&mut self) {
        self.window_width = if self.window_width.is_finite() {
            self.window_width.clamp(960.0, 3840.0)
        } else {
            1280.0
        };
        self.window_height = if self.window_height.is_finite() {
            self.window_height.clamp(600.0, 2160.0)
        } else {
            780.0
        };
        self.left_panel_width = if self.left_panel_width.is_finite() {
            self.left_panel_width.clamp(260.0, 580.0)
        } else {
            330.0
        };
        self.debounce_ms = self.debounce_ms.clamp(20, 400);
        self.conflict_start = self.conflict_start.clamp(1, 99);
        self.conflict_pad = self.conflict_pad.clamp(1, 4);
        self.last_folder_import_mode = self.last_folder_import_mode.clamp(0, 2);
        self.undo_max_batches = self.undo_max_batches.clamp(5, 500);
        self.undo_retention_days = self.undo_retention_days.clamp(1, 365);
    }

    #[must_use]
    pub fn load_default() -> Self {
        Self::load_from(&Self::default_path())
    }

    /// Persists config to `path` atomically only when the serialized content actually changed.
    ///
    /// # Errors
    /// Returns `CoreError` if directory creation, JSON serialization, or writing fails.
    pub fn save_to(&self, path: &Path) -> Result<(), CoreError> {
        let json = serde_json::to_string_pretty(self)?;
        let _wrote = write_bytes_atomic_if_changed(path, json.as_bytes())?;
        Ok(())
    }

    /// # Errors
    /// Returns `CoreError` if saving to the default config location fails.
    pub fn save_default(&self) -> Result<(), CoreError> {
        self.save_to(&Self::default_path())
    }

    /// Clamps window dimensions and panel width to safe ergonomic bounds.
    #[must_use]
    pub fn sanitized_dimensions(&self) -> (f32, f32, f32) {
        let w = self.window_width.clamp(960.0, 3840.0);
        let h = self.window_height.clamp(600.0, 2160.0);
        let left = self.left_panel_width.clamp(260.0, 580.0);
        (w, h, left)
    }

    /// Maps `conflict_sep` to UI segmented index: `0="_"`, `1="-"`, `2=" "`, `3="()"`.
    #[must_use]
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

/// Reads a UTF-8 file with a strict byte ceiling (guards against OOM on oversized/malformed files).
pub(crate) fn read_utf8_bounded(path: &Path, max_bytes: u64) -> io::Result<String> {
    let file = File::open(path)?;
    if let Ok(meta) = file.metadata()
        && meta.len() > max_bytes
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("檔案大小超過安全上限 ({max_bytes} 位元組)"),
        ));
    }
    let cap = usize::try_from(max_bytes.min(64 * 1024)).unwrap_or(64 * 1024);
    let mut buf = Vec::with_capacity(cap);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut buf)?;
    if u64::try_from(buf.len()).unwrap_or(u64::MAX) > max_bytes {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("檔案大小超過安全上限 ({max_bytes} 位元組)"),
        ));
    }
    String::from_utf8(buf).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Writes `content` to `path` via a same-directory temporary file and atomic rename,
/// skipping disk I/O completely when `path` already holds identical bytes.
pub(crate) fn write_bytes_atomic_if_changed(
    path: &Path,
    content: &[u8],
) -> Result<bool, CoreError> {
    if is_existing_file_identical(path, content) {
        return Ok(false);
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir).map_err(|e| CoreError::io(dir, e))?;
    }
    let tmp_path = create_and_write_temp_file(path, parent, content)?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        drop(fs::remove_file(&tmp_path));
        return Err(CoreError::io(path, err));
    }
    Ok(true)
}

fn is_existing_file_identical(path: &Path, content: &[u8]) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let expected_len = u64::try_from(content.len()).unwrap_or(u64::MAX);
    if !meta.is_file() || meta.len() != expected_len {
        return false;
    }
    fs::read(path).is_ok_and(|existing| existing.as_slice() == content)
}

fn create_and_write_temp_file(
    target: &Path,
    parent: Option<&Path>,
    content: &[u8],
) -> Result<PathBuf, CoreError> {
    let dir = parent.unwrap_or_else(|| Path::new("."));
    let stem = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("barenamer");
    let pid = std::process::id();

    for _ in 0..128 {
        let seq = ATOMIC_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_path = dir.join(format!(".{stem}.{pid}.{seq}.tmp"));
        let mut file = match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
        {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(CoreError::io(&tmp_path, e)),
        };
        if let Err(err) = file.write_all(content).and_then(|()| file.flush()) {
            drop(file);
            drop(fs::remove_file(&tmp_path));
            return Err(CoreError::io(&tmp_path, err));
        }
        return Ok(tmp_path);
    }
    Err(CoreError::io(
        target,
        io::Error::new(io::ErrorKind::AlreadyExists, "無法建立原子寫入暫存檔"),
    ))
}
