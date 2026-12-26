//! Enhanced regex utilities for batch file renaming:
//! - `\1`..`\9` classic backreferences alongside `$1`, `${1}`, `$name`, `${name}`
//! - Inline capture-group case transforms: `${1:upper}`, `${1:lower}`, `${1:title}`
//! - Clean single-line Traditional Chinese regex error formatting
//! - Live capture-group match inspector for the Regex Helper UI

use crate::core::pipeline::ReplaceOccurrence;
use crate::core::util::push_title_case;
use regex::{Captures, Match, Regex, RegexBuilder};

/// Hard upper bound (2 MiB) for compiled regex NFA size (prevents compilation memory `DoS`).
pub const MAX_REGEX_SIZE_BYTES: usize = 2 * 1024 * 1024;
/// Hard upper bound (2 MiB) for regex runtime DFA cache size.
pub const MAX_REGEX_DFA_SIZE_BYTES: usize = 2 * 1024 * 1024;

/// Compiles a user-provided regex with tightened NFA and DFA memory ceilings.
///
/// # Errors
/// Returns `regex::Error` if syntax is invalid or exceeds `MAX_REGEX_SIZE_BYTES`.
pub(crate) fn compile_bounded_regex(
    pattern: &str,
    case_sensitive: bool,
) -> Result<Regex, regex::Error> {
    RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .size_limit(MAX_REGEX_SIZE_BYTES)
        .dfa_size_limit(MAX_REGEX_DFA_SIZE_BYTES)
        .build()
}

#[derive(Default)]
struct EffectiveMatchFilter {
    last_end: usize,
    prev_was_non_empty: bool,
}

impl EffectiveMatchFilter {
    #[inline]
    fn accept(&mut self, start: usize, end: usize) -> bool {
        if start == end && self.prev_was_non_empty && start == self.last_end {
            self.prev_was_non_empty = false;
            return false;
        }
        self.prev_was_non_empty = end > start;
        self.last_end = end;
        true
    }
}

/// Visits every match of `re` in `src`, skipping a trailing zero-length match immediately
/// following a non-empty match (so `.*` matches `"abc"` once instead of twice).
pub(crate) fn for_each_effective_match<'t>(re: &Regex, src: &'t str, mut f: impl FnMut(Match<'t>)) {
    let mut filter = EffectiveMatchFilter::default();
    for m in re.find_iter(src) {
        if filter.accept(m.start(), m.end()) {
            f(m);
        }
    }
}

fn for_each_effective_capture<'t>(
    re: &Regex,
    src: &'t str,
    mut f: impl FnMut(Captures<'t>, Match<'t>),
) {
    let mut filter = EffectiveMatchFilter::default();
    for caps in re.captures_iter(src) {
        let Some(m) = caps.get(0) else { continue };
        if filter.accept(m.start(), m.end()) {
            f(caps, m);
        }
    }
}

/// One captured group shown in the Regex Helper live tester.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexCaptureItem {
    pub token: String,
    pub value: String,
}

/// Live test output for one sample filename against a regex + replacement pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegexMatchInspection {
    pub matched: bool,
    pub match_count: usize,
    pub result_preview: String,
    pub captures: Vec<RegexCaptureItem>,
}

/// Formats a `regex::Error` into a concise single-line user-friendly message.
#[must_use]
pub fn format_regex_error_zh(err: &regex::Error) -> String {
    let raw = err.to_string();
    for line in raw.lines().rev() {
        let Some(rest) = line.trim().strip_prefix("error:") else {
            continue;
        };
        let detail = rest.trim();
        if detail.contains("repetition operator missing expression") {
            return "正則語法錯誤：* / + / ? 前面缺少字元（若要匹配全部文字請用 .+ 或 ^.*$，或切到「萬用字元」模式）".to_string();
        }
        if detail.contains("unclosed group") {
            return "正則語法錯誤：括號 ( 尚未閉合".to_string();
        }
        if detail.contains("unopened group") {
            return "正則語法錯誤：出現多餘的右括號 )".to_string();
        }
        if detail.contains("unclosed character class") {
            return "正則語法錯誤：中括號 [ 尚未閉合".to_string();
        }
        return format!("正則語法錯誤：{detail}");
    }
    let first = raw.lines().next().unwrap_or("無效的正則表達式").trim();
    format!("正則語法錯誤：{first}")
}

