//! On-demand lazy metadata loader for image EXIF and audio tags.
//!
//! Hard engineering constraint: metadata is NEVER read when files are added to the list.
//! It is only parsed and sparsely cached when the active pipeline explicitly references
//! `<Img ...>` or `<Audio ...>` tags.

use lofty::prelude::{Accessor, TaggedFileExt};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

/// Sparse cached metadata for a single file entry.
#[derive(Debug, Default, Clone)]
pub struct LazyMeta {
    pub img_year: Option<u16>,
    pub img_month: Option<u8>,
    pub img_day: Option<u8>,
    pub img_hour: Option<u8>,
    pub img_min: Option<u8>,
    pub img_sec: Option<u8>,
    pub img_camera_make: Option<Box<str>>,
    pub img_camera_model: Option<Box<str>>,
    pub audio_artist: Option<Box<str>>,
    pub audio_title: Option<Box<str>>,
    pub audio_album: Option<Box<str>>,
    pub audio_track: Option<u32>,
    pub sha256_hex: Option<Box<str>>,
    pub exif_loaded: bool,
    pub audio_loaded: bool,
    pub hash_loaded: bool,
}

/// Sparse cache keyed by `FileEntry::id`.
#[derive(Debug, Default)]
pub struct MetadataCache {
    entries: HashMap<u32, LazyMeta>,
    exif_disk_reads: usize,
    audio_disk_reads: usize,
    hash_disk_reads: usize,
}

impl MetadataCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of times EXIF headers were actually read from disk (for lazy-load verification).
    #[inline]
    #[must_use]
    pub fn exif_disk_reads(&self) -> usize {
        self.exif_disk_reads
    }

    /// Number of times audio tags were actually read from disk (for lazy-load verification).
    #[inline]
    #[must_use]
    pub fn audio_disk_reads(&self) -> usize {
        self.audio_disk_reads
    }

    /// Number of times SHA-256 checksums were computed from disk.
    #[inline]
    #[must_use]
    pub fn hash_disk_reads(&self) -> usize {
        self.hash_disk_reads
    }

    /// Returns cached metadata without triggering any disk I/O.
    #[inline]
    #[must_use]
    pub fn get_cached(&self, entry_id: u32) -> Option<&LazyMeta> {
        self.entries.get(&entry_id)
    }

    /// Inserts pre-populated metadata (useful for testing or background preload results).
    pub fn insert(&mut self, entry_id: u32, meta: LazyMeta) {
        self.entries.insert(entry_id, meta);
    }

    /// Lazily reads EXIF metadata from `path` if not yet cached for `entry_id`.
    pub fn ensure_exif(&mut self, entry_id: u32, path: &Path) -> &LazyMeta {
        let slot = self.entries.entry(entry_id).or_default();
        if !slot.exif_loaded {
            self.exif_disk_reads += 1;
            let parsed = read_exif_fields(path);
            slot.img_year = parsed.img_year;
            slot.img_month = parsed.img_month;
            slot.img_day = parsed.img_day;
            slot.img_hour = parsed.img_hour;
            slot.img_min = parsed.img_min;
            slot.img_sec = parsed.img_sec;
            slot.img_camera_make = parsed.img_camera_make;
            slot.img_camera_model = parsed.img_camera_model;
            slot.exif_loaded = true;
        }
        slot
    }

    /// Lazily reads audio metadata from `path` if not yet cached for `entry_id`.
    pub fn ensure_audio(&mut self, entry_id: u32, path: &Path) -> &LazyMeta {
        let slot = self.entries.entry(entry_id).or_default();
        if !slot.audio_loaded {
            self.audio_disk_reads += 1;
            let parsed = read_audio_fields(path);
            slot.audio_artist = parsed.audio_artist;
            slot.audio_title = parsed.audio_title;
            slot.audio_album = parsed.audio_album;
            slot.audio_track = parsed.audio_track;
            slot.audio_loaded = true;
        }
        slot
    }

    /// Lazily computes SHA-256 hex digest for `path` if not yet cached for `entry_id`.
    pub fn ensure_hash(&mut self, entry_id: u32, path: &Path) -> &LazyMeta {
        let slot = self.entries.entry(entry_id).or_default();
        if !slot.hash_loaded {
            self.hash_disk_reads += 1;
            slot.sha256_hex = compute_file_sha256_hex(path);
            slot.hash_loaded = true;
        }
        slot
    }

    /// Clears all cached metadata and frees heap allocations.
    pub fn clear_and_shrink(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.exif_disk_reads = 0;
        self.audio_disk_reads = 0;
        self.hash_disk_reads = 0;
    }
}

