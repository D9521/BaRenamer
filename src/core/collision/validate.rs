//! Filename validation, illegal-character sanitization, Windows reserved-name checks,
//! conflict suffix formatting, and case-insensitive key normalization.

use super::CollisionOptions;
use crate::core::config::IllegalCharPolicy;
use crate::core::model::ErrorCode;
use crate::core::util::to_lowercase_fast;
use std::path::Path;

const WINDOWS_RESERVED_NAMES: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Sanitizes illegal Windows filename characters according to `policy`.
/// Returns `Some(cleaned)` if modified, or `None` if untouched.
#[must_use]
pub fn sanitize_illegal_chars(
    name: &str,
    policy: IllegalCharPolicy,
    replacement: &str,
) -> Option<String> {
    if policy == IllegalCharPolicy::Fail || !name.chars().any(is_illegal_filename_char) {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if !is_illegal_filename_char(ch) {
            out.push(ch);
            continue;
        }
        if policy == IllegalCharPolicy::Replace {
            out.extend(
                replacement
                    .chars()
                    .filter(|&r| !is_illegal_filename_char(r)),
            );
        }
    }
    Some(out.trim_end_matches(['.', ' ']).to_string())
}

#[inline]
pub(crate) fn is_illegal_filename_char(ch: char) -> bool {
    matches!(
        ch,
        '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1F'
    )
}

#[inline]
pub(crate) fn is_windows_reserved_name(name: &str) -> bool {
    // Windows treats reserved names with trailing spaces before an extension (e.g. `"CON .txt"`) as reserved too.
    let base = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    WINDOWS_RESERVED_NAMES
        .iter()
        .any(|reserved| base.eq_ignore_ascii_case(reserved))
}

/// Formats a numbered collision-resolution candidate using `CollisionOptions`.
#[must_use]
pub fn format_conflict_name(
    stem: &str,
    ext: &str,
    counter: usize,
    opts: &CollisionOptions,
) -> String {
    let pad = opts.conflict_pad.max(1);
    let num = if pad > 1 {
        format!("{counter:0pad$}")
    } else {
        counter.to_string()
    };
    let numbered_stem = if opts.conflict_sep == "()" {
        format!("{stem} ({num})")
    } else {
        format!("{stem}{}{num}", opts.conflict_sep)
    };
    if ext.is_empty() {
        numbered_stem
    } else {
        format!("{numbered_stem}.{ext}")
    }
}

/// Validates a filename against Windows & cross-platform filesystem rules.
#[must_use]
pub fn validate_filename(name: &str) -> ErrorCode {
    if name.is_empty() || name.trim().is_empty() {
        return ErrorCode::EmptyName;
    }
    if name.len() > 255 {
        return ErrorCode::NameTooLong;
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return ErrorCode::TrailingDotOrSpace;
    }
    if name.chars().any(is_illegal_filename_char) {
        return ErrorCode::IllegalChar;
    }
    if is_windows_reserved_name(name) {
        return ErrorCode::ReservedWindowsName;
    }
    ErrorCode::None
}

/// Normalizes a path for case-insensitive comparison on Windows (and exact on Unix).
#[inline]
#[must_use]
pub fn normalize_dir_key(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim_end_matches(['\\', '/']);
    #[cfg(windows)]
    {
        to_lowercase_fast(trimmed)
    }
    #[cfg(not(windows))]
    {
        trimmed.to_string()
    }
}

/// Normalizes a filename for collision keying (case-insensitive to be safe on Windows/macOS).
#[inline]
#[must_use]
pub fn normalize_name_key(name: &str) -> String {
    to_lowercase_fast(name)
}
