//! Structured error types for the core engine.

use std::path::PathBuf;
use thiserror::Error;

/// Core engine errors.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("I/O 錯誤 ({path}): {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON 解析或序列化失敗: {0}")]
    Json(#[from] serde_json::Error),

    #[error("無效的正規表達式（方法 #{method_index}）: {message}")]
    InvalidRegex {
        method_index: usize,
        message: String,
    },

    #[error("不支援的預設檔案版本: {0}")]
    UnsupportedPresetVersion(u32),

    #[error("批次包含未解決的衝突或無效檔名（共 {count} 項）")]
    UnresolvedConflicts { count: usize },

    #[error("目標資料夾無效或不存在: {0}")]
    InvalidTargetDir(PathBuf),

    #[error("撤銷批次不存在或已損毀: {0}")]
    InvalidUndoBatch(String),

    #[error("系統登錄檔操作失敗: {0}")]
    Registry(String),
}

impl CoreError {
    #[must_use]
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
