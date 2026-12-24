//! Fast character-level diff for comparing original and renamed filenames.
//!
//! Designed for short filename strings (<= 255 bytes), computing an exact LCS diff
//! in microseconds with zero external dependencies and zero panics.

/// Kind of change for a contiguous segment in a filename diff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    Equal,
    Removed,
    Added,
}

/// One contiguous diff span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffSpan {
    pub kind: DiffKind,
    pub text: String,
}

/// Paired diff view: original segments (Equal/Removed) and new segments (Equal/Added).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NameDiff {
    pub orig_spans: Vec<DiffSpan>,
    pub new_spans: Vec<DiffSpan>,
}

const MAX_LCS_CHARS: usize = 256;

/// Computes character-level diff spans between `orig` and `new_name`.
#[must_use]
pub fn diff_filenames(orig: &str, new_name: &str) -> NameDiff {
    if orig == new_name {
        return same_name_diff(orig);
    }
    let a: Vec<char> = orig.chars().collect();
    let b: Vec<char> = new_name.chars().collect();

    let (prefix_len, suffix_len) = common_affixes(&a, &b);
    let a_mid = a
        .get(prefix_len..a.len().saturating_sub(suffix_len))
        .unwrap_or(&[]);
    let b_mid = b
        .get(prefix_len..b.len().saturating_sub(suffix_len))
        .unwrap_or(&[]);

    let mut orig_spans = Vec::new();
    let mut new_spans = Vec::new();

    if prefix_len > 0
        && let Some(pref) = a.get(..prefix_len)
    {
        let s: String = pref.iter().collect();
        push_span(&mut orig_spans, DiffKind::Equal, &s);
        push_span(&mut new_spans, DiffKind::Equal, &s);
    }

    if a_mid.len() <= MAX_LCS_CHARS && b_mid.len() <= MAX_LCS_CHARS {
        diff_middle_lcs(a_mid, b_mid, &mut orig_spans, &mut new_spans);
    } else {
        let removed: String = a_mid.iter().collect();
        let added: String = b_mid.iter().collect();
        push_span(&mut orig_spans, DiffKind::Removed, &removed);
        push_span(&mut new_spans, DiffKind::Added, &added);
    }

    if suffix_len > 0
        && let Some(suf) = a.get(a.len().saturating_sub(suffix_len)..)
    {
        let s: String = suf.iter().collect();
        push_span(&mut orig_spans, DiffKind::Equal, &s);
        push_span(&mut new_spans, DiffKind::Equal, &s);
    }

    NameDiff {
        orig_spans,
        new_spans,
    }
}

fn same_name_diff(name: &str) -> NameDiff {
    if name.is_empty() {
        return NameDiff::default();
    }
    let span = DiffSpan {
        kind: DiffKind::Equal,
        text: name.to_string(),
    };
    NameDiff {
        orig_spans: vec![span.clone()],
        new_spans: vec![span],
    }
}

fn common_affixes(a: &[char], b: &[char]) -> (usize, usize) {
    let min_len = a.len().min(b.len());
    let mut prefix = 0usize;
    while prefix < min_len && a.get(prefix) == b.get(prefix) {
        prefix += 1;
    }
    let mut suffix = 0usize;
    let max_suf = min_len.saturating_sub(prefix);
    while suffix < max_suf && a.get(a.len() - 1 - suffix) == b.get(b.len() - 1 - suffix) {
        suffix += 1;
    }
    (prefix, suffix)
}

fn diff_middle_lcs(
    left: &[char],
    right: &[char],
    orig_spans: &mut Vec<DiffSpan>,
    new_spans: &mut Vec<DiffSpan>,
) {
    let rows = left.len();
    let cols_len = right.len();
    let stride = cols_len + 1;
    let mut dp = vec![0u16; (rows + 1) * stride];

    for r in (0..rows).rev() {
        for c in (0..cols_len).rev() {
            let val = if left.get(r) == right.get(c) {
                dp.get((r + 1) * stride + (c + 1))
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1)
            } else {
                let down = dp.get((r + 1) * stride + c).copied().unwrap_or(0);
                let across = dp.get(r * stride + (c + 1)).copied().unwrap_or(0);
                down.max(across)
            };
            if let Some(cell) = dp.get_mut(r * stride + c) {
                *cell = val;
            }
        }
    }

    let (mut row_idx, mut col_idx) = (0usize, 0usize);
    while row_idx < rows && col_idx < cols_len {
        if left.get(row_idx) == right.get(col_idx) {
            if let Some(&ch) = left.get(row_idx) {
                push_char(orig_spans, DiffKind::Equal, ch);
                push_char(new_spans, DiffKind::Equal, ch);
            }
            row_idx += 1;
            col_idx += 1;
        } else {
            let down = dp
                .get((row_idx + 1) * stride + col_idx)
                .copied()
                .unwrap_or(0);
            let across = dp
                .get(row_idx * stride + (col_idx + 1))
                .copied()
                .unwrap_or(0);
            if down >= across {
                if let Some(&ch) = left.get(row_idx) {
                    push_char(orig_spans, DiffKind::Removed, ch);
                }
                row_idx += 1;
            } else {
                if let Some(&ch) = right.get(col_idx) {
                    push_char(new_spans, DiffKind::Added, ch);
                }
                col_idx += 1;
            }
        }
    }
    for &ch in left.get(row_idx..).unwrap_or(&[]) {
        push_char(orig_spans, DiffKind::Removed, ch);
    }
    for &ch in right.get(col_idx..).unwrap_or(&[]) {
        push_char(new_spans, DiffKind::Added, ch);
    }
}

fn push_span(spans: &mut Vec<DiffSpan>, kind: DiffKind, text: &str) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = spans.last_mut()
        && last.kind == kind
    {
        last.text.push_str(text);
        return;
    }
    spans.push(DiffSpan {
        kind,
        text: text.to_string(),
    });
}

fn push_char(spans: &mut Vec<DiffSpan>, kind: DiffKind, ch: char) {
    if let Some(last) = spans.last_mut()
        && last.kind == kind
    {
        last.text.push(ch);
        return;
    }
    spans.push(DiffSpan {
        kind,
        text: ch.to_string(),
    });
}
