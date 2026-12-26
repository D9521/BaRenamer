//! Tag AST rendering kernels (zero-reparse evaluation into caller-owned `String` buffers).

use super::{
    AudioMetaField, ImgMetaField, SizeUnit, TagContext, TemplatePart, TimeField, TimeSource,
    append_fmt, push_padded_i64,
};
use crate::core::metadata::LazyMeta;
use crate::core::util::splitmix64;
use chrono::{Datelike, Timelike};

pub(super) fn render_part(part: &TemplatePart, ctx: &TagContext<'_>, out: &mut String) {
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
            push_padded_i64(start.saturating_add(step.saturating_mul(idx)), *pad, out);
        }
        TemplatePart::DecNr {
            start,
            step,
            pad,
            reset_per_dir,
        } => {
            let idx = i64::try_from(seq_index(ctx, *reset_per_dir)).unwrap_or(i64::MAX);
            push_padded_i64(start.saturating_sub(step.saturating_mul(idx)), *pad, out);
        }
        TemplatePart::IncAlpha {
            start_index,
            step,
            uppercase,
            reset_per_dir,
        } => {
            let n = start_index.saturating_add(step.saturating_mul(seq_index(ctx, *reset_per_dir)));
            push_alpha_seq(n, *uppercase, out);
        }
        TemplatePart::DirName { level } => render_dir_name(ctx, *level, out),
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
        TemplatePart::FileSize(unit) => render_file_size(ctx.entry.size, *unit, out),
        TemplatePart::ChecksumSha256 { len } => render_checksum(ctx.meta, *len, out),
        TemplatePart::RandDigits { len, salt } => {
            push_rand_chars(ctx.rand_seed, ctx.entry.id, *salt, *len, b"0123456789", out);
        }
        TemplatePart::RandAlpha {
            len,
            uppercase,
            salt,
        } => render_rand_alpha(ctx, *len, *uppercase, *salt, out),
        TemplatePart::CsvCol { col } => render_csv_col(ctx, *col, out),
        TemplatePart::Time(field, src) => render_time_part(*field, *src, ctx, out),
        TemplatePart::ImgMeta(field) => render_img_meta_part(*field, ctx.meta, out),
        TemplatePart::AudioMeta(field) => render_audio_meta_part(*field, ctx.meta, out),
    }
}

fn render_dir_name(ctx: &TagContext<'_>, level: usize, out: &mut String) {
    if let Some(dir) = ctx.dirs.get(ctx.entry.dir_id)
        && let Some(name) = nth_parent_name(dir, level)
    {
        out.push_str(name);
    }
}

fn render_checksum(meta: Option<&LazyMeta>, len: usize, out: &mut String) {
    let Some(hex) = meta.and_then(|m| m.sha256_hex.as_deref()) else {
        return;
    };
    let take = len.clamp(1, hex.len());
    if let Some(slice) = hex.get(..take) {
        out.push_str(slice);
    }
}

fn render_rand_alpha(
    ctx: &TagContext<'_>,
    len: usize,
    uppercase: bool,
    salt: u64,
    out: &mut String,
) {
    let alphabet: &[u8] = if uppercase {
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZ"
    } else {
        b"abcdefghijklmnopqrstuvwxyz"
    };
    push_rand_chars(ctx.rand_seed, ctx.entry.id, salt, len, alphabet, out);
}

fn render_csv_col(ctx: &TagContext<'_>, col: usize, out: &mut String) {
    if let Some(cell) = ctx
        .csv_table
        .and_then(|t| t.lookup_cell(ctx.entry, ctx.global_seq_index, col))
    {
        out.push_str(cell);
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
        state = splitmix64(state);
        let idx = usize::try_from(state % modulo).unwrap_or(0);
        if let Some(&b) = alphabet.get(idx) {
            out.push(char::from(b));
        }
    }
}

fn render_time_part(field: TimeField, src: TimeSource, ctx: &TagContext<'_>, out: &mut String) {
    let Some(dt) = ctx.datetime(src) else {
        return;
    };
    match field {
        TimeField::Year => append_fmt(out, format_args!("{:04}", dt.year())),
        TimeField::Month => append_fmt(out, format_args!("{:02}", dt.month())),
        TimeField::Day => append_fmt(out, format_args!("{:02}", dt.day())),
        TimeField::Hour => append_fmt(out, format_args!("{:02}", dt.hour())),
        TimeField::Min => append_fmt(out, format_args!("{:02}", dt.minute())),
        TimeField::Sec => append_fmt(out, format_args!("{:02}", dt.second())),
    }
}

fn render_img_meta_part(field: ImgMetaField, meta: Option<&LazyMeta>, out: &mut String) {
    let Some(m) = meta else {
        return;
    };
    match field {
        ImgMetaField::Year => {
            if let Some(y) = m.img_year {
                append_fmt(out, format_args!("{y:04}"));
            }
        }
        ImgMetaField::Month => {
            if let Some(mo) = m.img_month {
                append_fmt(out, format_args!("{mo:02}"));
            }
        }
        ImgMetaField::Day => {
            if let Some(d) = m.img_day {
                append_fmt(out, format_args!("{d:02}"));
            }
        }
        ImgMetaField::Hour => {
            if let Some(h) = m.img_hour {
                append_fmt(out, format_args!("{h:02}"));
            }
        }
        ImgMetaField::Min => {
            if let Some(mi) = m.img_min {
                append_fmt(out, format_args!("{mi:02}"));
            }
        }
        ImgMetaField::Sec => {
            if let Some(s) = m.img_sec {
                append_fmt(out, format_args!("{s:02}"));
            }
        }
        ImgMetaField::CameraMake => {
            if let Some(s) = m.img_camera_make.as_deref() {
                out.push_str(s);
            }
        }
        ImgMetaField::CameraModel => {
            if let Some(s) = m.img_camera_model.as_deref() {
                out.push_str(s);
            }
        }
    }
}

fn render_audio_meta_part(field: AudioMetaField, meta: Option<&LazyMeta>, out: &mut String) {
    let Some(m) = meta else {
        return;
    };
    match field {
        AudioMetaField::Artist => {
            if let Some(s) = m.audio_artist.as_deref() {
                out.push_str(s);
            }
        }
        AudioMetaField::Title => {
            if let Some(s) = m.audio_title.as_deref() {
                out.push_str(s);
            }
        }
        AudioMetaField::Album => {
            if let Some(s) = m.audio_album.as_deref() {
                out.push_str(s);
            }
        }
        AudioMetaField::Track => {
            if let Some(t) = m.audio_track {
                append_fmt(out, format_args!("{t:02}"));
            }
        }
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
