//! Pre-compiled Advanced Renamer compatible tag engine (`<Tag>` and `<Tag:param1:param2>`).
//!
//! Templates are parsed ONCE during pipeline compilation into `TagTemplate`,
//! enabling zero-reparse, low-allocation rendering across 50,000+ files.

use crate::core::collision::is_illegal_filename_char;
use crate::core::csv_io::CsvTable;
use crate::core::metadata::LazyMeta;
use crate::core::model::{DirPool, FileEntry};
use chrono::{DateTime, Datelike, Local, TimeZone, Timelike};
use std::fmt;

/// Tracks which expensive or optional data sources a compiled pipeline actually needs.
#[expect(
    clippy::struct_excessive_bools,
    reason = "compact lazy-loading requirement flags checked during batch preview"
)]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TagRequirements {
    pub needs_exif: bool,
    pub needs_audio: bool,
    pub needs_time: bool,
    pub needs_hash: bool,
    pub needs_now: bool,
    pub needs_csv: bool,
}

impl TagRequirements {
    pub fn merge(&mut self, other: Self) {
        self.needs_exif |= other.needs_exif;
        self.needs_audio |= other.needs_audio;
        self.needs_time |= other.needs_time;
        self.needs_hash |= other.needs_hash;
        self.needs_now |= other.needs_now;
        self.needs_csv |= other.needs_csv;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeSource {
    Modified,
    Created,
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeUnit {
    Bytes,
    Kb,
    Mb,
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
    DecNr {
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
    RWord {
        index: usize,
    },
    Substr {
        pos: isize,
        len: usize,
    },
    FileSize(SizeUnit),
    ChecksumSha256 {
        len: usize,
    },
    RandDigits {
        len: usize,
        salt: u64,
    },
    RandAlpha {
        len: usize,
        uppercase: bool,
        salt: u64,
    },
    CsvCol {
        col: usize,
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
    ImgHour,
    ImgMin,
    ImgSec,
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
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let mut parts = Vec::new();
        let mut req = TagRequirements::default();
        let mut cursor = 0usize;
        let mut lit_start = 0usize;
        let mut tag_ordinal = 0u64;

        while let Some(rel_open) = input.get(cursor..).and_then(|s| s.find('<')) {
            let open_idx = cursor + rel_open;
            let Some(rel_end) = input.get(open_idx + 1..).and_then(|s| s.find('>')) else {
                break;
            };
            let close_idx = open_idx + 1 + rel_end;
            let inner = input.get(open_idx + 1..close_idx).unwrap_or("");

            if let Some((part, part_req)) = parse_tag_inner(inner, tag_ordinal) {
                if open_idx > lit_start
                    && let Some(lit) = input.get(lit_start..open_idx)
                {
                    parts.push(TemplatePart::Literal(lit.into()));
                }
                req.merge(part_req);
                parts.push(part);
                tag_ordinal = tag_ordinal.wrapping_add(1);
                cursor = close_idx + 1;
                lit_start = cursor;
            } else {
                cursor = open_idx + 1;
            }
        }

        if lit_start < input.len()
            && let Some(tail) = input.get(lit_start..)
        {
            parts.push(TemplatePart::Literal(tail.into()));
        }

        Self {
            parts,
            requirements: req,
        }
    }

    #[inline]
    #[must_use]
    pub fn requirements(&self) -> TagRequirements {
        self.requirements
    }

    #[inline]
    #[must_use]
    pub fn has_tags(&self) -> bool {
        self.parts
            .iter()
            .any(|p| !matches!(p, TemplatePart::Literal(_)))
    }

    /// Evaluates the template directly into `out` without intermediate `String` allocations.
    pub fn render_into(&self, ctx: &TagContext<'_>, out: &mut String) {
        for part in &self.parts {
            render_part(part, ctx, out);
        }
    }

    /// Safely renders a Dynamic Output Folder path template into `out`.
    ///
    /// Literal parts preserve path separators (`\` / `/`) and drive prefixes (`D:\`),
    /// whereas every dynamically expanded tag value is sanitized against illegal path characters
    /// and `..` traversal so metadata values can never escape the base target directory.
    pub fn render_target_dir_into(&self, ctx: &TagContext<'_>, out: &mut String) {
        let mut raw = String::with_capacity(64);
        let mut tag_buf = String::with_capacity(32);

        for part in &self.parts {
            if let TemplatePart::Literal(s) = part {
                raw.push_str(s);
            } else {
                tag_buf.clear();
                render_part(part, ctx, &mut tag_buf);
                push_sanitized_dir_segment(&tag_buf, &mut raw);
            }
        }
        normalize_dynamic_dir_path(&raw, out);
    }
}

fn push_sanitized_dir_segment(segment: &str, out: &mut String) {
    let mut cleaned = String::with_capacity(segment.len());
    for ch in segment.chars() {
        if is_illegal_filename_char(ch) {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    while cleaned.contains("..") {
        cleaned = cleaned.replace("..", "_");
    }
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." {
        return;
    }
    out.push_str(trimmed);
}

fn normalize_dynamic_dir_path(raw: &str, out: &mut String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let unc = trimmed.starts_with(r"\\");
    let sep = std::path::MAIN_SEPARATOR;
    if unc {
        out.push(sep);
        out.push(sep);
    }
    let body = if unc {
        trimmed.trim_start_matches(['\\', '/'])
    } else {
        trimmed
    };
    let mut first = true;
    for comp in body.split(['\\', '/']) {
        let seg = comp.trim();
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        if !first {
            out.push(sep);
        }
        out.push_str(seg);
        first = false;
    }
    if trimmed.starts_with('/') && !unc && !out.starts_with('/') {
        out.insert(0, '/');
    }
}

fn render_part(part: &TemplatePart, ctx: &TagContext<'_>, out: &mut String) {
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
            let idx = i64::try_from(seq_index(ctx, *reset_per_dir)).unwrap_or(i64::MAX);
            let val = start.saturating_add(step.saturating_mul(idx));
            push_padded_i64(val, *pad, out);
        }
        TemplatePart::DecNr {
            start,
            step,
            pad,
            reset_per_dir,
        } => {
            let idx = i64::try_from(seq_index(ctx, *reset_per_dir)).unwrap_or(i64::MAX);
            let val = start.saturating_sub(step.saturating_mul(idx));
            push_padded_i64(val, *pad, out);
        }
        TemplatePart::IncAlpha {
            start_index,
            step,
            uppercase,
            reset_per_dir,
        } => {
            let idx = seq_index(ctx, *reset_per_dir);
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
        TemplatePart::RWord { index } => {
            if let Some(word) = nth_word_rev(ctx.current_stem, *index) {
                out.push_str(word);
            }
        }
        TemplatePart::Substr { pos, len } => push_substr(ctx.current_stem, *pos, *len, out),
        other => render_extended_part(other, ctx, out),
    }
}

fn render_extended_part(part: &TemplatePart, ctx: &TagContext<'_>, out: &mut String) {
    match part {
        TemplatePart::FileSize(unit) => render_file_size(ctx.entry.size, *unit, out),
        TemplatePart::ChecksumSha256 { len } => {
            if let Some(hex) = ctx.meta.and_then(|m| m.sha256_hex.as_deref()) {
                let take = (*len).clamp(1, hex.len());
                if let Some(slice) = hex.get(..take) {
                    out.push_str(slice);
                }
            }
        }
        TemplatePart::RandDigits { len, salt } => {
            push_rand_chars(ctx.rand_seed, ctx.entry.id, *salt, *len, b"0123456789", out);
        }
        TemplatePart::RandAlpha {
            len,
            uppercase,
            salt,
        } => {
            let alphabet: &[u8] = if *uppercase {
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"
            } else {
                b"abcdefghijklmnopqrstuvwxyz"
            };
            push_rand_chars(ctx.rand_seed, ctx.entry.id, *salt, *len, alphabet, out);
        }
        TemplatePart::CsvCol { col } => {
            if let Some(cell) = ctx
                .csv_table
                .and_then(|t| t.lookup_cell(ctx.entry, ctx.global_seq_index, *col))
            {
                out.push_str(cell);
            }
        }
        TemplatePart::Year(_)
        | TemplatePart::Month(_)
        | TemplatePart::Day(_)
        | TemplatePart::Hour(_)
        | TemplatePart::Min(_)
        | TemplatePart::Sec(_) => render_time_part(part, ctx, out),
        _ => render_meta_part(part, ctx.meta, out),
    }
}

fn render_file_size(bytes: u64, unit: SizeUnit, out: &mut String) {
    let val = match unit {
        SizeUnit::Bytes => bytes,
        SizeUnit::Kb => bytes / 1024,
        SizeUnit::Mb => bytes / (1024 * 1024),
    };
    append_fmt(out, format_args!("{val}"));
}

fn push_rand_chars(
    seed: u64,
    entry_id: u32,
    salt: u64,
    len: usize,
    alphabet: &[u8],
    out: &mut String,
) {
    if alphabet.is_empty() || len == 0 {
        return;
    }
    let mut state = seed
        ^ u64::from(entry_id).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ salt.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let modulo = u64::try_from(alphabet.len()).unwrap_or(1);
    for _ in 0..len {
        state = splitmix64_next(&mut state);
        let idx = usize::try_from(state % modulo).unwrap_or(0);
        if let Some(&b) = alphabet.get(idx) {
            out.push(char::from(b));
        }
    }
}

#[inline]
fn splitmix64_next(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn render_time_part(part: &TemplatePart, ctx: &TagContext<'_>, out: &mut String) {
    match *part {
        TemplatePart::Year(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:04}", dt.year()));
            }
        }
        TemplatePart::Month(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:02}", dt.month()));
            }
        }
        TemplatePart::Day(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:02}", dt.day()));
            }
        }
        TemplatePart::Hour(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:02}", dt.hour()));
            }
        }
        TemplatePart::Min(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:02}", dt.minute()));
            }
        }
        TemplatePart::Sec(src) => {
            if let Some(dt) = ctx.datetime(src) {
                append_fmt(out, format_args!("{:02}", dt.second()));
            }
        }
        _ => {}
    }
}

