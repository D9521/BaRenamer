//! Pure transformation kernels for `RenameMethod::Clean` (Unicode/text normalization)
//! and `RenameMethod::Timestamp` (absolute, offset, EXIF, and filename date parsing).

use super::types::{CleanOptions, TimestampMode};
use crate::core::metadata::LazyMeta;
use chrono::{Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone};

/// Applies configured character cleaning and normalization rules from `src` into `out`.
pub(super) fn apply_clean(src: &str, opts: CleanOptions, out: &mut String) {
    let mut buf = String::with_capacity(src.len());
    for ch in src.chars() {
        if opts.remove_control_chars && is_invisible_or_control(ch) {
            continue;
        }
        let ch = if opts.fullwidth_to_halfwidth {
            to_halfwidth(ch)
        } else {
            ch
        };
        if opts.strip_accents {
            if is_combining_diacritic(ch) {
                continue;
            }
            push_ascii_latin_base(ch, &mut buf);
        } else {
            buf.push(ch);
        }
    }

    if opts.remove_empty_brackets {
        buf = strip_empty_brackets(&buf);
    }

    if opts.collapse_spaces {
        collapse_whitespace(&buf, out);
    } else {
        out.push_str(&buf);
    }
}

fn is_invisible_or_control(ch: char) -> bool {
    ch.is_control()
        || matches!(
            ch,
            '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{FEFF}'
        )
}

fn is_combining_diacritic(ch: char) -> bool {
    matches!(ch, '\u{0300}'..='\u{036F}')
}

fn to_halfwidth(ch: char) -> char {
    match ch {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => {
            let code = u32::from(ch) - 0xFEE0;
            char::from_u32(code).unwrap_or(ch)
        }
        _ => ch,
    }
}

fn push_ascii_latin_base(ch: char, out: &mut String) {
    let mapped = match ch {
        'À' | 'Á' | 'Â' | 'Ã' | 'Ä' | 'Å' | 'Ā' | 'Ă' | 'Ą' => "A",
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'Æ' => "AE",
        'æ' => "ae",
        'Ç' | 'Ć' | 'Ĉ' | 'Ċ' | 'Č' => "C",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'Ď' | 'Đ' | 'Ð' => "D",
        'ď' | 'đ' | 'ð' => "d",
        'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ĕ' | 'Ė' | 'Ę' | 'Ě' => "E",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'Ĝ' | 'Ğ' | 'Ġ' | 'Ģ' => "G",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'Ĥ' | 'Ħ' => "H",
        'ĥ' | 'ħ' => "h",
        'Ì' | 'Í' | 'Î' | 'Ï' | 'Ĩ' | 'Ī' | 'Ĭ' | 'Į' | 'İ' => "I",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'Ñ' | 'Ń' | 'Ņ' | 'Ň' => "N",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'Ò' | 'Ó' | 'Ô' | 'Õ' | 'Ö' | 'Ø' | 'Ō' | 'Ŏ' | 'Ő' => "O",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'Œ' => "OE",
        'œ' => "oe",
        'Ŕ' | 'Ŗ' | 'Ř' => "R",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'Ś' | 'Ŝ' | 'Ş' | 'Š' => "S",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ß' => "ss",
        'Ţ' | 'Ť' | 'Ŧ' => "T",
        'ţ' | 'ť' | 'ŧ' => "t",
        'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ũ' | 'Ū' | 'Ŭ' | 'Ů' | 'Ű' | 'Ų' => "U",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'Ý' | 'Ÿ' | 'Ŷ' => "Y",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'Ź' | 'Ż' | 'Ž' => "Z",
        'ź' | 'ż' | 'ž' => "z",
        _ => {
            out.push(ch);
            return;
        }
    };
    out.push_str(mapped);
}

fn strip_empty_brackets(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    for ch in src.chars() {
        if let Some(open) = matching_open_bracket(ch)
            && out.ends_with(open)
        {
            out.pop();
            continue;
        }
        out.push(ch);
    }
    out
}

#[inline]
fn matching_open_bracket(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        '）' => Some('（'),
        '】' => Some('【'),
        '」' => Some('「'),
        _ => None,
    }
}

fn collapse_whitespace(src: &str, out: &mut String) {
    let mut prev_space = false;
    for ch in src.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
}

/// Computes the target Unix timestamp (seconds) for a `TimestampMode`.
pub(super) fn resolve_timestamp_secs(
    mode: &TimestampMode,
    base_secs: i64,
    stem: &str,
    meta: Option<&LazyMeta>,
) -> Option<i64> {
    match mode {
        TimestampMode::Absolute { datetime } => parse_datetime_to_unix(datetime),
        TimestampMode::Offset { delta_secs } => Some(base_secs.saturating_add(*delta_secs)),
        TimestampMode::FromExif => exif_meta_to_unix(meta?),
        TimestampMode::FromFilename => extract_filename_datetime_to_unix(stem),
    }
}

/// Parses human-friendly offset strings such as `"+8h"`, `"-30m"`, `"+1d 2h 15m"`, or bare seconds `"-3600"`.
#[must_use]
pub fn parse_offset_secs(raw: &str) -> i64 {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return 0;
    }
    if let Ok(secs) = trimmed.parse::<i64>() {
        return secs;
    }
    let mut total: i64 = 0;
    let mut global_sign: i64 = 1;
    let mut saw_token = false;

    for token in trimmed.split_whitespace() {
        let (sign, rest) = if let Some(r) = token.strip_prefix('-') {
            (-1, r)
        } else if let Some(r) = token.strip_prefix('+') {
            (1, r)
        } else {
            (if saw_token { global_sign } else { 1 }, token)
        };
        if !saw_token {
            global_sign = sign;
            saw_token = true;
        }
        total = total.saturating_add(parse_single_duration_unit(rest, sign));
    }
    total
}

