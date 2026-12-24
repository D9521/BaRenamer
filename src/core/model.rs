//! Compact, memory-efficient data model using directory path interning and `SoA` preview storage.

use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Interned directory path pool so 50,000 files never duplicate parent `PathBuf` allocations.
#[derive(Debug, Default, Clone)]
pub struct DirPool {
    dirs: Vec<PathBuf>,
    index: HashMap<PathBuf, u32>,
}

impl DirPool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns a parent directory path and returns its compact `u32` ID.
    pub fn intern(&mut self, dir: &Path) -> u32 {
        if let Some(&id) = self.index.get(dir) {
            return id;
        }
        let id = u32::try_from(self.dirs.len()).unwrap_or(u32::MAX);
        let owned = dir.to_path_buf();
        self.dirs.push(owned.clone());
        self.index.insert(owned, id);
        id
    }

    /// Resolves a directory ID back to its `&Path`.
    #[inline]
    #[must_use]
    pub fn get(&self, id: u32) -> Option<&Path> {
        self.dirs.get(id as usize).map(PathBuf::as_path)
    }

    /// Returns the number of unique interned directories.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }

    /// Releases all stored paths and shrinks allocations back to zero.
    pub fn clear_and_shrink(&mut self) {
        self.dirs.clear();
        self.dirs.shrink_to_fit();
        self.index.clear();
        self.index.shrink_to_fit();
    }
}

const FLAG_ENABLED: u8 = 0b0000_0001;
const FLAG_IS_DIR: u8 = 0b0000_0010;
const NO_EXT_DOT: u16 = u16::MAX;

/// Compact representation of a file or folder item in the batch list.
///
/// Designed for low memory overhead:
/// - `name` uses `Box<str>` (16 bytes, no spare capacity) instead of `String` (24 bytes).
/// - `dir_id` references `DirPool` instead of owning a `PathBuf`.
/// - `ext_dot` caches the byte offset of the last `.` for O(1) zero-alloc stem/ext slicing.
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub id: u32,
    pub dir_id: u32,
    pub name: Box<str>,
    ext_dot: u16,
    flags: u8,
    pub size: u64,
    pub modified_secs: i64,
    pub created_secs: i64,
}

impl FileEntry {
    /// Creates a new `FileEntry` with cached extension offset.
    #[must_use]
    pub fn new(
        id: u32,
        dir_id: u32,
        name: impl Into<Box<str>>,
        is_dir: bool,
        size: u64,
        modified_secs: i64,
        created_secs: i64,
    ) -> Self {
        let name: Box<str> = name.into();
        let ext_dot = if is_dir {
            NO_EXT_DOT
        } else {
            compute_ext_dot(&name)
        };
        let mut flags = FLAG_ENABLED;
        if is_dir {
            flags |= FLAG_IS_DIR;
        }
        Self {
            id,
            dir_id,
            name,
            ext_dot,
            flags,
            size,
            modified_secs,
            created_secs,
        }
    }

    #[inline]
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        (self.flags & FLAG_ENABLED) != 0
    }

    #[inline]
    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled {
            self.flags |= FLAG_ENABLED;
        } else {
            self.flags &= !FLAG_ENABLED;
        }
    }

    #[inline]
    #[must_use]
    pub fn is_dir(&self) -> bool {
        (self.flags & FLAG_IS_DIR) != 0
    }

    /// Returns the base name (without `.ext`).
    #[inline]
    #[must_use]
    pub fn stem(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            return &self.name;
        }
        self.name
            .get(..usize::from(self.ext_dot))
            .unwrap_or(&self.name)
    }

    /// Returns the extension without leading `.` (empty string if none).
    #[inline]
    #[must_use]
    pub fn ext(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            return "";
        }
        self.name.get(usize::from(self.ext_dot) + 1..).unwrap_or("")
    }

    /// Returns the extension including leading `.` (empty string if none).
    #[inline]
    #[must_use]
    pub fn ext_with_dot(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            return "";
        }
        self.name.get(usize::from(self.ext_dot)..).unwrap_or("")
    }

    /// Reconstructs the full path using the interned `DirPool`.
    #[must_use]
    pub fn full_path(&self, dirs: &DirPool) -> PathBuf {
        match dirs.get(self.dir_id) {
            Some(dir) => dir.join(&*self.name),
            None => PathBuf::from(&*self.name),
        }
    }

    /// Updates the entry name and recomputes its cached extension offset.
    pub fn set_name(&mut self, new_name: impl Into<Box<str>>) {
        self.name = new_name.into();
        self.ext_dot = if self.is_dir() {
            NO_EXT_DOT
        } else {
            compute_ext_dot(&self.name)
        };
    }
}