/// Converts a Windows-style wildcard pattern (`*` = any chars, `?` = any single char)
/// into an equivalent regular expression string.
#[must_use]
pub fn wildcard_to_regex_pattern(wildcard: &str) -> String {
    let mut out = String::with_capacity(wildcard.len() * 2);
    for ch in wildcard.chars() {
        match ch {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            other => {
                let mut buf = [0u8; 4];
                out.push_str(&regex::escape(other.encode_utf8(&mut buf)));
            }
        }
    }
    out
}

/// Applies regex replacement using our enhanced expander supporting:
/// - `$0`..`$9`, `${1}`, `$name`, `${name}`
/// - `\0`..`\9` classic backreferences
/// - `${1:upper}`, `${1:lower}`, `${1:title}`, `${name:upper}` etc.
/// - `$$` (literal `$`) and `\\` (literal `\`)
///
/// Skips a trailing zero-length match immediately following a non-empty match
/// (so `.*` -> `zip` on `"jpg"` yields `"zip"` for both `All` and `Last`).
pub fn apply_regex_replace(
    src: &str,
    re: &Regex,
    replace_with: &str,
    occurrence: ReplaceOccurrence,
    out: &mut String,
) {
    match occurrence {
        ReplaceOccurrence::All => replace_all_regex(src, re, replace_with, out),
        ReplaceOccurrence::First => {
            if let Some(caps) = re.captures(src) {
                write_single_capture_replace(src, &caps, replace_with, out);
            } else {
                out.push_str(src);
            }
        }
        ReplaceOccurrence::Last => {
            if let Some(caps) = last_effective_capture(re, src) {
                write_single_capture_replace(src, &caps, replace_with, out);
            } else {
                out.push_str(src);
            }
        }
    }
}

fn replace_all_regex(src: &str, re: &Regex, replace_with: &str, out: &mut String) {
    let mut last_end = 0usize;
    for_each_effective_capture(re, src, |caps, m| {
        if let Some(prefix) = src.get(last_end..m.start()) {
            out.push_str(prefix);
        }
        expand_regex_captures(&caps, replace_with, out);
        last_end = m.end();
    });
    if let Some(tail) = src.get(last_end..) {
        out.push_str(tail);
    }
}

fn write_single_capture_replace(
    src: &str,
    caps: &Captures<'_>,
    replace_with: &str,
    out: &mut String,
) {
    let Some(m) = caps.get(0) else {
        out.push_str(src);
        return;
    };
    if let Some(prefix) = src.get(..m.start()) {
        out.push_str(prefix);
    }
    expand_regex_captures(caps, replace_with, out);
    if let Some(tail) = src.get(m.end()..) {
        out.push_str(tail);
    }
}

/// Returns the last effective capture, skipping a trailing zero-length match immediately
/// after a non-empty match (matching `ReplaceOccurrence::All` behavior for patterns like `.*`).
fn last_effective_capture<'t>(re: &Regex, src: &'t str) -> Option<Captures<'t>> {
    let mut last_caps = None;
    for_each_effective_capture(re, src, |caps, _| {
        last_caps = Some(caps);
    });
    last_caps
}

/// Expands replacement template tokens against `caps` into `out`.
pub fn expand_regex_captures(caps: &Captures<'_>, template: &str, out: &mut String) {
    let mut rest = template;

    while !rest.is_empty() {
        if let Some(after_slash) = rest.strip_prefix('\\')
            && let Some(next_rest) = try_expand_backslash(caps, after_slash, out)
        {
            rest = next_rest;
            continue;
        }

        if let Some(after_dollar) = rest.strip_prefix('$')
            && let Some(next_rest) = try_expand_dollar(caps, after_dollar, out)
        {
            rest = next_rest;
            continue;
        }

        let Some(ch) = rest.chars().next() else {
            break;
        };
        out.push(ch);
        rest = rest.get(ch.len_utf8()..).unwrap_or("");
    }
}

fn try_expand_backslash<'a>(
    caps: &Captures<'_>,
    after_slash: &'a str,
    out: &mut String,
) -> Option<&'a str> {
    let first = *after_slash.as_bytes().first()?;
    if first == b'\\' {
        out.push('\\');
        return after_slash.get(1..);
    }
    if first.is_ascii_digit() {
        let group_idx = usize::from(first - b'0');
        if let Some(m) = caps.get(group_idx) {
            out.push_str(m.as_str());
        }
        return after_slash.get(1..);
    }
    None
}