fn render_meta_part(part: &TemplatePart, meta: Option<&LazyMeta>, out: &mut String) {
    let Some(m) = meta else {
        return;
    };
    match part {
        TemplatePart::ImgYear => {
            if let Some(y) = m.img_year {
                append_fmt(out, format_args!("{y:04}"));
            }
        }
        TemplatePart::ImgMonth => {
            if let Some(mo) = m.img_month {
                append_fmt(out, format_args!("{mo:02}"));
            }
        }
        TemplatePart::ImgDay => {
            if let Some(d) = m.img_day {
                append_fmt(out, format_args!("{d:02}"));
            }
        }
        TemplatePart::ImgHour => {
            if let Some(h) = m.img_hour {
                append_fmt(out, format_args!("{h:02}"));
            }
        }
        TemplatePart::ImgMin => {
            if let Some(mi) = m.img_min {
                append_fmt(out, format_args!("{mi:02}"));
            }
        }
        TemplatePart::ImgSec => {
            if let Some(s) = m.img_sec {
                append_fmt(out, format_args!("{s:02}"));
            }
        }
        TemplatePart::ImgCameraMake => {
            if let Some(s) = m.img_camera_make.as_deref() {
                out.push_str(s);
            }
        }
        TemplatePart::ImgCameraModel => {
            if let Some(s) = m.img_camera_model.as_deref() {
                out.push_str(s);
            }
        }
        other => render_audio_meta_part(other, m, out),
    }
}

