//! Pre-compiled Advanced Renamer compatible tag engine (`<Tag>` and `<Tag:param1:param2>`).
//!
//! Templates are parsed ONCE during pipeline compilation into `TagTemplate`,
//! enabling zero-reparse, low-allocation rendering across 50,000+ files.

use crate::core::metadata::LazyMeta;
use crate::core::model::{DirPool, FileEntry};
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};
use std::fmt::Write as _;

/// Tracks which expensive or optional data sources a compiled pipeline actually needs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TagRequirements {
    pub needs_exif: bool,
    pub needs_audio: bool,
    pub needs_time: bool,
}

impl TagRequirements {
    pub fn merge(&mut self, other: Self) {
        self.needs_exif |= other.needs_exif;
        self.needs_audio |= other.needs_audio;
        self.needs_time |= other.needs_time;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSource {
    Modified,
    Created,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TemplatePart {
    Literal(Box<str>),
    Name,
    Ext,
    IncNr {
        start: i64,
        step: i64,
        pad: usize,
        reset_per_dir: bool,
    },
    IncAlpha {
        start_index: usize,
        step: usize,
        uppercase: bool,
        reset_per_dir: bool,
    },
    DirName {
        level: usize,
    },
    Word {
        index: usize,
    },
    Substr {
        pos: isize,
        len: usize,
    },
    Year(TimeSource),
    Month(TimeSource),
    Day(TimeSource),
    Hour(TimeSource),
    Min(TimeSource),
    Sec(TimeSource),
    ImgYear,
    ImgMonth,
    ImgDay,
    ImgCameraMake,
    ImgCameraModel,
    AudioArtist,
    AudioTitle,
    AudioAlbum,
    AudioTrack,
}

/// Pre-compiled tag template ready for fast evaluation.
#[derive(Debug, Clone)]
pub struct TagTemplate {
    parts: Vec<TemplatePart>,
    requirements: TagRequirements,
}

impl TagTemplate {
    /// Compiles an Advanced Renamer style tag pattern into AST parts.
    pub fn parse(input: &str) -> Self {
        let mut parts = Vec::new();
        let mut req = TagRequirements::default();
        let bytes = input.as_bytes();
        let mut cursor = 0usize;
        let mut lit_start = 0usize;

        while cursor < bytes.len() {
            if bytes[cursor] == b'<'
                && let Some(rel_end) = input[cursor + 1..].find('>')
            {
                let close_idx = cursor + 1 + rel_end;
                let inner = &input[cursor + 1..close_idx];
                if let Some((part, part_req)) = parse_tag_inner(inner) {
                    if cursor > lit_start {
                        parts.push(TemplatePart::Literal(input[lit_start..cursor].into()));
                    }
                    req.merge(part_req);
                    parts.push(part);
                    cursor = close_idx + 1;
                    lit_start = cursor;
                    continue;
                }
            }
            cursor += 1;
        }

        if lit_start < input.len() {
            parts.push(TemplatePart::Literal(input[lit_start..].into()));
        }

        Self {
            parts,
            requirements: req,
        }
    }

    #[inline]
    pub fn requirements(&self) -> TagRequirements {
        self.requirements
    }

    #[inline]
    pub fn has_tags(&self) -> bool {
        self.parts
            .iter()
            .any(|p| !matches!(p, TemplatePart::Literal(_)))
    }

    /// Evaluates the template directly into `out` without intermediate `String` allocations.
    pub fn render_into(&self, ctx: &TagContext<'_>, out: &mut String) {
        for part in &self.parts {
            match part {
                TemplatePart::Literal(s) => out.push_str(s),
                TemplatePart::Name => out.push_str(ctx.current_stem),
                TemplatePart::Ext => out.push_str(ctx.current_ext),
                TemplatePart::IncNr {
                    start,
                    step,
                    pad,
                    reset_per_dir,
                } => {
                    let idx = if *reset_per_dir {
                        ctx.dir_seq_index
                    } else {
                        ctx.global_seq_index
                    };
                    let val = *start + (*step) * (idx as i64);
                    if *pad > 1 {
                        if val < 0 {
                            let _ = write!(out, "-{:0width$}", val.unsigned_abs(), width = *pad);
                        } else {
                            let _ = write!(out, "{:0width$}", val, width = *pad);
                        }
                    } else {
                        let _ = write!(out, "{val}");
                    }
                }
                TemplatePart::IncAlpha {
                    start_index,
                    step,
                    uppercase,
                    reset_per_dir,
                } => {
                    let idx = if *reset_per_dir {
                        ctx.dir_seq_index
                    } else {
                        ctx.global_seq_index
                    };
                    let n = start_index.saturating_add(step.saturating_mul(idx));
                    push_alpha_seq(n, *uppercase, out);
                }
                TemplatePart::DirName { level } => {
                    if let Some(dir) = ctx.dirs.get(ctx.entry.dir_id)
                        && let Some(name) = nth_parent_name(dir, *level)
                    {
                        out.push_str(name);
                    }
                }
                TemplatePart::Word { index } => {
                    if let Some(word) = nth_word(ctx.current_stem, *index) {
                        out.push_str(word);
                    }
                }
                TemplatePart::Substr { pos, len } => {
                    push_substr(ctx.current_stem, *pos, *len, out);
                }
                TemplatePart::Year(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:04}", dt.year());
                    }
                }
                TemplatePart::Month(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:02}", dt.month());
                    }
                }
                TemplatePart::Day(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:02}", dt.day());
                    }
                }
                TemplatePart::Hour(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:02}", dt.hour());
                    }
                }
                TemplatePart::Min(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:02}", dt.minute());
                    }
                }
                TemplatePart::Sec(src) => {
                    if let Some(dt) = ctx.datetime(*src) {
                        let _ = write!(out, "{:02}", dt.second());
                    }
                }
                TemplatePart::ImgYear => {
                    if let Some(y) = ctx.meta.and_then(|m| m.img_year) {
                        let _ = write!(out, "{y:04}");
                    }
                }
                TemplatePart::ImgMonth => {
                    if let Some(m) = ctx.meta.and_then(|m| m.img_month) {
                        let _ = write!(out, "{m:02}");
                    }
                }
                TemplatePart::ImgDay => {
                    if let Some(d) = ctx.meta.and_then(|m| m.img_day) {
                        let _ = write!(out, "{d:02}");
                    }
                }
                TemplatePart::ImgCameraMake => {
                    if let Some(s) = ctx.meta.and_then(|m| m.img_camera_make.as_deref()) {
                        out.push_str(s);
                    }
                }
                TemplatePart::ImgCameraModel => {
                    if let Some(s) = ctx.meta.and_then(|m| m.img_camera_model.as_deref()) {
                        out.push_str(s);
                    }
                }
                TemplatePart::AudioArtist => {
                    if let Some(s) = ctx.meta.and_then(|m| m.audio_artist.as_deref()) {
                        out.push_str(s);
                    }
                }
                TemplatePart::AudioTitle => {
                    if let Some(s) = ctx.meta.and_then(|m| m.audio_title.as_deref()) {
                        out.push_str(s);
                    }
                }
                TemplatePart::AudioAlbum => {
                    if let Some(s) = ctx.meta.and_then(|m| m.audio_album.as_deref()) {
                        out.push_str(s);
                    }
                }
                TemplatePart::AudioTrack => {
                    if let Some(t) = ctx.meta.and_then(|m| m.audio_track) {
                        let _ = write!(out, "{t:02}");
                    }
                }
            }
        }
    }
}

