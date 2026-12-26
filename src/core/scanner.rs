//! Iterative, stack-safe file & folder scanner with extension filtering and path deduplication.
//!
//! Strictly avoids reading EXIF/audio headers during import (lazy loading only).

use crate::core::collision::{normalize_dir_key, normalize_name_key};
use crate::core::model::{DirPool, FileEntry};
use crate::core::util::normalized_path_key;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_SCAN_DEPTH: usize = 128;
const MAX_SCAN_ITEMS: usize = 500_000;

/// Options controlling how dropped or selected folders are scanned.
#[expect(
    clippy::struct_excessive_bools,
    reason = "public scan option flags preserved for callers and tests"
)]
#[derive(Debug, Clone)]
pub struct ScanOptions {
    pub recursive: bool,
    /// Lowercase extensions without leading dot (empty = accept all extensions).
    pub extensions: Vec<String>,
    pub include_files: bool,
    pub include_dirs: bool,
    /// Automatically skip OS hidden/system junk (`Thumbs.db`, `desktop.ini`, `.DS_Store`, etc.).
    pub ignore_system_hidden: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            recursive: false,
            extensions: Vec::new(),
            include_files: true,
            include_dirs: false,
            ignore_system_hidden: true,
        }
    }
}

/// One newly discovered item returned by `scan_paths_incremental` (avoids cloning 50k existing rows).
#[derive(Debug, Clone)]
pub struct ScannedItem {
    pub parent_dir: PathBuf,
    pub name: Box<str>,
    pub is_dir: bool,
    pub size: u64,
    pub modified_secs: i64,
    pub created_secs: i64,
}

impl ScanOptions {
    /// Parses a comma/semicolon-separated extension filter string like `"jpg, png; .webp"`.
    #[must_use]
    pub fn parse_extensions(raw: &str) -> Vec<String> {
        raw.split([',', ';', ' '])
            .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect()
    }

    fn matches_extension(&self, name: &str) -> bool {
        if self.extensions.is_empty() {
            return true;
        }
        // Leading dotfiles (`.gitignore`) and trailing dots have no extension.
        let Some(dot) = name
            .rfind('.')
            .filter(|&pos| pos > 0 && pos + 1 < name.len())
        else {
            return false;
        };
        let Some(ext) = name.get(dot + 1..) else {
            return false;
        };
        self.extensions
            .iter()
            .any(|allowed| ext.eq_ignore_ascii_case(allowed))
    }
}

/// Scans an arbitrary mix of files and folders into `entries` and `dirs`,
/// skipping paths already present in `entries`. Returns count of newly added items.
pub fn scan_paths_into(
    inputs: &[PathBuf],
    options: &ScanOptions,
    dirs: &mut DirPool,
    entries: &mut Vec<FileEntry>,
    next_id: &mut u32,
) -> usize {
    let mut existing: HashSet<(String, String)> =
        HashSet::with_capacity(entries.len() + inputs.len());
    for entry in entries.iter() {
        if let Some(dir) = dirs.get(entry.dir_id) {
            existing.insert((normalize_dir_key(dir), normalize_name_key(&entry.name)));
        }
    }

    let items = scan_paths_incremental(inputs, options, &mut existing);
    let added = items.len();
    entries.reserve(added);
    for item in items {
        let dir_id = dirs.intern(&item.parent_dir);
        let id = *next_id;
        *next_id = next_id.wrapping_add(1);
        entries.push(FileEntry::new(
            id,
            dir_id,
            item.name,
            item.is_dir,
            item.size,
            item.modified_secs,
            item.created_secs,
        ));
    }
    added
}

