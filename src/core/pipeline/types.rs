//! Public renaming method AST types and user-facing summaries.

use crate::core::model::ApplyTo;
use serde::{Deserialize, Serialize};

/// Replacement occurrence target for `Replace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ReplaceOccurrence {
    #[default]
    All,
    First,
    Last,
}

/// Case transformation mode for `NewCase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaseMode {
    #[default]
    Lower,
    Upper,
    Title,
    Sentence,
    Invert,
}

/// Trim side selection for `Trim`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TrimMode {
    Start,
    End,
    #[default]
    Both,
}

/// Renumber calculation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenumberMode {
    Relative {
        offset: i64,
    },
    Sequential {
        start: i64,
        step: i64,
        reset_per_dir: bool,
    },
}

impl Default for RenumberMode {
    fn default() -> Self {
        Self::Sequential {
            start: 1,
            step: 1,
            reset_per_dir: false,
        }
    }
}

/// Condition determining whether a `MethodNode` applies to a given file entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ConditionTarget {
    #[default]
    Always,
    NameContains,
    NameNotContains,
    NameRegex,
    ExtEquals,
    FilesOnly,
    DirsOnly,
}

/// Per-method execution guard (Advanced Renamer 4 style).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct MethodCondition {
    #[serde(default)]
    pub target: ConditionTarget,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub case_sensitive: bool,
}

impl MethodCondition {
    #[inline]
    #[must_use]
    pub fn is_always(&self) -> bool {
        self.target == ConditionTarget::Always
    }
}

/// Toggle options for `RenameMethod::Clean` (Unicode/text normalization).
#[expect(
    clippy::struct_excessive_bools,
    reason = "Clean normalization flags map directly to MethodCard checkboxes"
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CleanOptions {
    pub fullwidth_to_halfwidth: bool,
    pub strip_accents: bool,
    pub remove_control_chars: bool,
    pub collapse_spaces: bool,
    pub remove_empty_brackets: bool,
}

impl Default for CleanOptions {
    fn default() -> Self {
        Self {
            fullwidth_to_halfwidth: true,
            strip_accents: true,
            remove_control_chars: true,
            collapse_spaces: true,
            remove_empty_brackets: false,
        }
    }
}

/// Which filesystem timestamp(s) `RenameMethod::Timestamp` updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TimestampTarget {
    #[default]
    Modified,
    Created,
    Both,
}

/// How `RenameMethod::Timestamp` computes the target date/time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimestampMode {
    /// Fixed local date/time (`YYYY-MM-DD HH:MM:SS` or `YYYY-MM-DD`).
    Absolute { datetime: String },
    /// Relative shift in seconds (positive or negative).
    Offset { delta_secs: i64 },
    /// Copy from EXIF shooting datetime (`DateTimeOriginal` / `DateTimeDigitized`).
    FromExif,
    /// Extract date/time automatically from the filename (`YYYYMMDD_HHMMSS`, `YYYY-MM-DD`, etc.).
    FromFilename,
}

impl Default for TimestampMode {
    fn default() -> Self {
        Self::Offset { delta_secs: 0 }
    }
}

/// One find-and-replace pair for `ListReplace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReplacePair {
    pub find: String,
    pub replace_with: String,
}

