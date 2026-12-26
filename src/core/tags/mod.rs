//! Pre-compiled Advanced Renamer compatible tag engine (`<Tag>` and `<Tag:param1:param2>`).
//!
//! Templates are parsed ONCE during pipeline compilation into `TagTemplate`,
//! enabling zero-reparse, low-allocation rendering across 50,000+ files.

mod parser;
mod render;
mod target_dir;

use crate::core::csv_io::CsvTable;
use crate::core::metadata::LazyMeta;
use crate::core::model::{DirPool, FileEntry};
use chrono::{DateTime, Local, TimeZone};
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
pub(super) enum TimeSource {
    Modified,
    Created,
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimeField {
    Year,
    Month,
    Day,
    Hour,
    Min,
    Sec,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImgMetaField {
    Year,
    Month,
    Day,
    Hour,
    Min,
    Sec,
    CameraMake,
    CameraModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AudioMetaField {
    Artist,
    Title,
    Album,
    Track,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SizeUnit {
    Bytes,
    Kb,
    Mb,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TemplatePart {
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
    Time(TimeField, TimeSource),
    ImgMeta(ImgMetaField),
    AudioMeta(AudioMetaField),
}

/// Pre-compiled tag template ready for fast evaluation.
#[derive(Debug, Clone)]
pub struct TagTemplate {
    pub(super) parts: Vec<TemplatePart>,
    pub(super) requirements: TagRequirements,
}

impl TagTemplate {
    /// Compiles an Advanced Renamer style tag pattern into AST parts.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        parser::parse_template(input)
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
            render::render_part(part, ctx, out);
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
        self.render_target_dir_with_bufs(ctx, &mut raw, &mut tag_buf, out);
    }

    /// Reuses caller-owned scratch buffers when rendering Dynamic Output Folder paths in a hot loop.
    pub(crate) fn render_target_dir_with_bufs(
        &self,
        ctx: &TagContext<'_>,
        raw: &mut String,
        tag_buf: &mut String,
        out: &mut String,
    ) {
        target_dir::render_target_dir_with_bufs(&self.parts, ctx, raw, tag_buf, out);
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
    pub(super) fn datetime(&self, src: TimeSource) -> Option<DateTime<Local>> {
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