fn render_audio_meta_part(part: &TemplatePart, m: &LazyMeta, out: &mut String) {
    match part {
        TemplatePart::AudioArtist => {
            if let Some(s) = m.audio_artist.as_deref() {
                out.push_str(s);
            }
        }
        TemplatePart::AudioTitle => {
            if let Some(s) = m.audio_title.as_deref() {
                out.push_str(s);
            }
        }
        TemplatePart::AudioAlbum => {
            if let Some(s) = m.audio_album.as_deref() {
                out.push_str(s);
            }
        }
        TemplatePart::AudioTrack => {
            if let Some(t) = m.audio_track {
                append_fmt(out, format_args!("{t:02}"));
            }
        }
        _ => {}
    }
}

#[inline]
fn seq_index(ctx: &TagContext<'_>, reset_per_dir: bool) -> usize {
    if reset_per_dir {
        ctx.dir_seq_index
    } else {
        ctx.global_seq_index
    }
}

pub(crate) fn push_padded_i64(val: i64, pad: usize, out: &mut String) {
    if pad > 1 {
        if val < 0 {
            append_fmt(
                out,
                format_args!("-{:0width$}", val.unsigned_abs(), width = pad),
            );
        } else {
            append_fmt(out, format_args!("{val:0pad$}"));
        }
    } else {
        append_fmt(out, format_args!("{val}"));
    }
}