fn try_expand_dollar<'a>(
    caps: &Captures<'_>,
    after_dollar: &'a str,
    out: &mut String,
) -> Option<&'a str> {
    let first = *after_dollar.as_bytes().first()?;
    if first == b'$' {
        out.push('$');
        return after_dollar.get(1..);
    }
    if first == b'{'
        && let Some(after_brace) = after_dollar.get(1..)
        && let Some((spec, tail)) = after_brace.split_once('}')
        && write_braced_capture(caps, spec, out)
    {
        return Some(tail);
    }
    if first.is_ascii_digit() {
        let end = after_dollar
            .bytes()
            .position(|b| !b.is_ascii_digit())
            .unwrap_or(after_dollar.len());
        let (digits, tail) = after_dollar.split_at(end);
        if let Ok(idx) = digits.parse::<usize>()
            && let Some(m) = caps.get(idx)
        {
            out.push_str(m.as_str());
        }
        return Some(tail);
    }
    if first.is_ascii_alphabetic() || first == b'_' {
        let end = after_dollar
            .bytes()
            .position(|b| !(b.is_ascii_alphanumeric() || b == b'_'))
            .unwrap_or(after_dollar.len());
        let (name, tail) = after_dollar.split_at(end);
        if let Some(m) = caps.name(name) {
            out.push_str(m.as_str());
        }
        return Some(tail);
    }
    None
}

fn write_braced_capture(caps: &Captures<'_>, spec: &str, out: &mut String) -> bool {
    let (key, modifier) = match spec.split_once(':') {
        Some((k, m)) => (k.trim(), Some(m.trim())),
        None => (spec.trim(), None),
    };
    if key.is_empty() {
        return false;
    }

    let captured = if let Ok(idx) = key.parse::<usize>() {
        caps.get(idx).map(|m| m.as_str())
    } else if key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        caps.name(key).map(|m| m.as_str())
    } else {
        return false;
    };

    let Some(val) = captured else {
        return true;
    };

    write_modified_capture(val, modifier, out);
    true
}

fn write_modified_capture(val: &str, modifier: Option<&str>, out: &mut String) {
    match modifier {
        Some("upper" | "U" | "up") => {
            for ch in val.chars() {
                out.extend(ch.to_uppercase());
            }
        }
        Some("lower" | "L" | "low") => {
            for ch in val.chars() {
                out.extend(ch.to_lowercase());
            }
        }
        Some("title" | "T") => push_title_case(val, out),
        _ => out.push_str(val),
    }
}

/// Evaluates `pattern` and `replace_with` against a sample string for the live Regex Helper tester.
///
/// # Errors
/// Returns a concise Traditional Chinese syntax error message if `pattern` fails to compile.
pub fn inspect_regex_match(
    pattern: &str,
    replace_with: &str,
    case_sensitive: bool,
    occurrence: ReplaceOccurrence,
    sample: &str,
) -> Result<RegexMatchInspection, String> {
    if pattern.is_empty() {
        return Ok(RegexMatchInspection {
            matched: false,
            match_count: 0,
            result_preview: sample.to_string(),
            captures: Vec::new(),
        });
    }

    let re =
        compile_bounded_regex(pattern, case_sensitive).map_err(|e| format_regex_error_zh(&e))?;

    let match_count = count_effective_matches(&re, sample);
    let mut result_preview = String::with_capacity(sample.len());
    apply_regex_replace(sample, &re, replace_with, occurrence, &mut result_preview);

    let sample_caps = match occurrence {
        ReplaceOccurrence::Last => last_effective_capture(&re, sample),
        ReplaceOccurrence::All | ReplaceOccurrence::First => re.captures(sample),
    };
    let captures = sample_caps.map_or_default(|caps| extract_capture_items(&re, &caps));

    Ok(RegexMatchInspection {
        matched: match_count > 0,
        match_count,
        result_preview,
        captures,
    })
}

fn count_effective_matches(re: &Regex, sample: &str) -> usize {
    let mut count = 0usize;
    for_each_effective_match(re, sample, |_| {
        count += 1;
    });
    count
}

fn extract_capture_items(re: &Regex, caps: &Captures<'_>) -> Vec<RegexCaptureItem> {
    let names_by_idx: Vec<Option<&str>> = re.capture_names().collect();
    (0..caps.len())
        .map(|idx| {
            let value = caps.get(idx).map_or("", |m| m.as_str()).to_string();
            let token = if let Some(name) = names_by_idx.get(idx).copied().flatten() {
                format!("${idx} / ${name}")
            } else if idx == 0 {
                "$0（完整匹配）".to_string()
            } else {
                format!("${idx}")
            };
            RegexCaptureItem { token, value }
        })
        .collect()
}
