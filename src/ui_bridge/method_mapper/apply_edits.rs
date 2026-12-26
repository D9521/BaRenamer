//! Reverse mutation mapping: applying Slint card edits, tag insertions, and regex recipes to `MethodNode`.

use super::codecs::{
    int_to_apply_to, int_to_case_mode, int_to_cond_target, int_to_occurrence, int_to_renumber_mode,
    int_to_timestamp_mode, int_to_timestamp_target, int_to_trim_mode, parse_replace_pairs,
};
use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    MethodNode, RenameMethod, RenumberMode, ReplaceOccurrence, TimestampMode, parse_offset_secs,
};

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
        } => apply_replace_text_edit(field, value, find, replace_with),
        RenameMethod::Remove { start, count, .. } => {
            apply_remove_text_edit(field, value, start, count);
        }
        RenameMethod::RemovePattern { pattern, .. } if field == "text_a" => {
            value.clone_into(pattern);
        }
        RenameMethod::Add { text, position, .. } => {
            apply_add_text_edit(field, value, text, position);
        }
        RenameMethod::Trim { chars, .. } if field == "text_a" => value.clone_into(chars),
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            ..
        } => apply_renumber_text_edit(field, value, number_index, mode, zero_pad),
        RenameMethod::Move {
            start, count, dest, ..
        } => apply_move_text_edit(field, value, start, count, dest),
        RenameMethod::ListReplace { pairs, .. } if field == "text_a" => {
            *pairs = parse_replace_pairs(value);
        }
        RenameMethod::NameList { lines, .. } if field == "text_a" => {
            *lines = value
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect();
        }
        RenameMethod::Timestamp { mode, .. } if field == "text_a" => {
            apply_timestamp_text_edit(mode, value);
        }
        _ => {}
    }
}

fn apply_replace_text_edit(field: &str, value: &str, find: &mut String, replace_with: &mut String) {
    match field {
        "text_a" => value.clone_into(find),
        "text_b" => value.clone_into(replace_with),
        _ => {}
    }
}

fn apply_remove_text_edit(field: &str, value: &str, start: &mut usize, count: &mut usize) {
    match field {
        "num_a" => *start = value.trim().parse().unwrap_or(1),
        "num_b" => *count = value.trim().parse().unwrap_or(0),
        _ => {}
    }
}

fn apply_add_text_edit(field: &str, value: &str, text: &mut String, position: &mut usize) {
    match field {
        "text_a" => value.clone_into(text),
        // Keep >= 1 when editing custom position so temporarily clearing the input
        // does not snap `mode_idx` back to Prefix/Suffix when toggling checkboxes.
        "num_a" => *position = value.trim().parse::<usize>().unwrap_or(1).max(1),
        _ => {}
    }
}

fn apply_move_text_edit(
    field: &str,
    value: &str,
    start: &mut usize,
    count: &mut usize,
    dest: &mut usize,
) {
    match field {
        "num_a" => *start = value.trim().parse().unwrap_or(1),
        "num_b" => *count = value.trim().parse().unwrap_or(0),
        "num_c" => *dest = value.trim().parse().unwrap_or(0),
        _ => {}
    }
}

fn apply_timestamp_text_edit(mode: &mut TimestampMode, value: &str) {
    match mode {
        TimestampMode::Absolute { datetime } => value.clone_into(datetime),
        TimestampMode::Offset { delta_secs } => *delta_secs = parse_offset_secs(value),
        TimestampMode::FromExif | TimestampMode::FromFilename => {}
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
        RenameMethod::Timestamp { target, .. } => *target = int_to_timestamp_target(value),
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
        RenameMethod::Replace { occurrence, .. } => *occurrence = int_to_occurrence(value),
        RenameMethod::NewCase { mode, .. } => *mode = int_to_case_mode(value),
        RenameMethod::Trim { mode, .. } => *mode = int_to_trim_mode(value),
        RenameMethod::Renumber { mode, .. } => *mode = int_to_renumber_mode(value),
        RenameMethod::Timestamp { mode, .. } => *mode = int_to_timestamp_mode(value),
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
    let upgrade_from_remove = match &mut node.method {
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
            return;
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
                return;
            }
            Some((*case_sensitive, *apply_to))
        }
        _ => None,
    };

    if let Some((case_sensitive, apply_to)) = upgrade_from_remove {
        node.method = RenameMethod::Replace {
            find: pattern.to_string(),
            replace_with: replace_with.to_string(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive,
            occurrence: ReplaceOccurrence::All,
            apply_to,
        };
    }
}
