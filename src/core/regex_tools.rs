//! Enhanced regex utilities for batch file renaming:
//! - `\1`..`\9` classic backreferences alongside `$1`, `${1}`, `$name`, `${name}`
//! - Inline capture-group case transforms: `${1:upper}`, `${1:lower}`, `${1:title}`
//! - Clean single-line Traditional Chinese regex error formatting
//! - Live capture-group match inspector for the Regex Helper UI

use crate::core::pipeline::ReplaceOccurrence;
use regex::{Captures, Regex, RegexBuilder};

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
pub fn format_regex_error_zh(err: &regex::Error) -> String {
    let raw = err.to_string();
    for line in raw.lines().rev() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("error:") {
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
    }
    let first = raw.lines().next().unwrap_or("無效的正則表達式").trim();
    format!("正則語法錯誤：{first}")
}

/// Converts a Windows-style wildcard pattern (`*` = any chars, `?` = any single char)
/// into an equivalent regular expression string.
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
/// For `ReplaceOccurrence::All`, skips a trailing zero-length match immediately following a
/// non-empty match (so `.*` -> `zip` on `"jpg"` yields `"zip"` instead of `"zipzip"`).
pub fn apply_regex_replace(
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
            for caps in re.captures_iter(src) {
                let Some(m) = caps.get(0) else { continue };
                if m.start() == m.end() && prev_was_non_empty && m.start() == last_end {
                    prev_was_non_empty = false;
                    continue;
                }
                out.push_str(&src[last_end..m.start()]);
                expand_regex_captures(&caps, replace_with, out);
                prev_was_non_empty = m.end() > m.start();
                last_end = m.end();
            }
            out.push_str(&src[last_end..]);
        }
        ReplaceOccurrence::First => {
            if let Some(caps) = re.captures(src)
                && let Some(m) = caps.get(0)
            {
                out.push_str(&src[..m.start()]);
                expand_regex_captures(&caps, replace_with, out);
                out.push_str(&src[m.end()..]);
            } else {
                out.push_str(src);
            }
        }
        ReplaceOccurrence::Last => {
            if let Some(caps) = re.captures_iter(src).last()
                && let Some(m) = caps.get(0)
            {
                out.push_str(&src[..m.start()]);
                expand_regex_captures(&caps, replace_with, out);
                out.push_str(&src[m.end()..]);
            } else {
                out.push_str(src);
            }
        }
    }
}

/// Expands replacement template tokens against `caps` into `out`.
pub fn expand_regex_captures(caps: &Captures<'_>, template: &str, out: &mut String) {
    let bytes = template.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'\\' {
                out.push('\\');
                i += 2;
                continue;
            }
            if next.is_ascii_digit() {
                let group_idx = (next - b'0') as usize;
                if let Some(m) = caps.get(group_idx) {
                    out.push_str(m.as_str());
                }
                i += 2;
                continue;
            }
        }

        if b == b'$' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            if next == b'$' {
                out.push('$');
                i += 2;
                continue;
            }
            if next == b'{'
                && let Some(rel_close) = template[i + 2..].find('}')
            {
                let spec = &template[i + 2..i + 2 + rel_close];
                if write_braced_capture(caps, spec, out) {
                    i = i + 2 + rel_close + 1;
                    continue;
                }
            }
            if next.is_ascii_digit() {
                let mut end = i + 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                if let Ok(idx) = template[i + 1..end].parse::<usize>()
                    && let Some(m) = caps.get(idx)
                {
                    out.push_str(m.as_str());
                }
                i = end;
                continue;
            }
            if next.is_ascii_alphabetic() || next == b'_' {
                let mut end = i + 1;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_')
                {
                    end += 1;
                }
                let name = &template[i + 1..end];
                if let Some(m) = caps.name(name) {
                    out.push_str(m.as_str());
                }
                i = end;
                continue;
            }
        }

        // Advance one UTF-8 character safely.
        let ch = template[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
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
    } else if key
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        caps.name(key).map(|m| m.as_str())
    } else {
        return false;
    };

    let Some(val) = captured else {
        return true;
    };

    match modifier {
        Some("upper" | "U" | "up") => {
            for ch in val.chars() {
                for up in ch.to_uppercase() {
                    out.push(up);
                }
            }
        }
        Some("lower" | "L" | "low") => {
            for ch in val.chars() {
                for lo in ch.to_lowercase() {
                    out.push(lo);
                }
            }
        }
        Some("title" | "T") => {
            let mut new_word = true;
            for ch in val.chars() {
                if !ch.is_alphanumeric() {
                    new_word = true;
                    out.push(ch);
                } else if new_word {
                    for up in ch.to_uppercase() {
                        out.push(up);
                    }
                    new_word = false;
                } else {
                    for lo in ch.to_lowercase() {
                        out.push(lo);
                    }
                }
            }
        }
        _ => out.push_str(val),
    }
    true
}

/// Evaluates `pattern` and `replace_with` against a sample string for the live Regex Helper tester.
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

    let re = RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| format_regex_error_zh(&e))?;

    let match_count = re.find_iter(sample).count();
    let mut result_preview = String::with_capacity(sample.len());
    apply_regex_replace(sample, &re, replace_with, occurrence, &mut result_preview);

    let mut captures = Vec::new();
    let sample_caps = match occurrence {
        ReplaceOccurrence::Last => re.captures_iter(sample).last(),
        _ => re.captures(sample),
    };
    if let Some(caps) = sample_caps {
        let mut names_by_idx = vec![None; re.captures_len()];
        for (idx, name_opt) in re.capture_names().enumerate() {
            if idx < names_by_idx.len() {
                names_by_idx[idx] = name_opt;
            }
        }
        for idx in 0..caps.len() {
            let val = caps.get(idx).map(|m| m.as_str()).unwrap_or("");
            let token = if let Some(name) = names_by_idx.get(idx).copied().flatten() {
                format!("${idx} / ${name}")
            } else if idx == 0 {
                "$0（完整匹配）".to_string()
            } else {
                format!("${idx}")
            };
            captures.push(RegexCaptureItem {
                token,
                value: val.to_string(),
            });
        }
    }

    Ok(RegexMatchInspection {
        matched: match_count > 0,
        match_count,
        result_preview,
        captures,
    })
}