/// Evaluation context passed per file during preview computation.
pub struct TagContext<'a> {
    pub entry: &'a FileEntry,
    pub dirs: &'a DirPool,
    pub current_stem: &'a str,
    pub current_ext: &'a str,
    pub global_seq_index: usize,
    pub dir_seq_index: usize,
    pub meta: Option<&'a LazyMeta>,
    pub modified_dt: Option<DateTime<Local>>,
    pub created_dt: Option<DateTime<Local>>,
}

impl<'a> TagContext<'a> {
    #[inline]
    fn datetime(&self, src: TimeSource) -> Option<DateTime<Local>> {
        match src {
            TimeSource::Modified => self.modified_dt,
            TimeSource::Created => self.created_dt,
        }
    }
}

/// Converts a Unix timestamp in seconds to `DateTime<Local>`.
#[inline]
pub fn unix_secs_to_local(secs: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(secs, 0).single()
}

fn parse_tag_inner(inner: &str) -> Option<(TemplatePart, TagRequirements)> {
    let mut segs = inner.split(':');
    let raw_name = segs.next()?.trim();
    if raw_name.is_empty() {
        return None;
    }
    let name = raw_name.to_ascii_lowercase();
    let params: Vec<&str> = segs.map(str::trim).collect();
    let mut req = TagRequirements::default();

    let part = match name.as_str() {
        "name" => TemplatePart::Name,
        "ext" => TemplatePart::Ext,
        "inc nr" | "inc nrdir" => {
            let start = params
                .first()
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(1);
            let step = params
                .get(1)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or(1);
            let pad = params
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1);
            let reset_per_dir = name == "inc nrdir"
                || params
                    .get(3)
                    .is_some_and(|s| s.eq_ignore_ascii_case("dir") || s.eq_ignore_ascii_case("true"));
            TemplatePart::IncNr {
                start,
                step,
                pad,
                reset_per_dir,
            }
        }
        "inc alpha" | "inc alphadir" => {
            let (start_index, uppercase) = params
                .first()
                .and_then(|s| parse_alpha_seed(s))
                .unwrap_or((0, false));
            let step = params
                .get(1)
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            let reset_per_dir = name == "inc alphadir"
                || params
                    .get(2)
                    .is_some_and(|s| s.eq_ignore_ascii_case("dir") || s.eq_ignore_ascii_case("true"));
            TemplatePart::IncAlpha {
                start_index,
                step,
                uppercase,
                reset_per_dir,
            }
        }
        "dirname" => {
            let level = params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            TemplatePart::DirName { level }
        }
        "word" => {
            let index = params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&v| v > 0)
                .unwrap_or(1);
            TemplatePart::Word { index }
        }
        "substr" => {
            let pos = params
                .first()
                .and_then(|s| s.parse::<isize>().ok())
                .unwrap_or(1);
            let len = params
                .get(1)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(usize::MAX);
            TemplatePart::Substr { pos, len }
        }
        "year" | "year modified" | "year created" => {
            req.needs_time = true;
            TemplatePart::Year(resolve_time_source(&name, &params))
        }
        "month" | "month modified" | "month created" => {
            req.needs_time = true;
            TemplatePart::Month(resolve_time_source(&name, &params))
        }
        "day" | "day modified" | "day created" => {
            req.needs_time = true;
            TemplatePart::Day(resolve_time_source(&name, &params))
        }
        "hour" | "hour modified" | "hour created" => {
            req.needs_time = true;
            TemplatePart::Hour(resolve_time_source(&name, &params))
        }
        "min" | "min modified" | "min created" => {
            req.needs_time = true;
            TemplatePart::Min(resolve_time_source(&name, &params))
        }
        "sec" | "sec modified" | "sec created" => {
            req.needs_time = true;
            TemplatePart::Sec(resolve_time_source(&name, &params))
        }
        "img year" => {
            req.needs_exif = true;
            TemplatePart::ImgYear
        }
        "img month" => {
            req.needs_exif = true;
            TemplatePart::ImgMonth
        }
        "img day" => {
            req.needs_exif = true;
            TemplatePart::ImgDay
        }
        "img cameramake" => {
            req.needs_exif = true;
            TemplatePart::ImgCameraMake
        }
        "img cameramodel" => {
            req.needs_exif = true;
            TemplatePart::ImgCameraModel
        }
        "audio artist" => {
            req.needs_audio = true;
            TemplatePart::AudioArtist
        }
        "audio title" => {
            req.needs_audio = true;
            TemplatePart::AudioTitle
        }
        "audio album" => {
            req.needs_audio = true;
            TemplatePart::AudioAlbum
        }
        "audio track" => {
            req.needs_audio = true;
            TemplatePart::AudioTrack
        }
        _ => return None,
    };

    Some((part, req))
}

