//! Pure list-manipulation operations: pattern-based batch check/uncheck,
//! order reversal, deterministic/seeded Fisher-Yates shuffle, and failed-item filtering.

use crate::core::collision::{normalize_dir_key, normalize_name_key};
use crate::core::model::{DirPool, FileEntry, PreviewResult};
use crate::core::regex_tools::{format_regex_error_zh, wildcard_to_regex_pattern};
use regex::RegexBuilder;
use std::collections::HashSet;
use std::hash::BuildHasher;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// Pattern matching mode for batch check/uncheck.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternMatchMode {
    #[default]
    Plain,
    Wildcard,
    Regex,
}

impl PatternMatchMode {
    #[must_use]
    pub const fn from_int(val: i32) -> Self {
        match val {
            1 => Self::Wildcard,
            2 => Self::Regex,
            _ => Self::Plain,
        }
    }
}

/// Enables or disables every entry whose filename matches `pattern`, returning the matched count.
///
/// # Errors
/// Returns a Traditional Chinese error string if `mode == Regex` and `pattern` has invalid syntax.
pub fn batch_check_by_pattern(
    entries: &mut [FileEntry],
    pattern: &str,
    mode: PatternMatchMode,
    case_sensitive: bool,
    enable: bool,
) -> Result<usize, String> {
    if pattern.is_empty() {
        return Ok(0);
    }
    let expr = match mode {
        PatternMatchMode::Plain => regex::escape(pattern),
        PatternMatchMode::Wildcard => wildcard_to_regex_pattern(pattern),
        PatternMatchMode::Regex => pattern.to_string(),
    };
    let re = RegexBuilder::new(&expr)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| format_regex_error_zh(&e))?;

    let mut matched = 0usize;
    for entry in entries.iter_mut() {
        if re.is_match(&entry.name) {
            entry.set_enabled(enable);
            matched += 1;
        }
    }
    Ok(matched)
}

/// Reverses `entries` and `previews` in lockstep.
pub fn reverse_order(entries: &mut [FileEntry], previews: &mut [PreviewResult]) {
    entries.reverse();
    if previews.len() == entries.len() {
        previews.reverse();
    }
}

/// Shuffles `entries` and `previews` in lockstep using a zero-dependency Fisher-Yates `SplitMix64`.
pub fn shuffle_order(entries: &mut [FileEntry], previews: &mut [PreviewResult], seed: u64) {
    let n = entries.len();
    if n < 2 {
        return;
    }
    let sync_previews = previews.len() == n;
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    for i in (1..n).rev() {
        state = splitmix64(state);
        let bound = u64::try_from(i + 1).unwrap_or(1);
        let j = usize::try_from(state % bound).unwrap_or(0);
        entries.swap(i, j);
        if sync_previews {
            previews.swap(i, j);
        }
    }
}

/// Generates a non-zero time-based seed suitable for interactive list shuffling.
#[must_use]
pub fn time_shuffle_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0xA5A5_5A5A_u64, |d| {
            u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0xA5A5_5A5A)
        });
    nanos ^ 0xD1B5_4A32_D192_ED03
}

/// Builds a normalized `(dir_key, name_key)` lookup set from a list of failed source paths.
#[must_use]
pub fn normalize_path_keys<'a, I>(paths: I) -> HashSet<(String, String)>
where
    I: IntoIterator<Item = &'a Path>,
{
    paths
        .into_iter()
        .map(|p| {
            let parent = p.parent().unwrap_or_else(|| Path::new(""));
            let name = p.file_name().map_or_default(|s| s.to_string_lossy());
            (normalize_dir_key(parent), normalize_name_key(&name))
        })
        .collect()
}

/// Checks whether `entry` matches one of the normalized `(dir_key, name_key)` keys.
#[must_use]
pub fn entry_in_path_keys<S: BuildHasher>(
    entry: &FileEntry,
    dirs: &DirPool,
    keys: &HashSet<(String, String), S>,
) -> bool {
    let dir = dirs.get(entry.dir_id).unwrap_or_else(|| Path::new(""));
    keys.contains(&(normalize_dir_key(dir), normalize_name_key(&entry.name)))
}

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
