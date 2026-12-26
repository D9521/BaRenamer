//! Bidirectional enum <-> integer codecs, timestamp offset formatting, and `find => replace` pair serialization.

use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    CaseMode, ConditionTarget, RenumberMode, ReplaceOccurrence, ReplacePair, TimestampMode,
    TimestampTarget, TrimMode,
};

pub(super) fn match_mode_int(is_regex: bool, is_wildcard: bool) -> i32 {
    if is_regex { 2 } else { i32::from(is_wildcard) }
}

pub(super) fn apply_to_int(scope: ApplyTo) -> i32 {
    match scope {
        ApplyTo::Name => 0,
        ApplyTo::Extension => 1,
        ApplyTo::NameAndExtension => 2,
    }
}

pub(super) fn int_to_apply_to(val: i32) -> ApplyTo {
    match val {
        1 => ApplyTo::Extension,
        2 => ApplyTo::NameAndExtension,
        _ => ApplyTo::Name,
    }
}

pub(super) fn occurrence_int(occurrence: ReplaceOccurrence) -> i32 {
    match occurrence {
        ReplaceOccurrence::All => 0,
        ReplaceOccurrence::First => 1,
        ReplaceOccurrence::Last => 2,
    }
}

pub(super) fn int_to_occurrence(val: i32) -> ReplaceOccurrence {
    match val {
        1 => ReplaceOccurrence::First,
        2 => ReplaceOccurrence::Last,
        _ => ReplaceOccurrence::All,
    }
}

pub(super) fn case_mode_int(mode: CaseMode) -> i32 {
    match mode {
        CaseMode::Lower => 0,
        CaseMode::Upper => 1,
        CaseMode::Title => 2,
        CaseMode::Sentence => 3,
        CaseMode::Invert => 4,
    }
}

pub(super) fn int_to_case_mode(val: i32) -> CaseMode {
    match val {
        1 => CaseMode::Upper,
        2 => CaseMode::Title,
        3 => CaseMode::Sentence,
        4 => CaseMode::Invert,
        _ => CaseMode::Lower,
    }
}

pub(super) fn trim_mode_int(mode: TrimMode) -> i32 {
    match mode {
        TrimMode::Start => 0,
        TrimMode::End => 1,
        TrimMode::Both => 2,
    }
}

pub(super) fn int_to_trim_mode(val: i32) -> TrimMode {
    match val {
        0 => TrimMode::Start,
        1 => TrimMode::End,
        _ => TrimMode::Both,
    }
}

pub(super) fn int_to_renumber_mode(val: i32) -> RenumberMode {
    if val == 1 {
        RenumberMode::Relative { offset: 1 }
    } else {
        RenumberMode::Sequential {
            start: 1,
            step: 1,
            reset_per_dir: false,
        }
    }
}

pub(super) fn int_to_timestamp_target(val: i32) -> TimestampTarget {
    match val {
        1 => TimestampTarget::Created,
        2 => TimestampTarget::Both,
        _ => TimestampTarget::Modified,
    }
}

pub(super) fn int_to_timestamp_mode(val: i32) -> TimestampMode {
    match val {
        0 => TimestampMode::Offset { delta_secs: 3_600 },
        1 => TimestampMode::Absolute {
            datetime: "2025-01-01 12:00:00".to_string(),
        },
        3 => TimestampMode::FromFilename,
        _ => TimestampMode::FromExif,
    }
}

pub(super) fn cond_target_int(target: ConditionTarget) -> i32 {
    match target {
        ConditionTarget::Always => 0,
        ConditionTarget::NameContains => 1,
        ConditionTarget::NameNotContains => 2,
        ConditionTarget::NameRegex => 3,
        ConditionTarget::ExtEquals => 4,
        ConditionTarget::FilesOnly => 5,
        ConditionTarget::DirsOnly => 6,
    }
}

pub(super) fn int_to_cond_target(val: i32) -> ConditionTarget {
    match val {
        1 => ConditionTarget::NameContains,
        2 => ConditionTarget::NameNotContains,
        3 => ConditionTarget::NameRegex,
        4 => ConditionTarget::ExtEquals,
        5 => ConditionTarget::FilesOnly,
        6 => ConditionTarget::DirsOnly,
        _ => ConditionTarget::Always,
    }
}

pub(super) fn format_offset_secs(secs: i64) -> String {
    if secs == 0 {
        return "+0h".to_string();
    }
    let sign = if secs < 0 { "-" } else { "+" };
    let abs = secs.unsigned_abs();
    if abs.is_multiple_of(86_400) {
        format!("{sign}{}d", abs / 86_400)
    } else if abs.is_multiple_of(3_600) {
        format!("{sign}{}h", abs / 3_600)
    } else if abs.is_multiple_of(60) {
        format!("{sign}{}m", abs / 60)
    } else {
        format!("{sign}{abs}s")
    }
}

/// Serializes `ListReplace` pairs as clean multi-line `find => replace`.
pub(super) fn format_replace_pairs(pairs: &[ReplacePair]) -> String {
    pairs
        .iter()
        .filter(|p| !p.find.is_empty() || !p.replace_with.is_empty())
        .map(|p| format!("{} => {}", p.find, p.replace_with))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses multi-line `find => replace` pairs (also falls back to `;`-separated single line).
pub(super) fn parse_replace_pairs(raw: &str) -> Vec<ReplacePair> {
    let chunks: Vec<&str> = if raw.contains('\n') {
        raw.lines().collect()
    } else if raw.contains(';') {
        raw.split(';').collect()
    } else {
        vec![raw]
    };

    chunks
        .into_iter()
        .filter_map(|line| {
            let trimmed = line.trim();
            let (find, repl) = (!trimmed.is_empty()).then(|| trimmed.split_once("=>"))??;
            Some(ReplacePair {
                find: find.trim().to_string(),
                replace_with: repl.trim().to_string(),
            })
        })
        .collect()
}
