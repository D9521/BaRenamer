//! JSON preset serialization & deserialization for method pipelines.

use crate::core::error::CoreError;
use crate::core::pipeline::MethodNode;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

pub const PRESET_SCHEMA_VERSION: u32 = 1;

/// Serializable method pipeline preset file (`.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresetFile {
    pub version: u32,
    pub name: String,
    pub methods: Vec<MethodNode>,
}

impl PresetFile {
    pub fn new(name: impl Into<String>, methods: Vec<MethodNode>) -> Self {
        Self {
            version: PRESET_SCHEMA_VERSION,
            name: name.into(),
            methods,
        }
    }
}

/// Saves a preset pipeline as pretty-printed JSON.
pub fn save_preset(path: &Path, preset: &PresetFile) -> Result<(), CoreError> {
    let json = serde_json::to_string_pretty(preset)?;
    fs::write(path, json).map_err(|e| CoreError::io(path, e))
}

/// Loads and validates a preset pipeline from JSON.
pub fn load_preset(path: &Path) -> Result<PresetFile, CoreError> {
    let raw = fs::read_to_string(path).map_err(|e| CoreError::io(path, e))?;
    let preset: PresetFile = serde_json::from_str(&raw)?;
    if preset.version == 0 || preset.version > PRESET_SCHEMA_VERSION {
        return Err(CoreError::UnsupportedPresetVersion(preset.version));
    }
    Ok(preset)
}
