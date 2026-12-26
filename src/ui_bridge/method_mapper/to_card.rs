//! Forward projection from `core::pipeline::MethodNode` to Slint `MethodCardData`.

use super::codecs::{
    apply_to_int, case_mode_int, cond_target_int, format_offset_secs, format_replace_pairs,
    match_mode_int, occurrence_int, trim_mode_int,
};
use crate::MethodCardData;
use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    CleanOptions, MethodNode, RenameMethod, RenumberMode, TimestampMode, TimestampTarget,
};
use slint::SharedString;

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
    use RenameMethod as M;
    match method {
        M::ListReplace {
            pairs,
            case_sensitive,
            is_regex,
            apply_to,
        } => populate_list_replace_card(card, pairs, *is_regex, *case_sensitive, *apply_to),
        M::RemovePattern {
            pattern,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => populate_remove_pattern_card(
            card,
            pattern,
            (*is_regex, *is_wildcard, *case_sensitive),
            *apply_to,
        ),
        M::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => populate_move_card(
            card,
            (*start, *count, *dest),
            (*backwards_src, *backwards_dest),
            *apply_to,
        ),
        M::Replace {
            find,
            replace_with,
            is_regex,
            is_wildcard,
            case_sensitive,
            occurrence,
            apply_to,
        } => populate_replace_card(
            card,
            (find, replace_with),
            (*is_regex, *is_wildcard, *case_sensitive),
            *occurrence,
            *apply_to,
        ),
        M::NewName { .. }
        | M::NewCase { .. }
        | M::NameList { .. }
        | M::Clean { .. }
        | M::Timestamp { .. }
        | M::Trim { .. }
        | M::Add { .. }
        | M::Remove { .. }
        | M::Renumber { .. } => populate_compact_card_fields(card, method),
    }
}

fn populate_compact_card_fields(card: &mut MethodCardData, method: &RenameMethod) {
    use RenameMethod as M;
    match method {
        M::NewName { pattern, apply_to } => populate_new_name_card(card, pattern, *apply_to),
        M::NewCase { mode, apply_to } => populate_new_case_card(card, *mode, *apply_to),
        M::NameList { lines, apply_to } => populate_name_list_card(card, lines, *apply_to),
        M::Clean { options, apply_to } => populate_clean_card(card, *options, *apply_to),
        M::Timestamp { target, mode } => populate_timestamp_card(card, *target, mode),
        M::Trim {
            mode,
            chars,
            apply_to,
        } => populate_trim_card(card, *mode, chars, *apply_to),
        M::Add {
            text,
            position,
            backwards,
            apply_to,
        } => populate_add_card(card, text, *position, *backwards, *apply_to),
        M::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => populate_remove_card(card, *start, *count, *backwards, *apply_to),
        M::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => populate_renumber_card(card, *number_index, *mode, *zero_pad, *apply_to),
        M::ListReplace { .. } | M::RemovePattern { .. } | M::Move { .. } | M::Replace { .. } => {}
    }
}

fn populate_new_name_card(card: &mut MethodCardData, pattern: &str, apply_to: ApplyTo) {
    set_header(card, 0, "新建名稱", apply_to);
    card.text_a = SharedString::from(pattern);
}

fn populate_new_case_card(
    card: &mut MethodCardData,
    mode: barenamer::core::pipeline::CaseMode,
    apply_to: ApplyTo,
) {
    set_header(card, 5, "大小寫轉換", apply_to);
    card.mode_idx = case_mode_int(mode);
}

fn populate_trim_card(
    card: &mut MethodCardData,
    mode: barenamer::core::pipeline::TrimMode,
    chars: &str,
    apply_to: ApplyTo,
) {
    set_header(card, 6, "修剪", apply_to);
    card.text_a = SharedString::from(chars);
    card.mode_idx = trim_mode_int(mode);
}

fn populate_name_list_card(card: &mut MethodCardData, lines: &[String], apply_to: ApplyTo) {
    set_header(card, 10, "自訂清單", apply_to);
    card.text_a = SharedString::from(lines.join("\n"));
}

fn populate_replace_card(
    card: &mut MethodCardData,
    texts: (&str, &str),
    flags: (bool, bool, bool),
    occurrence: barenamer::core::pipeline::ReplaceOccurrence,
    apply_to: ApplyTo,
) {
    let (find, replace_with) = texts;
    let (is_regex, is_wildcard, case_sensitive) = flags;
    set_header(card, 1, "替換", apply_to);
    card.text_a = SharedString::from(find);
    card.text_b = SharedString::from(replace_with);
    card.flag_a = is_regex;
    card.flag_b = case_sensitive;
    card.match_mode = match_mode_int(is_regex, is_wildcard);
    card.mode_idx = occurrence_int(occurrence);
}

fn populate_remove_card(
    card: &mut MethodCardData,
    start: usize,
    count: usize,
    backwards: bool,
    apply_to: ApplyTo,
) {
    set_header(card, 2, "移除", apply_to);
    card.num_a = SharedString::from(start.to_string());
    card.num_b = SharedString::from(count.to_string());
    card.flag_a = backwards;
}

fn populate_remove_pattern_card(
    card: &mut MethodCardData,
    pattern: &str,
    flags: (bool, bool, bool),
    apply_to: ApplyTo,
) {
    let (is_regex, is_wildcard, case_sensitive) = flags;
    set_header(card, 3, "移除模式", apply_to);
    card.text_a = SharedString::from(pattern);
    card.flag_a = is_regex;
    card.flag_b = case_sensitive;
    card.match_mode = match_mode_int(is_regex, is_wildcard);
}

fn populate_list_replace_card(
    card: &mut MethodCardData,
    pairs: &[barenamer::core::pipeline::ReplacePair],
    is_regex: bool,
    case_sensitive: bool,
    apply_to: ApplyTo,
) {
    set_header(card, 9, "批量對照", apply_to);
    card.text_a = SharedString::from(format_replace_pairs(pairs));
    card.flag_a = is_regex;
    card.flag_b = case_sensitive;
}

fn populate_add_card(
    card: &mut MethodCardData,
    text: &str,
    position: usize,
    backwards: bool,
    apply_to: ApplyTo,
) {
    set_header(card, 4, "新增", apply_to);
    card.text_a = SharedString::from(text);
    card.num_a = SharedString::from(position.to_string());
    card.flag_a = backwards;
    card.mode_idx = match (position, backwards) {
        (0, false) => 0,
        (0, true) => 1,
        _ => 2,
    };
}

fn populate_move_card(
    card: &mut MethodCardData,
    indices: (usize, usize, usize),
    backwards: (bool, bool),
    apply_to: ApplyTo,
) {
    let (start, count, dest) = indices;
    let (backwards_src, backwards_dest) = backwards;
    set_header(card, 8, "移動片段", apply_to);
    card.num_a = SharedString::from(start.to_string());
    card.num_b = SharedString::from(count.to_string());
    card.num_c = SharedString::from(dest.to_string());
    card.flag_a = backwards_src;
    card.flag_b = backwards_dest;
}

fn populate_clean_card(card: &mut MethodCardData, options: CleanOptions, apply_to: ApplyTo) {
    set_header(card, 11, "字元清理", apply_to);
    card.flag_a = options.fullwidth_to_halfwidth;
    card.flag_b = options.strip_accents;
    card.flag_c = options.remove_control_chars;
    card.flag_d = options.collapse_spaces;
    card.flag_e = options.remove_empty_brackets;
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
