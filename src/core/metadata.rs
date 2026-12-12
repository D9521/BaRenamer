//! On-demand lazy metadata loader for image EXIF and audio tags.
//!
//! Hard engineering constraint: metadata is NEVER read when files are added to the list.
//! It is only parsed and sparsely cached when the active pipeline explicitly references
//! `<Img ...>` or `<Audio ...>` tags.

use lofty::prelude::{Accessor, TaggedFileExt};
use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Sparse cached metadata for a single file entry.
#[derive(Debug, Default, Clone)]
pub struct LazyMeta {
    pub img_year: Option<u16>,
    pub img_month: Option<u8>,
    pub img_day: Option<u8>,
    pub img_camera_make: Option<Box<str>>,
    pub img_camera_model: Option<Box<str>>,
    pub audio_artist: Option<Box<str>>,
    pub audio_title: Option<Box<str>>,
    pub audio_album: Option<Box<str>>,
    pub audio_track: Option<u32>,
    pub exif_loaded: bool,
    pub audio_loaded: bool,
}

/// Sparse cache keyed by `FileEntry::id`.
#[derive(Debug, Default)]
pub struct MetadataCache {
    entries: HashMap<u32, LazyMeta>,
    exif_disk_reads: usize,
    audio_disk_reads: usize,
}

impl MetadataCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of times EXIF headers were actually read from disk (for lazy-load verification).
    #[inline]
    pub fn exif_disk_reads(&self) -> usize {
        self.exif_disk_reads
    }

    /// Number of times audio tags were actually read from disk (for lazy-load verification).
    #[inline]
    pub fn audio_disk_reads(&self) -> usize {
        self.audio_disk_reads
    }

    /// Returns cached metadata without triggering any disk I/O.
    #[inline]
    pub fn get_cached(&self, entry_id: u32) -> Option<&LazyMeta> {
        self.entries.get(&entry_id)
    }

    /// Inserts pre-populated metadata (useful for testing or background preload results).
    pub fn insert(&mut self, entry_id: u32, meta: LazyMeta) {
        self.entries.insert(entry_id, meta);
    }

    /// Lazily reads EXIF metadata from `path` if not yet cached for `entry_id`.
    pub fn ensure_exif(&mut self, entry_id: u32, path: &Path) -> &LazyMeta {
        let already_loaded = self
            .entries
            .get(&entry_id)
            .is_some_and(|meta| meta.exif_loaded);

        if !already_loaded {
            self.exif_disk_reads += 1;
            let parsed = read_exif_fields(path);
            let slot = self.entries.entry(entry_id).or_default();
            slot.img_year = parsed.img_year;
            slot.img_month = parsed.img_month;
            slot.img_day = parsed.img_day;
            slot.img_camera_make = parsed.img_camera_make;
            slot.img_camera_model = parsed.img_camera_model;
            slot.exif_loaded = true;
        }

        // Entry was either already present or just inserted above.
        self.entries
            .get(&entry_id)
            .expect("entry inserted in ensure_exif")
    }

    /// Lazily reads audio metadata from `path` if not yet cached for `entry_id`.
    pub fn ensure_audio(&mut self, entry_id: u32, path: &Path) -> &LazyMeta {
        let already_loaded = self
            .entries
            .get(&entry_id)
            .is_some_and(|meta| meta.audio_loaded);

        if !already_loaded {
            self.audio_disk_reads += 1;
            let parsed = read_audio_fields(path);
            let slot = self.entries.entry(entry_id).or_default();
            slot.audio_artist = parsed.audio_artist;
            slot.audio_title = parsed.audio_title;
            slot.audio_album = parsed.audio_album;
            slot.audio_track = parsed.audio_track;
            slot.audio_loaded = true;
        }

        self.entries
            .get(&entry_id)
            .expect("entry inserted in ensure_audio")
    }

    /// Clears all cached metadata and frees heap allocations.
    pub fn clear_and_shrink(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.exif_disk_reads = 0;
        self.audio_disk_reads = 0;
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

    if let Some(field) = date_field {
        let raw = field.display_value().to_string();
        if let Some((y, m, d)) = parse_exif_date(&raw) {
            meta.img_year = Some(y);
            meta.img_month = Some(m);
            meta.img_day = Some(d);
        }
    }

    if let Some(make) = exif_data.get_field(exif::Tag::Make, exif::In::PRIMARY) {
        let cleaned = clean_exif_text(&make.display_value().to_string());
        if !cleaned.is_empty() {
            meta.img_camera_make = Some(cleaned.into_boxed_str());
        }
    }

    if let Some(model) = exif_data.get_field(exif::Tag::Model, exif::In::PRIMARY) {
        let cleaned = clean_exif_text(&model.display_value().to_string());
        if !cleaned.is_empty() {
            meta.img_camera_model = Some(cleaned.into_boxed_str());
        }
    }

    meta
}

fn clean_exif_text(raw: &str) -> String {
    raw.trim().trim_matches('"').trim().to_string()
}

/// Parses EXIF date strings such as `"2024-07-19 15:30:00"` or `"2024:07:19 15:30:00"`.
fn parse_exif_date(raw: &str) -> Option<(u16, u8, u8)> {
    let date_part = raw.trim().trim_matches('"').split_whitespace().next()?;
    let sep = if date_part.contains('-') { '-' } else { ':' };
    let mut parts = date_part.split(sep);
    let year: u16 = parts.next()?.parse().ok()?;
    let month: u8 = parts.next()?.parse().ok()?;
    let day: u8 = parts.next()?.parse().ok()?;
    if (1..=12).contains(&month) && (1..=31).contains(&day) {
        Some((year, month, day))
    } else {
        None
    }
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

    if let Some(artist) = tag.artist() {
        let s = artist.trim();
        if !s.is_empty() {
            meta.audio_artist = Some(s.into());
        }
    }
    if let Some(title) = tag.title() {
        let s = title.trim();
        if !s.is_empty() {
            meta.audio_title = Some(s.into());
        }
    }
    if let Some(album) = tag.album() {
        let s = album.trim();
        if !s.is_empty() {
            meta.audio_album = Some(s.into());
        }
    }
    meta.audio_track = tag.track();

    meta
}