/// Computes the byte offset of the extension dot.
/// Leading dotfiles (e.g. `.gitignore`) and trailing dots have no extension.
#[inline]
#[must_use]
pub fn compute_ext_dot(name: &str) -> u16 {
    let Some(pos) = name.rfind('.') else {
        return NO_EXT_DOT;
    };
    if pos == 0 || pos + 1 >= name.len() {
        return NO_EXT_DOT;
    }
    u16::try_from(pos)
        .ok()
        .filter(|&p| p < NO_EXT_DOT)
        .unwrap_or(NO_EXT_DOT)
}

/// Splits an arbitrary filename string into `(stem, ext_without_dot)`.
#[inline]
#[must_use]
pub fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    let dot = compute_ext_dot(name);
    if dot == NO_EXT_DOT {
        return (name, "");
    }
    let idx = usize::from(dot);
    match (name.get(..idx), name.get(idx + 1..)) {
        (Some(stem), Some(ext)) => (stem, ext),
        _ => (name, ""),
    }
}

/// Preview status for a single row (1 byte).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RowStatus {
    Unchanged = 0,
    Ready = 1,
    AutoResolved = 2,
    Skipped = 3,
    ConflictIntra = 4,
    ConflictDisk = 5,
    InvalidName = 6,
}

impl RowStatus {
    #[inline]
    #[must_use]
    pub fn is_error(self) -> bool {
        matches!(
            self,
            Self::ConflictIntra | Self::ConflictDisk | Self::InvalidName
        )
    }

    #[inline]
    #[must_use]
    pub fn is_actionable(self) -> bool {
        matches!(self, Self::Ready | Self::AutoResolved)
    }

    /// Static Traditional Chinese label for UI projection (zero heap allocation).
    #[must_use]
    pub const fn label_zh_tw(self) -> &'static str {
        match self {
            Self::Unchanged => "無變更",
            Self::Ready => "就緒",
            Self::AutoResolved => "自動編號",
            Self::Skipped => "已跳過",
            Self::ConflictIntra => "批次撞名",
            Self::ConflictDisk => "磁碟撞名",
            Self::InvalidName => "非法檔名",
        }
    }
}

/// Compact error / reason code for a preview row (1 byte, zero String allocation per row).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u8)]
pub enum ErrorCode {
    #[default]
    None = 0,
    EmptyName = 1,
    IllegalChar = 2,
    ReservedWindowsName = 3,
    TrailingDotOrSpace = 4,
    NameTooLong = 5,
    IntraBatchCollision = 6,
    DiskCollision = 7,
    InvalidRegex = 8,
}

impl ErrorCode {
    /// Static Traditional Chinese detail text for UI projection.
    #[must_use]
    pub const fn label_zh_tw(self) -> &'static str {
        match self {
            Self::None => "",
            Self::EmptyName => "檔名不可為空",
            Self::IllegalChar => "包含非法字元 (<>:\"/\\|?*)",
            Self::ReservedWindowsName => "Windows 系統保留名稱",
            Self::TrailingDotOrSpace => "結尾不可為句點或空白",
            Self::NameTooLong => "檔名長度超過 255 位元組",
            Self::IntraBatchCollision => "與批次內其他目標檔名重複",
            Self::DiskCollision => "目標檔案已存在於磁碟",
            Self::InvalidRegex => "正規表達式語法錯誤",
        }
    }
}

/// Optional extended preview attributes (allocated ONLY when Dynamic Output Folder or
/// Timestamp modification is active, keeping regular 50k previews zero-overhead).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewExtra {
    /// Per-entry resolved destination directory when Copy/Move target contains tags.
    pub target_dir: Option<Box<str>>,
    /// Target modified Unix timestamp in seconds (set by `RenameMethod::Timestamp`).
    pub new_modified_secs: Option<i64>,
    /// Target created Unix timestamp in seconds (set by `RenameMethod::Timestamp`).
    pub new_created_secs: Option<i64>,
}

/// Parallel `SoA` preview entry for one `FileEntry`.
/// When unchanged, `new_name` and `extra` are `None` (zero heap allocation).
#[derive(Debug, Clone)]
pub struct PreviewResult {
    pub new_name: Option<Box<str>>,
    pub status: RowStatus,
    pub error: ErrorCode,
    pub extra: Option<Box<PreviewExtra>>,
}