fn read_exif_fields(path: &Path) -> LazyMeta {
    let mut meta = LazyMeta {
        exif_loaded: true,
        ..LazyMeta::default()
    };

    let Ok(file) = File::open(path) else {
        return meta;
    };
    let mut reader = BufReader::new(file);
    let Ok(exif_data) = exif::Reader::new().read_from_container(&mut reader) else {
        return meta;
    };

    let date_field = exif_data
        .get_field(exif::Tag::DateTimeOriginal, exif::In::PRIMARY)
        .or_else(|| exif_data.get_field(exif::Tag::DateTimeDigitized, exif::In::PRIMARY))
        .or_else(|| exif_data.get_field(exif::Tag::DateTime, exif::In::PRIMARY));

    if let Some(dt) = date_field.and_then(|f| parse_exif_datetime(&f.display_value().to_string())) {
        meta.img_year = Some(dt.year);
        meta.img_month = Some(dt.month);
        meta.img_day = Some(dt.day);
        meta.img_hour = dt.hour;
        meta.img_min = dt.min;
        meta.img_sec = dt.sec;
    }

    meta.img_camera_make = exif_data
        .get_field(exif::Tag::Make, exif::In::PRIMARY)
        .and_then(|f| clean_exif_text(&f.display_value().to_string()));
    meta.img_camera_model = exif_data
        .get_field(exif::Tag::Model, exif::In::PRIMARY)
        .and_then(|f| clean_exif_text(&f.display_value().to_string()));

    meta
}

fn clean_exif_text(raw: &str) -> Option<Box<str>> {
    let cleaned = raw.trim().trim_matches('"').trim();
    (!cleaned.is_empty()).then(|| cleaned.into())
}

struct ExifDateTime {
    year: u16,
    month: u8,
    day: u8,
    hour: Option<u8>,
    min: Option<u8>,
    sec: Option<u8>,
}

/// Parses EXIF datetime strings such as `"2024-07-19 15:30:00"` or `"2024:07:19 15:30:00"`.
fn parse_exif_datetime(raw: &str) -> Option<ExifDateTime> {
    let mut tokens = raw.trim().trim_matches('"').split_whitespace();
    let date_part = tokens.next()?;
    let sep = if date_part.contains('-') { '-' } else { ':' };
    let mut parts = date_part.split(sep);
    let year: u16 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (hour, min, sec) = tokens
        .next()
        .and_then(parse_hms)
        .map_or((None, None, None), |(h, m, s)| (Some(h), Some(m), Some(s)));
    Some(ExifDateTime {
        year,
        month,
        day,
        hour,
        min,
        sec,
    })
}

fn parse_hms(raw: &str) -> Option<(u8, u8, u8)> {
    let mut parts = raw.split(':');
    let h: u8 = parts.next()?.parse().ok()?;
    let m: u8 = parts.next()?.parse().ok()?;
    let s: u8 = parts
        .next()
        .and_then(|sec| sec.split('.').next())
        .and_then(|sec| sec.parse().ok())
        .unwrap_or(0);
    if h <= 23 && m <= 59 && s <= 59 {
        Some((h, m, s))
    } else {
        None
    }
}

fn compute_file_sha256_hex(path: &Path) -> Option<Box<str>> {
    let mut file = File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024].into_boxed_slice();
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        if let Some(chunk) = buf.get(..n) {
            hasher.update(chunk);
        }
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        crate::core::tags::append_fmt(&mut hex, format_args!("{b:02x}"));
    }
    Some(hex.into_boxed_str())
}

fn read_audio_fields(path: &Path) -> LazyMeta {
    let mut meta = LazyMeta {
        audio_loaded: true,
        ..LazyMeta::default()
    };

    let Ok(tagged) = lofty::read_from_path(path) else {
        return meta;
    };

    let Some(tag) = tagged.primary_tag().or_else(|| tagged.first_tag()) else {
        return meta;
    };

    meta.audio_artist = tag.artist().and_then(|v| non_empty_trimmed(&v));
    meta.audio_title = tag.title().and_then(|v| non_empty_trimmed(&v));
    meta.audio_album = tag.album().and_then(|v| non_empty_trimmed(&v));
    meta.audio_track = tag.track();

    meta
}

fn non_empty_trimmed(raw: &str) -> Option<Box<str>> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.into())
}