#[inline]
pub(crate) fn append_fmt(out: &mut String, args: fmt::Arguments<'_>) {
    // `fmt::Write` for `String` is infallible.
    if fmt::Write::write_fmt(out, args).is_err() {
        debug_assert!(false, "fmt::Write on String is infallible");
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
    pub now_dt: Option<DateTime<Local>>,
    pub csv_table: Option<&'a CsvTable>,
    pub rand_seed: u64,
}

impl TagContext<'_> {
    #[inline]
    fn datetime(&self, src: TimeSource) -> Option<DateTime<Local>> {
        match src {
            TimeSource::Modified => self.modified_dt,
            TimeSource::Created => self.created_dt,
            TimeSource::Now => self.now_dt,
        }
    }
}

/// Converts a Unix timestamp in seconds to `DateTime<Local>`.
#[inline]
#[must_use]
pub fn unix_secs_to_local(secs: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(secs, 0).single()
}

fn parse_tag_inner(inner: &str, ordinal: u64) -> Option<(TemplatePart, TagRequirements)> {
    let mut segs = inner.split(':');
    let raw_name = segs.next()?.trim();
    if raw_name.is_empty() {
        return None;
    }
    let name = raw_name.to_ascii_lowercase();
    let params: Vec<&str> = segs.map(str::trim).collect();

    if let Some(res) = parse_time_or_meta_tag(&name, &params) {
        return Some(res);
    }
    if let Some(res) = parse_extended_tag(&name, &params, ordinal) {
        return Some(res);
    }
    let part = parse_basic_tag(&name, &params)?;
    Some((part, TagRequirements::default()))
}