impl Default for PreviewResult {
    fn default() -> Self {
        Self {
            new_name: None,
            status: RowStatus::Unchanged,
            error: ErrorCode::None,
            extra: None,
        }
    }
}

impl PreviewResult {
    /// Returns the dynamically resolved destination directory, if any.
    #[inline]
    #[must_use]
    pub fn target_dir(&self) -> Option<&str> {
        self.extra.as_deref().and_then(|e| e.target_dir.as_deref())
    }

    /// Returns the planned new modified timestamp (Unix seconds), if any.
    #[inline]
    #[must_use]
    pub fn new_modified_secs(&self) -> Option<i64> {
        self.extra.as_deref().and_then(|e| e.new_modified_secs)
    }

    /// Returns the planned new created timestamp (Unix seconds), if any.
    #[inline]
    #[must_use]
    pub fn new_created_secs(&self) -> Option<i64> {
        self.extra.as_deref().and_then(|e| e.new_created_secs)
    }

    /// Returns `true` if this preview includes a timestamp modification.
    #[inline]
    #[must_use]
    pub fn has_timestamp_change(&self) -> bool {
        self.extra
            .as_deref()
            .is_some_and(|e| e.new_modified_secs.is_some() || e.new_created_secs.is_some())
    }

    /// Returns mutable access to `PreviewExtra`, allocating it lazily if absent.
    #[inline]
    pub fn extra_mut(&mut self) -> &mut PreviewExtra {
        self.extra
            .get_or_insert_with(|| Box::new(PreviewExtra::default()))
    }
}

/// Scope that a renaming method operates on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ApplyTo {
    #[default]
    Name,
    Extension,
    NameAndExtension,
}

/// Batch operation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BatchMode {
    #[default]
    Rename,
    Copy,
    Move,
}

/// Collision handling policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ConflictPolicy {
    #[default]
    Fail,
    AppendNumber,
    Ignore,
}

/// Preview table sorting column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortColumn {
    #[default]
    OriginalOrder,
    Name,
    NewName,
    Modified,
    Size,
    Directory,
    Status,
}

/// Sort direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortDirection {
    #[default]
    Asc,
    Desc,
}

/// Preview table status quick-filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusFilter {
    #[default]
    All,
    ChangedOnly,
    IssuesOnly,
}

/// Summary statistics computed alongside preview recalculation.
#[derive(Debug, Clone, Copy, Default)]
pub struct PreviewStats {
    pub total: usize,
    pub enabled: usize,
    pub changed: usize,
    pub conflicts: usize,
    pub errors: usize,
    pub elapsed_ms: f64,
}

/// Zero-allocation natural sort comparator (`img2.jpg` < `img10.jpg`), case-insensitive on ASCII.
#[must_use]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut rem_a, mut rem_b) = (a.as_bytes(), b.as_bytes());

    while let (Some(&ca), Some(&cb)) = (rem_a.first(), rem_b.first()) {
        if ca.is_ascii_digit() && cb.is_ascii_digit() {
            let (digits_a, rest_a) = split_digit_prefix(rem_a);
            let (digits_b, rest_b) = split_digit_prefix(rem_b);
            let ord = cmp_digit_runs(digits_a, digits_b);
            if ord != Ordering::Equal {
                return ord;
            }
            rem_a = rest_a;
            rem_b = rest_b;
            continue;
        }

        let ord = ca.to_ascii_lowercase().cmp(&cb.to_ascii_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        rem_a = &rem_a[1..];
        rem_b = &rem_b[1..];
    }

    rem_a.len().cmp(&rem_b.len())
}

fn split_digit_prefix(bytes: &[u8]) -> (&[u8], &[u8]) {
    let end = bytes
        .iter()
        .position(|b| !b.is_ascii_digit())
        .unwrap_or(bytes.len());
    bytes.split_at(end)
}

fn cmp_digit_runs(a: &[u8], b: &[u8]) -> Ordering {
    let a_nz = strip_leading_zeros(a);
    let b_nz = strip_leading_zeros(b);
    a_nz.len()
        .cmp(&b_nz.len())
        .then_with(|| a_nz.cmp(b_nz))
        // Tie-break on raw digit run length so `01` and `1` stay deterministic.
        .then_with(|| a.len().cmp(&b.len()))
}

fn strip_leading_zeros(digits: &[u8]) -> &[u8] {
    digits
        .iter()
        .position(|&c| c != b'0')
        .and_then(|pos| digits.get(pos..))
        .unwrap_or(&[])
}
