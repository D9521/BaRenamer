//! Compact `u32` directory ID interning and per-directory disk/batch occupancy tables.

use super::validate::{normalize_dir_key, normalize_name_key};
use crate::core::model::{BatchMode, DirPool, PreviewResult};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Maps `DirPool` IDs (plus optional static or per-entry dynamic `target_dir`s)
/// into deduplicated normalized `u32` IDs ONCE before iterating over 50,000 files.
pub(super) struct CompactDirMap {
    canonical_for_dir_id: Vec<u32>,
    target_override_id: Option<u32>,
    per_entry_dst_id: Vec<Option<u32>>,
    pub(super) paths: Vec<PathBuf>,
}

impl CompactDirMap {
    pub(super) fn build(
        dirs: &DirPool,
        previews: &[PreviewResult],
        mode: BatchMode,
        target_dir: Option<&Path>,
    ) -> Self {
        let mut norm_to_id: HashMap<String, u32> = HashMap::with_capacity(dirs.len() + 1);
        let mut paths: Vec<PathBuf> = Vec::with_capacity(dirs.len() + 1);
        let mut canonical_for_dir_id: Vec<u32> = Vec::with_capacity(dirs.len());

        let mut intern = |p: &Path| -> u32 {
            let key = normalize_dir_key(p);
            if let Some(&id) = norm_to_id.get(&key) {
                return id;
            }
            let id = u32::try_from(paths.len()).unwrap_or(u32::MAX);
            norm_to_id.insert(key, id);
            paths.push(p.to_path_buf());
            id
        };

        for raw_id in 0..dirs.len() {
            let dir_id = u32::try_from(raw_id).unwrap_or(u32::MAX);
            let p = dirs.get(dir_id).unwrap_or_else(|| Path::new(""));
            canonical_for_dir_id.push(intern(p));
        }

        let target_override_id = match (mode, target_dir) {
            (BatchMode::Copy | BatchMode::Move, Some(td)) => Some(intern(td)),
            _ => None,
        };

        let has_dynamic =
            mode != BatchMode::Rename && previews.iter().any(|p| p.target_dir().is_some());
        let per_entry_dst_id = if has_dynamic {
            previews
                .iter()
                .map(|p| p.target_dir().map(|d| intern(Path::new(d))))
                .collect()
        } else {
            Vec::new()
        };

        Self {
            canonical_for_dir_id,
            target_override_id,
            per_entry_dst_id,
            paths,
        }
    }

    #[inline]
    pub(super) fn src_id(&self, dir_id: u32) -> u32 {
        self.canonical_for_dir_id
            .get(dir_id as usize)
            .copied()
            .unwrap_or(u32::MAX)
    }

    #[inline]
    pub(super) fn dst_id(&self, entry_idx: usize, dir_id: u32) -> u32 {
        self.per_entry_dst_id
            .get(entry_idx)
            .copied()
            .flatten()
            .or(self.target_override_id)
            .unwrap_or_else(|| self.src_id(dir_id))
    }
}

/// Per-directory occupancy tables indexed by canonical `dir_id` for zero-allocation `&str` lookups.
pub(super) struct DirOccupancy {
    fixed_occupants: Vec<HashSet<String>>,
    vacating_sources: Vec<HashSet<String>>,
    pub(super) disk_existing: Vec<HashSet<String>>,
    pub(super) check_disk: bool,
}

impl DirOccupancy {
    pub(super) fn new(dir_count: usize, check_disk: bool) -> Self {
        Self {
            fixed_occupants: vec![HashSet::new(); dir_count],
            vacating_sources: vec![HashSet::new(); dir_count],
            disk_existing: if check_disk {
                vec![HashSet::new(); dir_count]
            } else {
                Vec::new()
            },
            check_disk,
        }
    }

    pub(super) fn insert_fixed(&mut self, dir_id: u32, name_key: String) {
        if let Some(set) = self.fixed_occupants.get_mut(dir_id as usize) {
            set.insert(name_key);
        }
    }

    pub(super) fn insert_vacating(&mut self, dir_id: u32, name_key: String) {
        if let Some(set) = self.vacating_sources.get_mut(dir_id as usize) {
            set.insert(name_key);
        }
    }

    /// Marks an entry's source as no longer vacating (e.g. when skipped/conflicted) and
    /// moves it to `fixed_occupants` so later items cannot claim its occupied path.
    pub(super) fn revoke_vacating(&mut self, dir_id: u32, name_key: &str) {
        if let Some(vac) = self.vacating_sources.get_mut(dir_id as usize) {
            vac.remove(name_key);
        }
        self.insert_fixed(dir_id, name_key.to_string());
    }

    #[inline]
    pub(super) fn is_occupied(&self, dir_id: u32, name_key: &str) -> bool {
        let idx = dir_id as usize;
        if self
            .fixed_occupants
            .get(idx)
            .is_some_and(|set| set.contains(name_key))
        {
            return true;
        }
        if !self.check_disk {
            return false;
        }
        let exists_on_disk = self
            .disk_existing
            .get(idx)
            .is_some_and(|set| set.contains(name_key));
        let vacated = self
            .vacating_sources
            .get(idx)
            .is_some_and(|set| set.contains(name_key));
        exists_on_disk && !vacated
    }
}

pub(super) fn scan_target_dirs(
    paths: &[PathBuf],
    dirs_to_scan: &[bool],
    disk_existing: &mut [HashSet<String>],
) {
    for ((path, &should_scan), set) in paths
        .iter()
        .zip(dirs_to_scan.iter())
        .zip(disk_existing.iter_mut())
    {
        if !should_scan {
            continue;
        }
        let Ok(read_dir) = std::fs::read_dir(path) else {
            continue;
        };
        for dir_entry in read_dir.flatten() {
            if let Some(name) = dir_entry.file_name().to_str() {
                set.insert(normalize_name_key(name));
            }
        }
    }
}
