//! Sorting comparators, permutation reordering, extension filter parsing, and `DirPool` pre-filtering.

use barenamer::core::model::{
    DirPool, FileEntry, PreviewResult, SortColumn, StatusFilter, natural_cmp,
};
use std::cmp::Ordering;

pub fn sort_column_from_id(id: i32) -> SortColumn {
    match id {
        1 => SortColumn::Name,
        2 => SortColumn::NewName,
        3 => SortColumn::Modified,
        4 => SortColumn::Size,
        5 => SortColumn::Directory,
        6 => SortColumn::Status,
        _ => SortColumn::OriginalOrder,
    }
}

pub fn status_filter_from_id(id: i32) -> StatusFilter {
    match id {
        1 => StatusFilter::ChangedOnly,
        2 => StatusFilter::IssuesOnly,
        _ => StatusFilter::All,
    }
}

pub(super) fn parse_extension_filter(filter_lower: &str) -> Vec<&str> {
    if !filter_lower.starts_with('.') || filter_lower.contains([' ', '\\', '/']) {
        return Vec::new();
    }
    filter_lower
        .split(',')
        .map(|s| s.trim().trim_start_matches('.'))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Evaluates `filter_lower` against each unique directory in `DirPool` once instead of per entry.
pub(super) fn precompute_matching_dirs(dirs: &DirPool, filter_lower: &str) -> Vec<bool> {
    (0..dirs.len())
        .map(|raw_id| {
            let dir_id = u32::try_from(raw_id).unwrap_or(u32::MAX);
            dirs.get(dir_id)
                .is_some_and(|d| d.to_string_lossy().to_lowercase().contains(filter_lower))
        })
        .collect()
}

pub(super) fn reorder_by_permutation(
    entries: &mut Vec<FileEntry>,
    previews: &mut Vec<PreviewResult>,
    order: &[usize],
) {
    let mut opt_entries: Vec<Option<FileEntry>> =
        std::mem::take(entries).into_iter().map(Some).collect();
    let mut opt_previews: Vec<Option<PreviewResult>> =
        std::mem::take(previews).into_iter().map(Some).collect();

    *entries = Vec::with_capacity(order.len());
    *previews = Vec::with_capacity(order.len());
    for &idx in order {
        if let Some(entry) = opt_entries.get_mut(idx).and_then(Option::take) {
            entries.push(entry);
        }
        if let Some(prev) = opt_previews.get_mut(idx).and_then(Option::take) {
            previews.push(prev);
        }
    }
}

pub(super) fn compare_entry_indices(
    a_idx: usize,
    b_idx: usize,
    entries: &[FileEntry],
    previews: &[PreviewResult],
    dirs: &DirPool,
    col: SortColumn,
    natural: bool,
) -> Ordering {
    let (Some(a), Some(b)) = (entries.get(a_idx), entries.get(b_idx)) else {
        return a_idx.cmp(&b_idx);
    };
    match col {
        SortColumn::OriginalOrder => a_idx.cmp(&b_idx),
        SortColumn::Name => cmp_names(&a.name, &b.name, natural),
        SortColumn::NewName => {
            let an = previews
                .get(a_idx)
                .and_then(|p| p.new_name.as_deref())
                .unwrap_or(&a.name);
            let bn = previews
                .get(b_idx)
                .and_then(|p| p.new_name.as_deref())
                .unwrap_or(&b.name);
            cmp_names(an, bn, natural)
        }
        SortColumn::Modified => a.modified_secs.cmp(&b.modified_secs),
        SortColumn::Size => a.size.cmp(&b.size),
        SortColumn::Directory => {
            let ad = dirs.get(a.dir_id).map(|p| p.to_string_lossy());
            let bd = dirs.get(b.dir_id).map(|p| p.to_string_lossy());
            match (ad.as_deref(), bd.as_deref()) {
                (Some(x), Some(y)) => cmp_names(x, y, natural),
                _ => Ordering::Equal,
            }
        }
        SortColumn::Status => {
            let as_code = previews.get(a_idx).map_or(0, |p| p.status as u8);
            let bs_code = previews.get(b_idx).map_or(0, |p| p.status as u8);
            as_code.cmp(&bs_code)
        }
    }
}

fn cmp_names(a: &str, b: &str, natural: bool) -> Ordering {
    if natural {
        natural_cmp(a, b)
    } else {
        cmp_ignore_ascii_case(a, b)
    }
}

fn cmp_ignore_ascii_case(a: &str, b: &str) -> Ordering {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}
