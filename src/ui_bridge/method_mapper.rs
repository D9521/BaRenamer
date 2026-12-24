//! Bidirectional mapping between `core::pipeline::MethodNode` and Slint `MethodCardData`.

use crate::MethodCardData;
pub use crate::ui_bridge::catalogs::{
    build_quick_starter, build_regex_recipes, build_tag_catalog_for_category,
};
use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    CaseMode, CleanOptions, ConditionTarget, MethodNode, RenameMethod, RenumberMode,
    ReplaceOccurrence, ReplacePair, TimestampMode, TimestampTarget, TrimMode, parse_offset_secs,
};
use slint::SharedString;

/// Creates a sensible default `MethodNode` for one of the renaming method kinds (`0..=12`).
pub fn default_method_node(id: u32, kind: i32) -> MethodNode {
    let method = match kind {
        0 => RenameMethod::NewName {
            pattern: "<Name>_<Inc Nr:1:1:3>".to_string(),
            apply_to: ApplyTo::Name,
        },
        1 => RenameMethod::Replace {
            find: String::new(),
            replace_with: String::new(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Name,
        },
        2 => RenameMethod::Remove {
            start: 1,
            count: 1,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
        3 => RenameMethod::RemovePattern {
            pattern: String::new(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: false,
            apply_to: ApplyTo::Name,
        },
        4 => RenameMethod::Add {
            text: String::new(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
        5..=12 => default_secondary_method(kind),
        _ => RenameMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    };
    MethodNode::new(id, method)
}

fn default_secondary_method(kind: i32) -> RenameMethod {
    match kind {
        5 => RenameMethod::NewCase {
            mode: CaseMode::Lower,
            apply_to: ApplyTo::Name,
        },
        6 => RenameMethod::Trim {
            mode: TrimMode::Both,
            chars: String::new(),
            apply_to: ApplyTo::Name,
        },
        7 => RenameMethod::Renumber {
            number_index: 1,
            mode: RenumberMode::Sequential {
                start: 1,
                step: 1,
                reset_per_dir: false,
            },
            zero_pad: 3,
            apply_to: ApplyTo::Name,
        },
        8 => RenameMethod::Move {
            start: 1,
            count: 3,
            dest: 0,
            backwards_src: false,
            backwards_dest: true,
            apply_to: ApplyTo::Name,
        },
        9 => RenameMethod::ListReplace {
            pairs: Vec::new(),
            case_sensitive: false,
            is_regex: false,
            apply_to: ApplyTo::Name,
        },
        11 => RenameMethod::Clean {
            options: CleanOptions::default(),
            apply_to: ApplyTo::Name,
        },
        12 => RenameMethod::Timestamp {
            target: TimestampTarget::Modified,
            mode: TimestampMode::FromExif,
        },
        _ => RenameMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    }
}

/// Projects a `MethodNode` into Slint's `MethodCardData` struct.
pub fn to_card_data(node: &MethodNode) -> MethodCardData {
    let mut card = MethodCardData {
        id: i32::try_from(node.id).unwrap_or(i32::MAX),
        kind: 0,
        title: SharedString::default(),
        summary: SharedString::from(node.method.summary_zh_tw()),
        enabled: node.enabled,
        collapsed: node.collapsed,
        apply_to: 0,
        text_a: SharedString::default(),
        text_b: SharedString::default(),
        num_a: SharedString::default(),
        num_b: SharedString::default(),
        num_c: SharedString::default(),
        num_d: SharedString::default(),
        flag_a: false,
        flag_b: false,
        flag_c: false,
        flag_d: false,
        flag_e: false,
        mode_idx: 0,
        match_mode: 0,
        cond_target: cond_target_int(node.condition.target),
        cond_value: SharedString::from(node.condition.value.as_str()),
        cond_case: node.condition.case_sensitive,
    };

    populate_card_fields(&mut card, &node.method);
    card
}

fn populate_card_fields(card: &mut MethodCardData, method: &RenameMethod) {
    match method {
        RenameMethod::NewName { pattern, apply_to } => {
            set_header(card, 0, "新建名稱", *apply_to);
            card.text_a = SharedString::from(pattern.as_str());
        }
        RenameMethod::Replace {
            find,
            replace_with,
            is_regex,
            is_wildcard,
            case_sensitive,
            occurrence,
            apply_to,
        } => {
            set_header(card, 1, "替換", *apply_to);
            card.text_a = SharedString::from(find.as_str());
            card.text_b = SharedString::from(replace_with.as_str());
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
            card.match_mode = match_mode_int(*is_regex, *is_wildcard);
            card.mode_idx = occurrence_int(*occurrence);
        }
        RenameMethod::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => {
            set_header(card, 2, "移除", *apply_to);
            card.num_a = SharedString::from(start.to_string());
            card.num_b = SharedString::from(count.to_string());
            card.flag_a = *backwards;
        }
        RenameMethod::RemovePattern {
            pattern,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => {
            set_header(card, 3, "移除模式", *apply_to);
            card.text_a = SharedString::from(pattern.as_str());
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
            card.match_mode = match_mode_int(*is_regex, *is_wildcard);
        }
        other => populate_secondary_card_fields(card, other),
    }
}

fn populate_secondary_card_fields(card: &mut MethodCardData, method: &RenameMethod) {
    match method {
        RenameMethod::Add {
            text,
            position,
            backwards,
            apply_to,
        } => {
            set_header(card, 4, "新增", *apply_to);
            card.text_a = SharedString::from(text.as_str());
            card.num_a = SharedString::from(position.to_string());
            card.flag_a = *backwards;
            card.mode_idx = match (*position, *backwards) {
                (0, false) => 0,
                (0, true) => 1,
                _ => 2,
            };
        }
        RenameMethod::NewCase { mode, apply_to } => {
            set_header(card, 5, "大小寫轉換", *apply_to);
            card.mode_idx = case_mode_int(*mode);
        }
        RenameMethod::Trim {
            mode,
            chars,
            apply_to,
        } => {
            set_header(card, 6, "修剪", *apply_to);
            card.text_a = SharedString::from(chars.as_str());
            card.mode_idx = trim_mode_int(*mode);
        }
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => {
            populate_renumber_card(card, *number_index, *mode, *zero_pad, *apply_to);
        }
        RenameMethod::Move { .. }
        | RenameMethod::ListReplace { .. }
        | RenameMethod::NameList { .. }
        | RenameMethod::Clean { .. }
        | RenameMethod::Timestamp { .. } => populate_advanced_card_fields(card, method),
        _ => {}
    }
}

fn populate_advanced_card_fields(card: &mut MethodCardData, method: &RenameMethod) {
    match method {
        RenameMethod::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => {
            set_header(card, 8, "移動片段", *apply_to);
            card.num_a = SharedString::from(start.to_string());
            card.num_b = SharedString::from(count.to_string());
            card.num_c = SharedString::from(dest.to_string());
            card.flag_a = *backwards_src;
            card.flag_b = *backwards_dest;
        }
        RenameMethod::ListReplace {
            pairs,
            case_sensitive,
            is_regex,
            apply_to,
        } => {
            set_header(card, 9, "批量對照", *apply_to);
            card.text_a = SharedString::from(format_replace_pairs(pairs));
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
        }
        RenameMethod::NameList { lines, apply_to } => {
            set_header(card, 10, "自訂清單", *apply_to);
            card.text_a = SharedString::from(lines.join("\n"));
        }
        RenameMethod::Clean { options, apply_to } => {
            set_header(card, 11, "字元清理", *apply_to);
            card.flag_a = options.fullwidth_to_halfwidth;
            card.flag_b = options.strip_accents;
            card.flag_c = options.remove_control_chars;
            card.flag_d = options.collapse_spaces;
            card.flag_e = options.remove_empty_brackets;
        }
        RenameMethod::Timestamp { target, mode } => {
            populate_timestamp_card(card, *target, mode);
        }
        _ => {}
    }
}

fn populate_timestamp_card(
    card: &mut MethodCardData,
    target: TimestampTarget,
    mode: &TimestampMode,
) {
    set_header(card, 12, "修改時間戳", ApplyTo::Name);
    card.match_mode = match target {
        TimestampTarget::Modified => 0,
        TimestampTarget::Created => 1,
        TimestampTarget::Both => 2,
    };
    match mode {
        TimestampMode::Offset { delta_secs } => {
            card.mode_idx = 0;
            card.text_a = SharedString::from(format_offset_secs(*delta_secs));
        }
        TimestampMode::Absolute { datetime } => {
            card.mode_idx = 1;
            card.text_a = SharedString::from(datetime.as_str());
        }
        TimestampMode::FromExif => {
            card.mode_idx = 2;
        }
        TimestampMode::FromFilename => {
            card.mode_idx = 3;
        }
    }
}

fn format_offset_secs(secs: i64) -> String {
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

fn cond_target_int(target: ConditionTarget) -> i32 {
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

fn int_to_cond_target(val: i32) -> ConditionTarget {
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

fn populate_renumber_card(
    card: &mut MethodCardData,
    number_index: i32,
    mode: RenumberMode,
    zero_pad: usize,
    apply_to: ApplyTo,
) {
    set_header(card, 7, "重新編號", apply_to);
    card.num_a = SharedString::from(number_index.to_string());
    card.num_d = SharedString::from(zero_pad.to_string());
    match mode {
        RenumberMode::Sequential {
            start,
            step,
            reset_per_dir,
        } => {
            card.mode_idx = 0;
            card.num_b = SharedString::from(start.to_string());
            card.num_c = SharedString::from(step.to_string());
            card.flag_a = reset_per_dir;
        }
        RenumberMode::Relative { offset } => {
            card.mode_idx = 1;
            card.num_b = SharedString::from(offset.to_string());
        }
    }
}

fn set_header(card: &mut MethodCardData, kind: i32, title: &str, apply_to: ApplyTo) {
    card.kind = kind;
    card.title = SharedString::from(title);
    card.apply_to = apply_to_int(apply_to);
}

fn match_mode_int(is_regex: bool, is_wildcard: bool) -> i32 {
    if is_regex { 2 } else { i32::from(is_wildcard) }
}

fn occurrence_int(occurrence: ReplaceOccurrence) -> i32 {
    match occurrence {
        ReplaceOccurrence::All => 0,
        ReplaceOccurrence::First => 1,
        ReplaceOccurrence::Last => 2,
    }
}

fn case_mode_int(mode: CaseMode) -> i32 {
    match mode {
        CaseMode::Lower => 0,
        CaseMode::Upper => 1,
        CaseMode::Title => 2,
        CaseMode::Sentence => 3,
        CaseMode::Invert => 4,
    }
}

fn trim_mode_int(mode: TrimMode) -> i32 {
    match mode {
        TrimMode::Start => 0,
        TrimMode::End => 1,
        TrimMode::Both => 2,
    }
}

/// Applies a text field edit to `node`.
pub fn apply_text_edit(node: &mut MethodNode, field: &str, value: &str) {
    if field == "cond_value" {
        value.clone_into(&mut node.condition.value);
        return;
    }
    match &mut node.method {
        RenameMethod::NewName { pattern, .. } if field == "text_a" => value.clone_into(pattern),
        RenameMethod::Replace {
            find, replace_with, ..
        } => match field {
            "text_a" => value.clone_into(find),
            "text_b" => value.clone_into(replace_with),
            _ => {}
        },
        RenameMethod::Remove { start, count, .. } => match field {
            "num_a" => *start = value.trim().parse().unwrap_or(1),
            "num_b" => *count = value.trim().parse().unwrap_or(0),
            _ => {}
        },
        RenameMethod::RemovePattern { pattern, .. } if field == "text_a" => {
            value.clone_into(pattern);
        }
        RenameMethod::Add { text, position, .. } => match field {
            "text_a" => value.clone_into(text),
            // Keep >= 1 when editing custom position so temporarily clearing the input
            // does not snap `mode_idx` back to Prefix/Suffix when toggling checkboxes.
            "num_a" => *position = value.trim().parse::<usize>().unwrap_or(1).max(1),
            _ => {}
        },
        RenameMethod::Trim { chars, .. } if field == "text_a" => value.clone_into(chars),
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            ..
        } => apply_renumber_text_edit(field, value, number_index, mode, zero_pad),
        RenameMethod::Move {
            start, count, dest, ..
        } => match field {
            "num_a" => *start = value.trim().parse().unwrap_or(1),
            "num_b" => *count = value.trim().parse().unwrap_or(0),
            "num_c" => *dest = value.trim().parse().unwrap_or(0),
            _ => {}
        },
        RenameMethod::ListReplace { pairs, .. } if field == "text_a" => {
            *pairs = parse_replace_pairs(value);
        }
        RenameMethod::NameList { lines, .. } if field == "text_a" => {
            *lines = value
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect();
        }
        RenameMethod::Timestamp { mode, .. } if field == "text_a" => match mode {
            TimestampMode::Absolute { datetime } => value.clone_into(datetime),
            TimestampMode::Offset { delta_secs } => *delta_secs = parse_offset_secs(value),
            TimestampMode::FromExif | TimestampMode::FromFilename => {}
        },
        _ => {}
    }
}

fn apply_renumber_text_edit(
    field: &str,
    value: &str,
    number_index: &mut i32,
    mode: &mut RenumberMode,
    zero_pad: &mut usize,
) {
    match field {
        "num_a" => *number_index = value.trim().parse().unwrap_or(1),
        "num_d" => *zero_pad = value.trim().parse().unwrap_or(0),
        "num_b" => match mode {
            RenumberMode::Sequential { start, .. } => *start = value.trim().parse().unwrap_or(1),
            RenumberMode::Relative { offset } => *offset = value.trim().parse().unwrap_or(0),
        },
        "num_c" => {
            if let RenumberMode::Sequential { step, .. } = mode {
                *step = value.trim().parse().unwrap_or(1);
            }
        }
        _ => {}
    }
}

/// Applies a boolean flag edit to `node`.
pub fn apply_flag_edit(node: &mut MethodNode, field: &str, value: bool) {
    if field == "cond_case" {
        node.condition.case_sensitive = value;
        return;
    }
    match &mut node.method {
        RenameMethod::Replace {
            is_regex,
            case_sensitive,
            ..
        }
        | RenameMethod::RemovePattern {
            is_regex,
            case_sensitive,
            ..
        }
        | RenameMethod::ListReplace {
            is_regex,
            case_sensitive,
            ..
        } => match field {
            "flag_a" => *is_regex = value,
            "flag_b" => *case_sensitive = value,
            _ => {}
        },
        RenameMethod::Remove { backwards, .. } | RenameMethod::Add { backwards, .. } => {
            if field == "flag_a" {
                *backwards = value;
            }
        }
        RenameMethod::Renumber {
            mode: RenumberMode::Sequential { reset_per_dir, .. },
            ..
        } => {
            if field == "flag_a" {
                *reset_per_dir = value;
            }
        }
        RenameMethod::Move {
            backwards_src,
            backwards_dest,
            ..
        } => match field {
            "flag_a" => *backwards_src = value,
            "flag_b" => *backwards_dest = value,
            _ => {}
        },
        RenameMethod::Clean { options, .. } => match field {
            "flag_a" => options.fullwidth_to_halfwidth = value,
            "flag_b" => options.strip_accents = value,
            "flag_c" => options.remove_control_chars = value,
            "flag_d" => options.collapse_spaces = value,
            "flag_e" => options.remove_empty_brackets = value,
            _ => {}
        },
        _ => {}
    }
}

/// Applies an integer selector edit (`apply_to`, `match_mode`, `mode_idx`, or `cond_target`) to `node`.
pub fn apply_int_edit(node: &mut MethodNode, field: &str, value: i32) {
    match field {
        "apply_to" => set_apply_to(&mut node.method, int_to_apply_to(value)),
        "match_mode" => set_match_mode(&mut node.method, value),
        "mode_idx" => set_mode_idx(&mut node.method, value),
        "cond_target" => node.condition.target = int_to_cond_target(value),
        _ => {}
    }
}

fn set_apply_to(method: &mut RenameMethod, scope: ApplyTo) {
    match method {
        RenameMethod::NewName { apply_to, .. }
        | RenameMethod::Replace { apply_to, .. }
        | RenameMethod::Remove { apply_to, .. }
        | RenameMethod::RemovePattern { apply_to, .. }
        | RenameMethod::Add { apply_to, .. }
        | RenameMethod::NewCase { apply_to, .. }
        | RenameMethod::Trim { apply_to, .. }
        | RenameMethod::Renumber { apply_to, .. }
        | RenameMethod::Move { apply_to, .. }
        | RenameMethod::ListReplace { apply_to, .. }
        | RenameMethod::NameList { apply_to, .. }
        | RenameMethod::Clean { apply_to, .. } => *apply_to = scope,
        RenameMethod::Timestamp { .. } => {}
    }
}

fn set_match_mode(method: &mut RenameMethod, value: i32) {
    match method {
        RenameMethod::Replace {
            is_regex,
            is_wildcard,
            ..
        }
        | RenameMethod::RemovePattern {
            is_regex,
            is_wildcard,
            ..
        } => {
            *is_wildcard = value == 1;
            *is_regex = value == 2;
        }
        RenameMethod::Timestamp { target, .. } => {
            *target = match value {
                1 => TimestampTarget::Created,
                2 => TimestampTarget::Both,
                _ => TimestampTarget::Modified,
            };
        }
        _ => {}
    }
}

fn set_mode_idx(method: &mut RenameMethod, value: i32) {
    match method {
        RenameMethod::Add {
            position,
            backwards,
            ..
        } => set_add_mode_idx(position, backwards, value),
        RenameMethod::Replace { occurrence, .. } => {
            *occurrence = match value {
                1 => ReplaceOccurrence::First,
                2 => ReplaceOccurrence::Last,
                _ => ReplaceOccurrence::All,
            };
        }
        RenameMethod::NewCase { mode, .. } => {
            *mode = match value {
                1 => CaseMode::Upper,
                2 => CaseMode::Title,
                3 => CaseMode::Sentence,
                4 => CaseMode::Invert,
                _ => CaseMode::Lower,
            };
        }
        RenameMethod::Trim { mode, .. } => {
            *mode = match value {
                0 => TrimMode::Start,
                1 => TrimMode::End,
                _ => TrimMode::Both,
            };
        }
        RenameMethod::Renumber { mode, .. } => {
            *mode = if value == 1 {
                RenumberMode::Relative { offset: 1 }
            } else {
                RenumberMode::Sequential {
                    start: 1,
                    step: 1,
                    reset_per_dir: false,
                }
            };
        }
        RenameMethod::Timestamp { mode, .. } => {
            *mode = match value {
                0 => TimestampMode::Offset { delta_secs: 3_600 },
                1 => TimestampMode::Absolute {
                    datetime: "2025-01-01 12:00:00".to_string(),
                },
                3 => TimestampMode::FromFilename,
                _ => TimestampMode::FromExif,
            };
        }
        _ => {}
    }
}

fn set_add_mode_idx(position: &mut usize, backwards: &mut bool, value: i32) {
    match value {
        0 => {
            *position = 0;
            *backwards = false;
        }
        1 => {
            *position = 0;
            *backwards = true;
        }
        _ => {
            if *position == 0 {
                *position = 1;
            }
        }
    }
}

/// Appends a tag or regex token to a specific field (`text_a` or `text_b`) on `node`.
pub fn append_tag_to_field(node: &mut MethodNode, field: &str, tag: &str) {
    match &mut node.method {
        RenameMethod::NewName { pattern, .. } | RenameMethod::RemovePattern { pattern, .. } => {
            pattern.push_str(tag);
        }
        RenameMethod::Add { text, .. } => text.push_str(tag),
        RenameMethod::Replace {
            find, replace_with, ..
        } => {
            if field == "text_b" {
                replace_with.push_str(tag);
            } else {
                find.push_str(tag);
            }
        }
        _ => {}
    }
}

/// Applies a regex recipe `(pattern, replace_with)` to a `Replace` or `RemovePattern` method card.
/// If a recipe specifies a non-empty `replace_with` on a `RemovePattern` card, upgrades the card
/// cleanly into `Replace` so the result matches the recipe's promised output.
pub fn apply_regex_recipe_to_node(node: &mut MethodNode, pattern: &str, replace_with: &str) {
    match &mut node.method {
        RenameMethod::Replace {
            find,
            replace_with: repl,
            is_regex,
            is_wildcard,
            ..
        } => {
            pattern.clone_into(find);
            replace_with.clone_into(repl);
            *is_regex = true;
            *is_wildcard = false;
        }
        RenameMethod::RemovePattern {
            pattern: pat,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => {
            if replace_with.is_empty() {
                pattern.clone_into(pat);
                *is_regex = true;
                *is_wildcard = false;
            } else {
                node.method = RenameMethod::Replace {
                    find: pattern.to_string(),
                    replace_with: replace_with.to_string(),
                    is_regex: true,
                    is_wildcard: false,
                    case_sensitive: *case_sensitive,
                    occurrence: ReplaceOccurrence::All,
                    apply_to: *apply_to,
                };
            }
        }
        _ => {}
    }
}

fn apply_to_int(scope: ApplyTo) -> i32 {
    match scope {
        ApplyTo::Name => 0,
        ApplyTo::Extension => 1,
        ApplyTo::NameAndExtension => 2,
    }
}

fn int_to_apply_to(val: i32) -> ApplyTo {
    match val {
        1 => ApplyTo::Extension,
        2 => ApplyTo::NameAndExtension,
        _ => ApplyTo::Name,
    }
}

/// Serializes `ListReplace` pairs as clean multi-line `find => replace`.
fn format_replace_pairs(pairs: &[ReplacePair]) -> String {
    pairs
        .iter()
        .filter(|p| !p.find.is_empty() || !p.replace_with.is_empty())
        .map(|p| format!("{} => {}", p.find, p.replace_with))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses multi-line `find => replace` pairs (also falls back to `;`-separated single line).
fn parse_replace_pairs(raw: &str) -> Vec<ReplacePair> {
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
