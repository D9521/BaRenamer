//! Pure string transformation kernels for the compiled renaming pipeline.

use super::{CaseMode, CompiledReplaceMatcher, RenumberMode, ReplaceOccurrence, TrimMode};
use crate::core::regex_tools::apply_regex_replace;
use crate::core::tags::push_padded_i64;
use regex::Regex;

pub(super) fn apply_replace(
    src: &str,
    matcher: &CompiledReplaceMatcher,
    replace_with: &str,
    is_regex: bool,
    occurrence: ReplaceOccurrence,
    out: &mut String,
) {
    match matcher {
        CompiledReplaceMatcher::LiteralSensitive(needle) => {
            apply_literal_replace(src, needle, replace_with, occurrence, out);
        }
        CompiledReplaceMatcher::Regex(re) if is_regex => {
            apply_regex_replace(src, re, replace_with, occurrence, out);
        }
        CompiledReplaceMatcher::Regex(re) => {
            apply_plain_regex_replace(src, re, replace_with, occurrence, out);
        }
    }
}

fn apply_literal_replace(
    src: &str,
    needle: &str,
    replace_with: &str,
    occurrence: ReplaceOccurrence,
    out: &mut String,
) {
    match occurrence {
        ReplaceOccurrence::All => {
            let mut last = 0;
            for (idx, _) in src.match_indices(needle) {
                if let Some(prefix) = src.get(last..idx) {
                    out.push_str(prefix);
                }
                out.push_str(replace_with);
                last = idx + needle.len();
            }
            if let Some(tail) = src.get(last..) {
                out.push_str(tail);
            }
        }
        ReplaceOccurrence::First => write_single_span_replace(
            src,
            src.find(needle).map(|i| (i, i + needle.len())),
            replace_with,
            out,
        ),
        ReplaceOccurrence::Last => write_single_span_replace(
            src,
            src.rfind(needle).map(|i| (i, i + needle.len())),
            replace_with,
            out,
        ),
    }
}

/// Non-regex (Plain case-insensitive or Wildcard): no `$1` expansion, and skips a trailing
/// zero-length match after a non-empty match so wildcard `*` -> `zip` yields `zip`.
fn apply_plain_regex_replace(
    src: &str,
    re: &Regex,
    replace_with: &str,
    occurrence: ReplaceOccurrence,
    out: &mut String,
) {
    match occurrence {
        ReplaceOccurrence::All => {
            let mut last_end = 0usize;
            let mut prev_was_non_empty = false;
            for m in re.find_iter(src) {
                if m.start() == m.end() && prev_was_non_empty && m.start() == last_end {
                    prev_was_non_empty = false;
                    continue;
                }
                if let Some(prefix) = src.get(last_end..m.start()) {
                    out.push_str(prefix);
                }
                out.push_str(replace_with);
                prev_was_non_empty = m.end() > m.start();
                last_end = m.end();
            }
            if let Some(tail) = src.get(last_end..) {
                out.push_str(tail);
            }
        }
        ReplaceOccurrence::First => {
            write_single_span_replace(
                src,
                re.find(src).map(|m| (m.start(), m.end())),
                replace_with,
                out,
            );
        }
        ReplaceOccurrence::Last => {
            write_single_span_replace(src, last_effective_span(re, src), replace_with, out);
        }
    }
}

fn last_effective_span(re: &Regex, src: &str) -> Option<(usize, usize)> {
    let mut last_span = None;
    let mut last_end = 0usize;
    let mut prev_was_non_empty = false;
    for m in re.find_iter(src) {
        if m.start() == m.end() && prev_was_non_empty && m.start() == last_end {
            prev_was_non_empty = false;
            continue;
        }
        prev_was_non_empty = m.end() > m.start();
        last_end = m.end();
        last_span = Some((m.start(), m.end()));
    }
    last_span
}