/// The renaming methods modeled on Advanced Renamer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RenameMethod {
    NewName {
        pattern: String,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Replace {
        find: String,
        replace_with: String,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        is_wildcard: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        occurrence: ReplaceOccurrence,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Remove {
        /// 1-based character index (`1` = first character).
        start: usize,
        count: usize,
        #[serde(default)]
        backwards: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    RemovePattern {
        pattern: String,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        is_wildcard: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Add {
        text: String,
        /// 0-based insertion index (`0` = start, or end when `backwards = true`).
        position: usize,
        #[serde(default)]
        backwards: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    NewCase {
        mode: CaseMode,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Trim {
        mode: TrimMode,
        /// Empty means trim Unicode whitespace; otherwise trims any character in this set.
        #[serde(default)]
        chars: String,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Renumber {
        /// 1-based number occurrence index; `-1` = last number; `0` = all numbers.
        number_index: i32,
        mode: RenumberMode,
        #[serde(default)]
        zero_pad: usize,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Move {
        /// 1-based character start of slice to move.
        start: usize,
        count: usize,
        /// 0-based character insertion destination in the remaining string.
        dest: usize,
        #[serde(default)]
        backwards_src: bool,
        #[serde(default)]
        backwards_dest: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    ListReplace {
        pairs: Vec<ReplacePair>,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    /// Assigns custom names line-by-line (blank lines keep original name).
    NameList {
        lines: Vec<String>,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    /// Normalizes fullwidth characters, Latin accents, control characters, and repeated whitespace.
    Clean {
        #[serde(default)]
        options: CleanOptions,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    /// Modifies filesystem modified/created timestamps (absolute, relative offset, EXIF, or filename).
    Timestamp {
        #[serde(default)]
        target: TimestampTarget,
        #[serde(default)]
        mode: TimestampMode,
    },
}

impl RenameMethod {
    /// Compact 1-line summary shown when a method card is collapsed.
    #[must_use]
    pub fn summary_zh_tw(&self) -> String {
        match self {
            Self::NewName { pattern, .. } => format!("模板: {pattern}"),
            Self::Replace {
                find, replace_with, ..
            } => format!("\"{find}\" → \"{replace_with}\""),
            Self::Remove {
                start,
                count,
                backwards,
                ..
            } => {
                let prefix = if *backwards { "倒數第" } else { "第" };
                format!("{prefix} {start} 起刪 {count} 字")
            }
            Self::RemovePattern { pattern, .. } => format!("移除: \"{pattern}\""),
            Self::Add {
                text,
                position,
                backwards,
                ..
            } => match (*position, *backwards) {
                (0, false) => format!("開頭加入 \"{text}\""),
                (0, true) => format!("結尾加入 \"{text}\""),
                (pos, true) => format!("尾端-{pos} 插入 \"{text}\""),
                (pos, false) => format!("位置 {pos} 插入 \"{text}\""),
            },
            Self::NewCase { mode, .. } => match mode {
                CaseMode::Lower => "全小寫".into(),
                CaseMode::Upper => "全大寫".into(),
                CaseMode::Title => "單詞首字大寫".into(),
                CaseMode::Sentence => "句首大寫".into(),
                CaseMode::Invert => "反轉大小寫".into(),
            },
            Self::Trim { mode, chars, .. } => summarize_trim(*mode, chars),
            Self::Renumber { mode, zero_pad, .. } => match mode {
                RenumberMode::Sequential { start, step, .. } => {
                    format!("序列 {start} ({step:+}, 補零 {zero_pad})")
                }
                RenumberMode::Relative { offset } => format!("偏移 {offset:+} (補零 {zero_pad})"),
            },
            Self::Move {
                start, count, dest, ..
            } => format!("第 {start} 取 {count} 字 → 位置 {dest}"),
            Self::ListReplace { pairs, .. } => format!("共 {} 組對照規則", pairs.len()),
            Self::NameList { lines, .. } => {
                let non_empty = lines.iter().filter(|l| !l.trim().is_empty()).count();
                format!("自訂清單：共 {non_empty} 列有效名稱")
            }
            Self::Clean { options, .. } => summarize_clean_options(*options),
            Self::Timestamp { target, mode } => summarize_timestamp(*target, mode),
        }
    }
}

fn summarize_trim(mode: TrimMode, chars: &str) -> String {
    let side = match mode {
        TrimMode::Start => "開頭",
        TrimMode::End => "結尾",
        TrimMode::Both => "兩端",
    };
    if chars.is_empty() {
        format!("修剪{side}空白")
    } else {
        format!("修剪{side} \"{chars}\"")
    }
}

fn summarize_clean_options(opts: CleanOptions) -> String {
    let mut parts = Vec::new();
    if opts.fullwidth_to_halfwidth {
        parts.push("全形→半形");
    }
    if opts.strip_accents {
        parts.push("去重音");
    }
    if opts.remove_control_chars {
        parts.push("清控制字元");
    }
    if opts.collapse_spaces {
        parts.push("壓縮空白");
    }
    if opts.remove_empty_brackets {
        parts.push("清空括號");
    }
    if parts.is_empty() {
        "未勾選清理項目".into()
    } else {
        parts.join(" · ")
    }
}

fn summarize_timestamp(target: TimestampTarget, mode: &TimestampMode) -> String {
    let target_label = match target {
        TimestampTarget::Modified => "修改時間",
        TimestampTarget::Created => "建立時間",
        TimestampTarget::Both => "建立+修改",
    };
    match mode {
        TimestampMode::Absolute { datetime } => format!("{target_label} → {datetime}"),
        TimestampMode::Offset { delta_secs } => {
            format!("{target_label} 偏移 {:+} 秒", *delta_secs)
        }
        TimestampMode::FromExif => format!("{target_label} ← EXIF 拍攝時間"),
        TimestampMode::FromFilename => format!("{target_label} ← 檔名日期"),
    }
}

/// Wrapper for one method card in the stackable pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodNode {
    pub id: u32,
    pub enabled: bool,
    #[serde(default)]
    pub collapsed: bool,
    #[serde(default)]
    pub condition: MethodCondition,
    pub method: RenameMethod,
}

impl MethodNode {
    #[must_use]
    pub fn new(id: u32, method: RenameMethod) -> Self {
        Self {
            id,
            enabled: true,
            collapsed: false,
            condition: MethodCondition::default(),
            method,
        }
    }
}
