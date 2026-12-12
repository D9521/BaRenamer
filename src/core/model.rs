//! Compact, memory-efficient data model using directory path interning and SoA preview storage.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Interned directory path pool so 50,000 files never duplicate parent `PathBuf` allocations.
#[derive(Debug, Default, Clone)]
pub struct DirPool {
    dirs: Vec<PathBuf>,
    index: HashMap<PathBuf, u32>,
}

impl DirPool {
    pub fn new() -> Self {
        Self::default()
    }

    /// Interns a parent directory path and returns its compact `u32` ID.
    pub fn intern(&mut self, dir: &Path) -> u32 {
        if let Some(&id) = self.index.get(dir) {
            return id;
        }
        let id = self.dirs.len() as u32;
        let owned = dir.to_path_buf();
        self.dirs.push(owned.clone());
        self.index.insert(owned, id);
        id
    }

    /// Resolves a directory ID back to its `&Path`.
    #[inline]
    pub fn get(&self, id: u32) -> Option<&Path> {
        self.dirs.get(id as usize).map(PathBuf::as_path)
    }

    /// Returns the number of unique interned directories.
    #[inline]
    pub fn len(&self) -> usize {
        self.dirs.len()
    }

    #[inline]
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
    pub fn is_dir(&self) -> bool {
        (self.flags & FLAG_IS_DIR) != 0
    }

    /// Returns the base name (without `.ext`).
    #[inline]
    pub fn stem(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            &self.name
        } else {
            &self.name[..self.ext_dot as usize]
        }
    }

    /// Returns the extension without leading `.` (empty string if none).
    #[inline]
    pub fn ext(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            ""
        } else {
            &self.name[(self.ext_dot as usize) + 1..]
        }
    }

    /// Returns the extension including leading `.` (empty string if none).
    #[inline]
    pub fn ext_with_dot(&self) -> &str {
        if self.ext_dot == NO_EXT_DOT {
            ""
        } else {
            &self.name[self.ext_dot as usize..]
        }
    }

    /// Reconstructs the full path using the interned `DirPool`.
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
pub fn compute_ext_dot(name: &str) -> u16 {
    match name.rfind('.') {
        Some(pos) if pos > 0 && pos + 1 < name.len() && pos < u16::MAX as usize => pos as u16,
        _ => NO_EXT_DOT,
    }
}

/// Splits an arbitrary filename string into `(stem, ext_without_dot)`.
#[inline]
pub fn split_stem_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    let dot = compute_ext_dot(name);
    if dot == NO_EXT_DOT {
        (name, "")
    } else {
        (&name[..dot as usize], &name[(dot as usize) + 1..])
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
    pub fn is_error(self) -> bool {
        matches!(
            self,
            Self::ConflictIntra | Self::ConflictDisk | Self::InvalidName
        )
    }

    #[inline]
    pub fn is_actionable(self) -> bool {
        matches!(self, Self::Ready | Self::AutoResolved)
    }

    /// Static Traditional Chinese label for UI projection (zero heap allocation).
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

/// Parallel SoA preview entry for one `FileEntry`.
/// When unchanged, `new_name` is `None` (zero heap allocation).
#[derive(Debug, Clone)]
pub struct PreviewResult {
    pub new_name: Option<Box<str>>,
    pub status: RowStatus,
    pub error: ErrorCode,
}

impl Default for PreviewResult {
    fn default() -> Self {
        Self {
            new_name: None,
            status: RowStatus::Unchanged,
            error: ErrorCode::None,
        }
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
pub fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let (mut i, mut j) = (0usize, 0usize);

    while i < ab.len() && j < bb.len() {
        if ab[i].is_ascii_digit() && bb[j].is_ascii_digit() {
            let a_start = i;
            while i < ab.len() && ab[i].is_ascii_digit() {
                i += 1;
            }
            let b_start = j;
            while j < bb.len() && bb[j].is_ascii_digit() {
                j += 1;
            }
            // Strip leading zeros for numeric magnitude comparison.
            let a_trim = &ab[a_start..i];
            let b_trim = &bb[b_start..j];
            let a_nz = a_trim
                .iter()
                .position(|&c| c != b'0')
                .map(|p| &a_trim[p..])
                .unwrap_or(&[]);
            let b_nz = b_trim
                .iter()
                .position(|&c| c != b'0')
                .map(|p| &b_trim[p..])
                .unwrap_or(&[]);

            match a_nz.len().cmp(&b_nz.len()).then_with(|| a_nz.cmp(b_nz)) {
                Ordering::Equal => {
                    // Tie-break on raw digit run length so `01` and `1` stay deterministic.
                    match a_trim.len().cmp(&b_trim.len()) {
                        Ordering::Equal => continue,
                        ord => return ord,
                    }
                }
                ord => return ord,
            }
        } else {
            let ac = ab[i].to_ascii_lowercase();
            let bc = bb[j].to_ascii_lowercase();
            match ac.cmp(&bc) {
                Ordering::Equal => {
                    i += 1;
                    j += 1;
                }
                ord => return ord,
            }
        }
    }
    ab.len().cmp(&bb.len())
}
