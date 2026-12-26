//! JSON preset serialization, deserialization, and built-in named preset library.

use crate::core::collision::{is_illegal_filename_char, is_windows_reserved_name};
use crate::core::config::{read_utf8_bounded, write_bytes_atomic_if_changed};
use crate::core::error::CoreError;
use crate::core::pipeline::MethodNode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Component, Path, PathBuf};

pub const PRESET_SCHEMA_VERSION: u32 = 1;
const MAX_PRESET_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Serializable method pipeline preset file (`.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetFile {
    pub version: u32,
    pub name: String,
    pub methods: Vec<MethodNode>,
}

impl PresetFile {
    #[must_use]
    pub fn new(name: impl Into<String>, methods: Vec<MethodNode>) -> Self {
        Self {
            version: PRESET_SCHEMA_VERSION,
            name: name.into(),
            methods,
        }
    }
}

/// Summary metadata for a preset stored in the built-in presets folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedPresetInfo {
    pub name: String,
    pub method_count: usize,
    pub summary: String,
    pub path: PathBuf,
}

/// Saves a preset pipeline as pretty-printed JSON.
///
/// # Errors
/// Returns `CoreError::Io` or `CoreError::Json` if directory creation, serialization, or writing fails.
pub fn save_preset(path: &Path, preset: &PresetFile) -> Result<(), CoreError> {
    let json = serde_json::to_string_pretty(preset)?;
    let _wrote = write_bytes_atomic_if_changed(path, json.as_bytes())?;
    Ok(())
}

/// Loads and validates a preset pipeline from JSON.
///
/// # Errors
/// Returns `CoreError` if reading, JSON deserialization, or schema version validation fails.
pub fn load_preset(path: &Path) -> Result<PresetFile, CoreError> {
    let raw = read_utf8_bounded(path, MAX_PRESET_FILE_BYTES).map_err(|e| CoreError::io(path, e))?;
    let preset: PresetFile = serde_json::from_str(&raw)?;
    if preset.version == 0 || preset.version > PRESET_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedPresetVersion(preset.version));
    }
    Ok(preset)
}

/// Sanitizes a preset name into a safe filename stem (preventing path traversal,
/// illegal characters, and Windows reserved device names).
#[must_use]
pub fn preset_filename_for(name: &str) -> String {
    let trimmed = name.trim();
    let mut safe = String::with_capacity(trimmed.len() + 6);
    for ch in trimmed.chars() {
        if is_illegal_filename_char(ch) {
            safe.push('_');
        } else {
            safe.push(ch);
        }
    }
    let cleaned = safe.trim_matches(['.', ' ']);
    if cleaned.is_empty() {
        return "preset.json".to_string();
    }
    if is_windows_reserved_name(cleaned) {
        return format!("_{cleaned}.json");
    }
    format!("{cleaned}.json")
}

/// Saves a named preset into `presets_dir`, returning its full file path.
///
/// # Errors
/// Returns `CoreError` if the preset cannot be serialized or written to disk.
pub fn save_named_preset(
    presets_dir: &Path,
    name: &str,
    methods: Vec<MethodNode>,
) -> Result<PathBuf, CoreError> {
    let display_name = if name.trim().is_empty() {
        "未命名預設".to_string()
    } else {
        name.trim().to_string()
    };
    let path = presets_dir.join(preset_filename_for(&display_name));
    let preset = PresetFile::new(display_name, methods);
    save_preset(&path, &preset)?;
    Ok(path)
}

/// Lists all valid `.json` presets in `presets_dir`, sorted alphabetically by name.
#[must_use]
pub fn list_saved_presets(presets_dir: &Path) -> Vec<SavedPresetInfo> {
    if !presets_dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(presets_dir) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(preset) = load_preset(&path) else {
            continue;
        };
        let summary = preset
            .methods
            .iter()
            .take(3)
            .map(|m| m.method.summary_zh_tw())
            .collect::<Vec<_>>()
            .join(" → ");
        items.push(SavedPresetInfo {
            name: preset.name,
            method_count: preset.methods.len(),
            summary,
            path,
        });
    }
    items.sort_by_key(|a| a.name.to_lowercase());
    items
}

/// Deletes a saved preset file inside `presets_dir` (guarded against escaping `presets_dir`).
///
/// # Errors
/// Returns `CoreError::Io` if `path` is outside `presets_dir` or filesystem deletion fails.
pub fn delete_saved_preset(presets_dir: &Path, path: &Path) -> Result<(), CoreError> {
    let is_direct_child = path
        .file_name()
        .filter(|name| {
            let mut comps = Path::new(name).components();
            matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
        })
        .is_some_and(|name| presets_dir.join(name) == path);

    if !is_direct_child {
        return Err(CoreError::io(
            path,
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "無效的預設檔路徑"),
        ));
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(CoreError::io(path, e)),
    }
}