fn write_single_span_replace(
    src: &str,
    span: Option<(usize, usize)>,
    replace_with: &str,
    out: &mut String,
) {
    let Some((start, end)) = span else {
        out.push_str(src);
        return;
    };
    if let Some(prefix) = src.get(..start) {
        out.push_str(prefix);
    }
    out.push_str(replace_with);
    if let Some(tail) = src.get(end..) {
        out.push_str(tail);
    }
}

/// Computes the half-open char index range `[start, end)` for `Remove` and `Move`.
fn resolve_char_span(
    total: usize,
    start: usize,
    count: usize,
    backwards: bool,
) -> Option<(usize, usize)> {
    let start_1 = start.max(1);
    if !backwards {
        let s = start_1 - 1;
        if s >= total {
            return None;
        }
        return Some((s, s.saturating_add(count).min(total)));
    }
    if start_1 > total {
        return None;
    }
    let end_excl = total - (start_1 - 1);
    let s = end_excl.saturating_sub(count);
    Some((s, end_excl))
}

pub(super) fn apply_remove(
    src: &str,
    start: usize,
    count: usize,
    backwards: bool,
    out: &mut String,
) {
    let total = src.chars().count();
    if total == 0 || count == 0 {
        out.push_str(src);
        return;
    }
    let Some((remove_start, remove_end)) = resolve_char_span(total, start, count, backwards) else {
        out.push_str(src);
        return;
    };

    for (idx, ch) in src.chars().enumerate() {
        if idx < remove_start || idx >= remove_end {
            out.push(ch);
        }
    }
}

pub(super) fn apply_add(
    src: &str,
    insert: &str,
    position: usize,
    backwards: bool,
    out: &mut String,
) {
    let total = src.chars().count();
    let insert_at = if backwards {
        total.saturating_sub(position)
    } else {
        position.min(total)
    };

    let mut inserted = false;
    for (idx, ch) in src.chars().enumerate() {
        if idx == insert_at {
            out.push_str(insert);
            inserted = true;
        }
        out.push(ch);
    }
    if !inserted {
        out.push_str(insert);
    }
}

pub(super) fn apply_case(src: &str, mode: CaseMode, out: &mut String) {
    match mode {
        CaseMode::Lower if src.is_ascii() => {
            out.extend(src.bytes().map(|b| char::from(b.to_ascii_lowercase())));
        }
        CaseMode::Lower => {
            for ch in src.chars() {
                out.extend(ch.to_lowercase());
            }
        }
        CaseMode::Upper if src.is_ascii() => {
            out.extend(src.bytes().map(|b| char::from(b.to_ascii_uppercase())));
        }
        CaseMode::Upper => {
            for ch in src.chars() {
                out.extend(ch.to_uppercase());
            }
        }
        CaseMode::Title => apply_title_case(src, out),
        CaseMode::Sentence => apply_sentence_case(src, out),
        CaseMode::Invert => apply_invert_case(src, out),
    }
}

fn apply_title_case(src: &str, out: &mut String) {
    let mut at_word_start = true;
    for ch in src.chars() {
        if !ch.is_alphanumeric() {
            out.push(ch);
            at_word_start = true;
        } else if at_word_start {
            out.extend(ch.to_uppercase());
            at_word_start = false;
        } else {
            out.extend(ch.to_lowercase());
        }
    }
}

fn apply_sentence_case(src: &str, out: &mut String) {
    let mut capitalized = false;
    for ch in src.chars() {
        if !capitalized && ch.is_alphabetic() {
            out.extend(ch.to_uppercase());
            capitalized = true;
        } else {
            out.extend(ch.to_lowercase());
        }
    }
}

