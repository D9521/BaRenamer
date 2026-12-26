//! Zero-dependency RFC 4180 CSV importer (`<CSV:col>` tag data & 2-column rename mapping)
//! and UTF-8 BOM preview/audit CSV exporter.

use crate::core::collision::normalize_name_key;
use crate::core::config::read_utf8_bounded;
use crate::core::model::{DirPool, FileEntry, PreviewResult};
use crate::core::tags::{append_fmt, unix_secs_to_local};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

/// Upper bound (32 MiB) for importing CSV files into memory.
pub const MAX_CSV_FILE_BYTES: u64 = 32 * 1024 * 1024;

/// How imported CSV rows are matched to file entries during pipeline evaluation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CsvMatchMode {
    /// Match CSV row `i` to the `i`-th enabled entry (0-based sequence order).
    #[default]
    ByRowOrder,
    /// Match by column 1 (case-insensitive full filename or stem).
    ByFilenameColumn,
}

/// Imported CSV data table ready for `<CSV:col>` tag lookup.
#[derive(Debug, Clone, Default)]
pub struct CsvTable {
    pub source_name: String,
    pub has_header: bool,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub match_mode: CsvMatchMode,
    filename_index: HashMap<String, usize>,
}

impl CsvTable {
    /// Parses CSV text (stripping UTF-8 BOM if present) into a `CsvTable`.
    #[must_use]
    pub fn parse(
        source_name: impl Into<String>,
        raw_text: &str,
        has_header: bool,
        match_mode: CsvMatchMode,
    ) -> Self {
        let cleaned = raw_text.strip_prefix('\u{FEFF}').unwrap_or(raw_text);
        let delimiter = detect_delimiter(cleaned);
        let mut all_rows = parse_csv_records(cleaned, delimiter);
        all_rows.retain(|r| r.iter().any(|c| !c.trim().is_empty()));

        let (headers, rows) = if has_header && !all_rows.is_empty() {
            let hdr = all_rows.remove(0);
            (hdr, all_rows)
        } else {
            let col_count = all_rows.iter().map(Vec::len).max().unwrap_or(0);
            let hdr = (1..=col_count).map(|i| format!("欄位 {i}")).collect();
            (hdr, all_rows)
        };

        let mut table = Self {
            source_name: source_name.into(),
            has_header,
            headers,
            rows,
            match_mode,
            filename_index: HashMap::new(),
        };
        table.rebuild_filename_index();
        table
    }

    /// Loads a CSV file from disk (UTF-8 / UTF-8 BOM) with a 32 MiB safety ceiling.
    ///
    /// # Errors
    /// Returns an I/O error if reading fails or the file exceeds `MAX_CSV_FILE_BYTES`.
    pub fn load_file(
        path: &Path,
        has_header: bool,
        match_mode: CsvMatchMode,
    ) -> std::io::Result<Self> {
        let text = read_csv_file_bounded(path)?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("data.csv");
        Ok(Self::parse(name, &text, has_header, match_mode))
    }

    /// Switches matching strategy without re-parsing the CSV.
    pub fn set_match_mode(&mut self, mode: CsvMatchMode) {
        self.match_mode = mode;
    }

    /// Returns the number of data rows.
    #[inline]
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Returns the maximum number of columns across headers and rows.
    #[inline]
    #[must_use]
    pub fn col_count(&self) -> usize {
        self.headers
            .len()
            .max(self.rows.iter().map(Vec::len).max().unwrap_or(0))
    }

    /// Looks up a 1-based column value for an entry at `seq_index`.
    #[must_use]
    pub fn lookup_cell(
        &self,
        entry: &FileEntry,
        seq_index: usize,
        one_based_col: usize,
    ) -> Option<&str> {
        let col_idx = one_based_col.checked_sub(1)?;
        let row = match self.match_mode {
            CsvMatchMode::ByRowOrder => self.rows.get(seq_index)?,
            CsvMatchMode::ByFilenameColumn => {
                let full_key = normalize_name_key(&entry.name);
                let row_idx = self.filename_index.get(&full_key).copied().or_else(|| {
                    let stem_key = normalize_name_key(entry.stem());
                    self.filename_index.get(&stem_key).copied()
                })?;
                self.rows.get(row_idx)?
            }
        };
        row.get(col_idx).map(String::as_str)
    }

    /// Builds a direct `entry_id -> new_name` override map from a 2-column CSV
    /// (`col 1 = original filename or stem`, `col 2 = target filename`), or row-order col 2.
    #[must_use]
    pub fn build_rename_overrides(&self, entries: &[FileEntry]) -> HashMap<u32, String> {
        let mut overrides = HashMap::new();
        let target_col = if self.col_count() >= 2 { 2 } else { 1 };
        let mut seq = 0usize;
        for entry in entries {
            if !entry.is_enabled() {
                continue;
            }
            if let Some(val) = self.lookup_cell(entry, seq, target_col) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    overrides.insert(entry.id, trimmed.to_string());
                }
            }
            seq += 1;
        }
        overrides
    }

    fn rebuild_filename_index(&mut self) {
        self.filename_index.clear();
        for (idx, row) in self.rows.iter().enumerate() {
            let Some(first) = row.first().map(|s| s.trim()).filter(|s| !s.is_empty()) else {
                continue;
            };
            let key = normalize_name_key(first);
            self.filename_index.entry(key).or_insert(idx);
        }
    }
}