/// Incrementally scans `inputs` and returns ONLY newly discovered items not present in `existing`.
/// Eliminates race conditions and full-list cloning when multiple drops / IPC batches arrive.
pub fn scan_paths_incremental<S: std::hash::BuildHasher>(
    inputs: &[PathBuf],
    options: &ScanOptions,
    existing: &mut HashSet<(String, String), S>,
) -> Vec<ScannedItem> {
    let mut out = Vec::new();
    let mut dir_stack: Vec<(PathBuf, usize)> = Vec::new();

    for input in inputs {
        if out.len() >= MAX_SCAN_ITEMS {
            break;
        }
        let Ok(meta) = fs::metadata(input) else {
            continue;
        };
        if meta.is_file() {
            if options.include_files
                && let Some(item) = build_scanned_item(input, &meta, false, options, existing)
            {
                out.push(item);
            }
            continue;
        }
        if !meta.is_dir() {
            continue;
        }
        if options.include_dirs && !options.include_files {
            if let Some(item) = build_scanned_item(input, &meta, true, options, existing) {
                out.push(item);
            }
        } else {
            dir_stack.push((input.clone(), 0));
        }
    }

    while let Some((folder, depth)) = dir_stack.pop() {
        if out.len() >= MAX_SCAN_ITEMS {
            break;
        }
        scan_directory_children(&folder, depth, options, existing, &mut out, &mut dir_stack);
    }

    out
}

fn scan_directory_children<S: std::hash::BuildHasher>(
    folder: &Path,
    depth: usize,
    options: &ScanOptions,
    existing: &mut HashSet<(String, String), S>,
    out: &mut Vec<ScannedItem>,
    dir_stack: &mut Vec<(PathBuf, usize)>,
) {
    let Ok(read_dir) = fs::read_dir(folder) else {
        return;
    };
    let mut children: Vec<PathBuf> = read_dir.flatten().map(|e| e.path()).collect();
    children.sort();

    for child in children {
        if out.len() >= MAX_SCAN_ITEMS {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&child) else {
            continue;
        };
        // Skip symlinks to avoid infinite directory cycles.
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if options.include_dirs
                && let Some(item) = build_scanned_item(&child, &meta, true, options, existing)
            {
                out.push(item);
            }
            if options.recursive
                && depth < MAX_SCAN_DEPTH
                && !is_ignored_dir(&child, &meta, options)
            {
                dir_stack.push((child, depth + 1));
            }
        } else if meta.is_file()
            && options.include_files
            && let Some(item) = build_scanned_item(&child, &meta, false, options, existing)
        {
            out.push(item);
        }
    }
}

fn build_scanned_item<S: std::hash::BuildHasher>(
    path: &Path,
    meta: &fs::Metadata,
    is_dir: bool,
    options: &ScanOptions,
    existing: &mut HashSet<(String, String), S>,
) -> Option<ScannedItem> {
    let name_os = path.file_name()?;
    let name = name_os.to_string_lossy();
    if options.ignore_system_hidden && is_system_or_hidden(&name, meta) {
        return None;
    }
    if !is_dir && !options.matches_extension(&name) {
        return None;
    }

    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    if !existing.insert(normalized_path_key(path)) {
        return None;
    }

    let size = if is_dir { 0 } else { meta.len() };
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(system_time_to_unix_secs)
        .unwrap_or(0);
    let created_secs = meta
        .created()
        .ok()
        .and_then(system_time_to_unix_secs)
        .unwrap_or(modified_secs);

    Some(ScannedItem {
        parent_dir: parent.to_path_buf(),
        name: name.as_ref().into(),
        is_dir,
        size,
        modified_secs,
        created_secs,
    })
}

/// Converts a `SystemTime` to Unix timestamp seconds (returning `None` for pre-epoch times).
#[must_use]
pub fn system_time_to_unix_secs(time: SystemTime) -> Option<i64> {
    let dur = time.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(dur.as_secs()).ok()
}

fn is_ignored_dir(path: &Path, meta: &fs::Metadata, options: &ScanOptions) -> bool {
    if !options.ignore_system_hidden {
        return false;
    }
    let name = path.file_name().map_or_default(|s| s.to_string_lossy());
    is_system_or_hidden(&name, meta)
}

fn is_system_or_hidden(name: &str, meta: &fs::Metadata) -> bool {
    if name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
        || name.eq_ignore_ascii_case(".ds_store")
        || name.eq_ignore_ascii_case("$recycle.bin")
        || name.eq_ignore_ascii_case("system volume information")
    {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
        let attrs = meta.file_attributes();
        if (attrs & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM)) != 0 {
            return true;
        }
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
    }
    false
}