fn apply_invert_case(src: &str, out: &mut String) {
    for ch in src.chars() {
        if ch.is_uppercase() {
            out.extend(ch.to_lowercase());
        } else if ch.is_lowercase() {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
    }
}

pub(super) fn apply_trim(src: &str, mode: TrimMode, chars: &str, out: &mut String) {
    let trimmed = if chars.is_empty() {
        match mode {
            TrimMode::Start => src.trim_start(),
            TrimMode::End => src.trim_end(),
            TrimMode::Both => src.trim(),
        }
    } else {
        let pred = |c: char| chars.contains(c);
        match mode {
            TrimMode::Start => src.trim_start_matches(pred),
            TrimMode::End => src.trim_end_matches(pred),
            TrimMode::Both => src.trim_matches(pred),
        }
    };
    out.push_str(trimmed);
}

pub(super) fn apply_renumber(
    src: &str,
    number_index: i32,
    mode: RenumberMode,
    zero_pad: usize,
    seq_idx: usize,
    out: &mut String,
) {
    let spans = collect_digit_spans(src);
    if spans.is_empty() {
        out.push_str(src);
        return;
    }

    let target = resolve_renumber_target(number_index, spans.len());
    if matches!(target, RenumberTarget::OutOfRange) {
        out.push_str(src);
        return;
    }

    let width = zero_pad.max(1);
    let seq_i64 = i64::try_from(seq_idx).unwrap_or(i64::MAX);
    let mut cursor = 0usize;

    for (span_idx, &(s, e)) in spans.iter().enumerate() {
        if let RenumberTarget::Single(t) = target
            && t != span_idx
        {
            continue;
        }
        if let Some(prefix) = src.get(cursor..s) {
            out.push_str(prefix);
        }
        let new_val = match mode {
            RenumberMode::Relative { offset } => {
                let orig = src
                    .get(s..e)
                    .and_then(|d| d.parse::<i64>().ok())
                    .unwrap_or(0);
                orig.saturating_add(offset).max(0)
            }
            RenumberMode::Sequential { start, step, .. } => {
                start.saturating_add(step.saturating_mul(seq_i64))
            }
        };
        push_padded_i64(new_val, width, out);
        cursor = e;
    }
    if let Some(tail) = src.get(cursor..) {
        out.push_str(tail);
    }
}

fn collect_digit_spans(src: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start: Option<usize> = None;
    for (idx, b) in src.bytes().enumerate() {
        match (start, b.is_ascii_digit()) {
            (None, true) => start = Some(idx),
            (Some(s), false) => {
                spans.push((s, idx));
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        spans.push((s, src.len()));
    }
    spans
}

#[derive(Clone, Copy)]
enum RenumberTarget {
    All,
    Single(usize),
    OutOfRange,
}

fn resolve_renumber_target(number_index: i32, count: usize) -> RenumberTarget {
    if number_index == 0 {
        return RenumberTarget::All;
    }
    if number_index > 0 {
        return usize::try_from(number_index - 1)
            .ok()
            .filter(|&idx| idx < count)
            .map_or(RenumberTarget::OutOfRange, RenumberTarget::Single);
    }
    usize::try_from(number_index.unsigned_abs())
        .ok()
        .filter(|&from_end| from_end <= count)
        .map_or(RenumberTarget::OutOfRange, |from_end| {
            RenumberTarget::Single(count - from_end)
        })
}

pub(super) fn apply_move(
    src: &str,
    start: usize,
    count: usize,
    dest: usize,
    backwards_src: bool,
    backwards_dest: bool,
    out: &mut String,
) {
    let chars: Vec<char> = src.chars().collect();
    let total = chars.len();
    if total == 0 || count == 0 {
        out.push_str(src);
        return;
    }
    let Some((s, e)) = resolve_char_span(total, start, count, backwards_src) else {
        out.push_str(src);
        return;
    };

    let moved = chars.get(s..e).unwrap_or(&[]);
    let mut remainder = Vec::with_capacity(total - moved.len());
    if let Some(head) = chars.get(..s) {
        remainder.extend_from_slice(head);
    }
    if let Some(tail) = chars.get(e..) {
        remainder.extend_from_slice(tail);
    }

    let insert_at = if backwards_dest {
        remainder.len().saturating_sub(dest)
    } else {
        dest.min(remainder.len())
    };

    if let Some(before) = remainder.get(..insert_at) {
        out.extend(before);
    }
    out.extend(moved);
    if let Some(after) = remainder.get(insert_at..) {
        out.extend(after);
    }
}