fn resolve_time_source(name: &str, params: &[&str]) -> TimeSource {
    if name.ends_with("created")
        || params
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("created") || p.eq_ignore_ascii_case("c"))
    {
        TimeSource::Created
    } else {
        TimeSource::Modified
    }
}

/// Parses an alphabetical seed like `"a"` -> `(0, false)`, `"Z"` -> `(25, true)`, `"aa"` -> `(26, false)`.
fn parse_alpha_seed(seed: &str) -> Option<(usize, bool)> {
    let trimmed = seed.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let uppercase = trimmed.bytes().next().is_some_and(|b| b.is_ascii_uppercase());
    let mut acc: usize = 0;
    for b in trimmed.bytes() {
        let digit = (b.to_ascii_lowercase() - b'a') as usize + 1;
        acc = acc.checked_mul(26)?.checked_add(digit)?;
    }
    Some((acc.saturating_sub(1), uppercase))
}

/// Encodes a 0-based index into spreadsheet-style base-26 letters (`a..z`, `aa..az`, ...).
fn push_alpha_seq(mut n: usize, uppercase: bool, out: &mut String) {
    let base = if uppercase { b'A' } else { b'a' };
    let mut buf = [0u8; 16];
    let mut len = 0usize;

    loop {
        let rem = n % 26;
        buf[len] = base + rem as u8;
        len += 1;
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }

    for &b in buf[..len].iter().rev() {
        out.push(b as char);
    }
}

fn nth_parent_name(dir: &std::path::Path, level: usize) -> Option<&str> {
    let mut cur = dir;
    for _ in 1..level {
        cur = cur.parent()?;
    }
    cur.file_name().and_then(|s| s.to_str())
}

fn nth_word(stem: &str, one_based: usize) -> Option<&str> {
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .nth(one_based.saturating_sub(1))
}

fn push_substr(stem: &str, pos: isize, len: usize, out: &mut String) {
    if len == 0 || stem.is_empty() {
        return;
    }
    let total_chars = stem.chars().count();
    let start_char = if pos > 0 {
        (pos - 1) as usize
    } else if pos < 0 {
        total_chars.saturating_sub(pos.unsigned_abs())
    } else {
        0
    };

    if start_char >= total_chars {
        return;
    }

    for ch in stem.chars().skip(start_char).take(len) {
        out.push(ch);
    }
}