fn parse_basic_tag(name: &str, params: &[&str]) -> Option<TemplatePart> {
    match name {
        "name" => Some(TemplatePart::Name),
        "ext" => Some(TemplatePart::Ext),
        "inc nr" | "inc nrdir" => Some(parse_inc_nr_tag(name, params)),
        "dec nr" | "dec nrdir" => Some(parse_dec_nr_tag(name, params)),
        "inc alpha" | "inc alphadir" => Some(parse_inc_alpha_tag(name, params)),
        "dirname" => Some(TemplatePart::DirName {
            level: parse_positive_usize(params.first()),
        }),
        "word" => Some(TemplatePart::Word {
            index: parse_positive_usize(params.first()),
        }),
        "rword" => Some(TemplatePart::RWord {
            index: parse_positive_usize(params.first()),
        }),
        "substr" => Some(TemplatePart::Substr {
            pos: params.first().and_then(|s| s.parse().ok()).unwrap_or(1),
            len: params
                .get(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(usize::MAX),
        }),
        _ => None,
    }
}

fn parse_extended_tag(
    name: &str,
    params: &[&str],
    ordinal: u64,
) -> Option<(TemplatePart, TagRequirements)> {
    let mut req = TagRequirements::default();
    let part = match name {
        "filesize" => TemplatePart::FileSize(parse_size_unit(params.first())),
        "checksum" | "hash" | "sha256" => {
            req.needs_hash = true;
            TemplatePart::ChecksumSha256 {
                len: parse_hash_len(name, params),
            }
        }
        "rand" => TemplatePart::RandDigits {
            len: params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(6)
                .clamp(1, 32),
            salt: ordinal,
        },
        "randalpha" => TemplatePart::RandAlpha {
            len: params
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(6)
                .clamp(1, 32),
            uppercase: !params
                .get(1)
                .is_some_and(|p| p.eq_ignore_ascii_case("lower") || p.eq_ignore_ascii_case("l")),
            salt: ordinal,
        },
        "csv" => {
            req.needs_csv = true;
            TemplatePart::CsvCol {
                col: parse_positive_usize(params.first()),
            }
        }
        _ => return None,
    };
    Some((part, req))
}

fn parse_size_unit(param: Option<&&str>) -> SizeUnit {
    match param.map(|s| s.to_ascii_lowercase()).as_deref() {
        Some("kb" | "k") => SizeUnit::Kb,
        Some("mb" | "m") => SizeUnit::Mb,
        _ => SizeUnit::Bytes,
    }
}

fn parse_hash_len(name: &str, params: &[&str]) -> usize {
    let raw = if name == "sha256" {
        params.first()
    } else if params
        .first()
        .is_some_and(|p| p.eq_ignore_ascii_case("sha256"))
    {
        params.get(1)
    } else {
        params.first()
    };
    raw.and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(64)
        .clamp(1, 64)
}

fn parse_inc_nr_tag(name: &str, params: &[&str]) -> TemplatePart {
    TemplatePart::IncNr {
        start: params.first().and_then(|s| s.parse().ok()).unwrap_or(1),
        step: params.get(1).and_then(|s| s.parse().ok()).unwrap_or(1),
        pad: params.get(2).and_then(|s| s.parse().ok()).unwrap_or(1),
        reset_per_dir: name == "inc nrdir" || is_dir_reset_flag(params.get(3)),
    }
}

fn parse_dec_nr_tag(name: &str, params: &[&str]) -> TemplatePart {
    TemplatePart::DecNr {
        start: params.first().and_then(|s| s.parse().ok()).unwrap_or(100),
        step: params.get(1).and_then(|s| s.parse().ok()).unwrap_or(1),
        pad: params.get(2).and_then(|s| s.parse().ok()).unwrap_or(1),
        reset_per_dir: name == "dec nrdir" || is_dir_reset_flag(params.get(3)),
    }
}

fn parse_inc_alpha_tag(name: &str, params: &[&str]) -> TemplatePart {
    let (start_index, uppercase) = params
        .first()
        .and_then(|s| parse_alpha_seed(s))
        .unwrap_or((0, false));
    TemplatePart::IncAlpha {
        start_index,
        step: parse_positive_usize(params.get(1)),
        uppercase,
        reset_per_dir: name == "inc alphadir" || is_dir_reset_flag(params.get(2)),
    }
}

fn parse_positive_usize(param: Option<&&str>) -> usize {
    param
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&v| v > 0)
        .unwrap_or(1)
}

fn is_dir_reset_flag(param: Option<&&str>) -> bool {
    param.is_some_and(|s| s.eq_ignore_ascii_case("dir") || s.eq_ignore_ascii_case("true"))
}