fn parse_single_duration_unit(rest: &str, sign: i64) -> i64 {
    let lower = rest.to_ascii_lowercase();
    let (num_str, mult): (&str, i64) = if let Some(n) = lower.strip_suffix('d') {
        (n, 86_400)
    } else if let Some(n) = lower.strip_suffix('h') {
        (n, 3_600)
    } else if let Some(n) = lower.strip_suffix('m') {
        (n, 60)
    } else if let Some(n) = lower.strip_suffix('s') {
        (n, 1)
    } else {
        (lower.as_str(), 1)
    };
    num_str
        .parse::<i64>()
        .map_or(0, |v| v.saturating_mul(mult).saturating_mul(sign))
}

fn parse_datetime_to_unix(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let formats = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%Y/%m/%d %H:%M",
        "%Y-%m-%dT%H:%M:%S",
    ];
    for fmt in formats {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(s, fmt) {
            return naive_to_local_unix(ndt);
        }
    }
    for fmt in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d"] {
        if let Ok(nd) = NaiveDate::parse_from_str(s, fmt) {
            return naive_to_local_unix(nd.and_time(NaiveTime::MIN));
        }
    }
    None
}

fn exif_meta_to_unix(meta: &LazyMeta) -> Option<i64> {
    let y = i32::from(meta.img_year?);
    let mo = u32::from(meta.img_month?);
    let d = u32::from(meta.img_day?);
    let hh = u32::from(meta.img_hour.unwrap_or(0));
    let mm = u32::from(meta.img_min.unwrap_or(0));
    let ss = u32::from(meta.img_sec.unwrap_or(0));
    let nd = NaiveDate::from_ymd_opt(y, mo, d)?;
    let nt = NaiveTime::from_hms_opt(hh, mm, ss)?;
    naive_to_local_unix(nd.and_time(nt))
}

/// Automatically extracts a plausible date (and optional time) from common filename conventions:
/// - `YYYY-MM-DD HH:MM:SS` / `YYYY-MM-DD_HH-MM-SS` / `YYYY.MM.DD`
/// - `YYYYMMDD_HHMMSS` / `IMG_20250814_153022` / `20250814`
fn extract_filename_datetime_to_unix(stem: &str) -> Option<i64> {
    let bytes = stem.as_bytes();
    for start in 0..bytes.len() {
        let Some(&b) = bytes.get(start) else {
            continue;
        };
        if !b.is_ascii_digit() {
            continue;
        }
        if start > 0 && bytes.get(start - 1).is_some_and(u8::is_ascii_digit) {
            continue;
        }
        let rest = stem.get(start..)?;
        if let Some(ndt) = try_parse_separated_date(rest).or_else(|| try_parse_compact_date(rest)) {
            return naive_to_local_unix(ndt);
        }
    }
    None
}

fn try_parse_separated_date(s: &str) -> Option<NaiveDateTime> {
    // Expects YYYY<sep>MM<sep>DD where sep in {'-', '_', '.'}
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let sep = *b.get(4)?;
    if !matches!(sep, b'-' | b'_' | b'.') || b.get(7) != Some(&sep) {
        return None;
    }
    let y: i32 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    if !(1970..=2100).contains(&y) {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(y, mo, d)?;
    let tail = s.get(10..).unwrap_or("");
    let time = try_parse_trailing_time(tail).unwrap_or(NaiveTime::MIN);
    Some(date.and_time(time))
}

fn try_parse_compact_date(s: &str) -> Option<NaiveDateTime> {
    let b = s.as_bytes();
    if b.len() < 8 || !b.get(0..8)?.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let y: i32 = s.get(0..4)?.parse().ok()?;
    let mo: u32 = s.get(4..6)?.parse().ok()?;
    let d: u32 = s.get(6..8)?.parse().ok()?;
    if !(1970..=2100).contains(&y) {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(y, mo, d)?;
    let tail = s.get(8..).unwrap_or("");
    let time = try_parse_trailing_time(tail).unwrap_or(NaiveTime::MIN);
    Some(date.and_time(time))
}

fn try_parse_trailing_time(tail: &str) -> Option<NaiveTime> {
    let trimmed = tail.trim_start_matches([' ', '_', '-', 'T', 't']);
    let b = trimmed.as_bytes();
    // Separated HH-MM-SS or HH:MM:SS or HH.MM.SS
    if b.len() >= 8 && matches!(b.get(2), Some(b'-' | b':' | b'.' | b'_')) && b.get(5) == b.get(2) {
        let hh: u32 = trimmed.get(0..2)?.parse().ok()?;
        let mm: u32 = trimmed.get(3..5)?.parse().ok()?;
        let ss: u32 = trimmed.get(6..8)?.parse().ok()?;
        return NaiveTime::from_hms_opt(hh, mm, ss);
    }
    // Compact HHMMSS
    if b.len() >= 6 && b.get(0..6)?.iter().all(u8::is_ascii_digit) {
        let hh: u32 = trimmed.get(0..2)?.parse().ok()?;
        let mm: u32 = trimmed.get(2..4)?.parse().ok()?;
        let ss: u32 = trimmed.get(4..6)?.parse().ok()?;
        return NaiveTime::from_hms_opt(hh, mm, ss);
    }
    None
}

fn naive_to_local_unix(ndt: NaiveDateTime) -> Option<i64> {
    Local
        .from_local_datetime(&ndt)
        .earliest()
        .or_else(|| Local.from_local_datetime(&ndt).latest())
        .map(|dt| dt.timestamp())
}