/// Formats the current preview list into Excel-compatible UTF-8 BOM CSV text.
#[must_use]
pub fn format_preview_csv(
    entries: &[FileEntry],
    dirs: &DirPool,
    previews: &[PreviewResult],
    default_target_dir: Option<&Path>,
) -> String {
    let mut out = String::with_capacity(entries.len().saturating_mul(128) + 128);
    // UTF-8 BOM so Microsoft Excel opens Traditional Chinese cleanly without mojibake.
    out.push('\u{FEFF}');
    out.push_str("序號,啟用,狀態,原資料夾,原檔名,目標資料夾,新檔名,修改時間變更,備註\r\n");

    for (idx, entry) in entries.iter().enumerate() {
        let prev = previews.get(idx);
        let orig_dir = dirs
            .get(entry.dir_id)
            .map_or_default(|p| p.to_string_lossy().into_owned());
        let dst_dir = prev
            .and_then(PreviewResult::target_dir)
            .map(ToOwned::to_owned)
            .or_else(|| default_target_dir.map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_else(|| orig_dir.clone());
        let new_name = prev
            .and_then(|p| p.new_name.as_deref())
            .unwrap_or(&entry.name);
        let status = prev.map_or("無變更", |p| p.status.label_zh_tw());
        let detail = prev.map_or("", |p| p.error.label_zh_tw());
        let ts_text = prev
            .and_then(PreviewResult::new_modified_secs)
            .and_then(unix_secs_to_local)
            .map_or_default(|dt| dt.format("%Y-%m-%d %H:%M:%S").to_string());

        append_fmt(&mut out, format_args!("{},", idx + 1));
        push_csv_field(&mut out, if entry.is_enabled() { "Y" } else { "N" });
        out.push(',');
        push_csv_field(&mut out, status);
        out.push(',');
        push_csv_field(&mut out, &orig_dir);
        out.push(',');
        push_csv_field(&mut out, &entry.name);
        out.push(',');
        push_csv_field(&mut out, &dst_dir);
        out.push(',');
        push_csv_field(&mut out, new_name);
        out.push(',');
        push_csv_field(&mut out, &ts_text);
        out.push(',');
        push_csv_field(&mut out, detail);
        out.push_str("\r\n");
    }
    out
}

/// Writes the formatted preview CSV directly to `path`.
///
/// # Errors
/// Returns an I/O error if creating or writing the CSV file fails.
pub fn export_preview_csv(
    path: &Path,
    entries: &[FileEntry],
    dirs: &DirPool,
    previews: &[PreviewResult],
    default_target_dir: Option<&Path>,
) -> std::io::Result<()> {
    let content = format_preview_csv(entries, dirs, previews, default_target_dir);
    fs::write(path, content)
}

/// Reads a CSV file from disk enforcing `MAX_CSV_FILE_BYTES` to prevent OOM.
///
/// # Errors
/// Returns an I/O error if reading fails or the file exceeds `MAX_CSV_FILE_BYTES`.
pub fn read_csv_file_bounded(path: &Path) -> std::io::Result<String> {
    read_utf8_bounded(path, MAX_CSV_FILE_BYTES)
}

fn is_formula_injection_prefix(field: &str) -> bool {
    field.starts_with(['=', '+', '-', '@', '\t', '\r'])
}

fn push_csv_field(out: &mut String, field: &str) {
    let neutralize = is_formula_injection_prefix(field);
    let needs_quote = field.contains([',', '"', '\r', '\n']);
    if !needs_quote {
        if neutralize {
            out.push('\'');
        }
        out.push_str(field);
        return;
    }
    out.push('"');
    if neutralize {
        out.push('\'');
    }
    for ch in field.chars() {
        if ch == '"' {
            out.push_str("\"\"");
        } else {
            out.push(ch);
        }
    }
    out.push('"');
}

fn detect_delimiter(text: &str) -> char {
    let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let commas = first_line.matches(',').count();
    let tabs = first_line.matches('\t').count();
    let semis = first_line.matches(';').count();
    if tabs > commas && tabs >= semis {
        '\t'
    } else if semis > commas && semis > tabs {
        ';'
    } else {
        ','
    }
}

fn parse_csv_records(input: &str, delimiter: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_quotes {
            step_quoted_csv_char(ch, &mut chars, &mut field, &mut in_quotes);
            continue;
        }
        if ch == '"' && field.is_empty() {
            in_quotes = true;
        } else if ch == delimiter {
            row.push(std::mem::take(&mut field));
        } else if ch == '\r' || ch == '\n' {
            if ch == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(ch);
        }
    }

    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

fn step_quoted_csv_char(
    ch: char,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    field: &mut String,
    in_quotes: &mut bool,
) {
    if ch != '"' {
        field.push(ch);
    } else if chars.peek() == Some(&'"') {
        chars.next();
        field.push('"');
    } else {
        *in_quotes = false;
    }
}