fn parse_time_or_meta_tag(name: &str, params: &[&str]) -> Option<(TemplatePart, TagRequirements)> {
    let src = resolve_time_source(name, params);
    let mut req = TagRequirements::default();
    let part = match name {
        "year" | "year modified" | "year created" | "now year" => TemplatePart::Year(src),
        "month" | "month modified" | "month created" | "now month" => TemplatePart::Month(src),
        "day" | "day modified" | "day created" | "now day" => TemplatePart::Day(src),
        "hour" | "hour modified" | "hour created" | "now hour" => TemplatePart::Hour(src),
        "min" | "min modified" | "min created" | "now min" => TemplatePart::Min(src),
        "sec" | "sec modified" | "sec created" | "now sec" => TemplatePart::Sec(src),
        _ => return parse_media_meta_tag(name),
    };
    if src == TimeSource::Now {
        req.needs_now = true;
    } else {
        req.needs_time = true;
    }
    Some((part, req))
}

fn parse_media_meta_tag(name: &str) -> Option<(TemplatePart, TagRequirements)> {
    let mut req = TagRequirements::default();
    let part = match name {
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
        "img hour" => {
            req.needs_exif = true;
            TemplatePart::ImgHour
        }
        "img min" => {
            req.needs_exif = true;
            TemplatePart::ImgMin
        }
        "img sec" => {
            req.needs_exif = true;
            TemplatePart::ImgSec
        }
        "img cameramake" => {
            req.needs_exif = true;
            TemplatePart::ImgCameraMake
        }
        "img cameramodel" => {
            req.needs_exif = true;
            TemplatePart::ImgCameraModel
        }
        _ => return parse_audio_meta_tag(name),
    };
    Some((part, req))
}

fn parse_audio_meta_tag(name: &str) -> Option<(TemplatePart, TagRequirements)> {
    let part = match name {
        "audio artist" => TemplatePart::AudioArtist,
        "audio title" => TemplatePart::AudioTitle,
        "audio album" => TemplatePart::AudioAlbum,
        "audio track" => TemplatePart::AudioTrack,
        _ => return None,
    };
    let req = TagRequirements {
        needs_audio: true,
        ..TagRequirements::default()
    };
    Some((part, req))
}

fn resolve_time_source(name: &str, params: &[&str]) -> TimeSource {
    if name.starts_with("now ")
        || params
            .first()
            .is_some_and(|p| p.eq_ignore_ascii_case("now"))
    {
        TimeSource::Now
    } else if name.ends_with("created")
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
    let uppercase = trimmed
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_uppercase());
    let mut acc: usize = 0;
    for b in trimmed.bytes() {
        let digit = usize::from(b.to_ascii_lowercase() - b'a') + 1;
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
        let rem = u8::try_from(n % 26).unwrap_or(0);
        if let Some(slot) = buf.get_mut(len) {
            *slot = base + rem;
            len += 1;
        }
        if n < 26 {
            break;
        }
        n = n / 26 - 1;
    }

    if let Some(written) = buf.get(..len) {
        for &b in written.iter().rev() {
            out.push(char::from(b));
        }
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

fn nth_word_rev(stem: &str, one_based: usize) -> Option<&str> {
    stem.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .rev()
        .nth(one_based.saturating_sub(1))
}

fn push_substr(stem: &str, pos: isize, len: usize, out: &mut String) {
    if len == 0 || stem.is_empty() {
        return;
    }
    let total_chars = stem.chars().count();
    let start_char = match pos.cmp(&0) {
        std::cmp::Ordering::Greater => usize::try_from(pos - 1).unwrap_or(0),
        std::cmp::Ordering::Less => total_chars.saturating_sub(pos.unsigned_abs()),
        std::cmp::Ordering::Equal => 0,
    };

    if start_char >= total_chars {
        return;
    }

    out.extend(stem.chars().skip(start_char).take(len));
}
