//! Safe Dynamic Output Folder path rendering and traversal sanitization.

use super::render::render_part;
use super::{TagContext, TemplatePart};
use crate::core::collision::{is_illegal_filename_char, is_windows_reserved_name};

pub(super) fn render_target_dir_with_bufs(
    parts: &[TemplatePart],
    ctx: &TagContext<'_>,
    raw: &mut String,
    tag_buf: &mut String,
    out: &mut String,
) {
    raw.clear();
    for part in parts {
        if let TemplatePart::Literal(s) = part {
            raw.push_str(s);
        } else {
            tag_buf.clear();
            render_part(part, ctx, tag_buf);
            push_sanitized_dir_segment(tag_buf, raw);
        }
    }
    normalize_dynamic_dir_path(raw, out);
}

/// Sanitizes a dynamically expanded tag segment (replaces illegal chars and collapses
/// any `..` runs to `_`) before appending to `out`.
fn push_sanitized_dir_segment(segment: &str, out: &mut String) {
    let needs_clean = segment.contains("..") || segment.chars().any(is_illegal_filename_char);
    if !needs_clean {
        push_trimmed_dir_segment(segment, out);
        return;
    }
    let mut write_buf = String::with_capacity(segment.len());
    let mut prev_was_dot = false;
    for ch in segment.chars() {
        let mapped = if is_illegal_filename_char(ch) {
            '_'
        } else {
            ch
        };
        if mapped == '.' && prev_was_dot {
            write_buf.pop();
            write_buf.push('_');
            prev_was_dot = false;
        } else {
            prev_was_dot = mapped == '.';
            write_buf.push(mapped);
        }
    }
    push_trimmed_dir_segment(&write_buf, out);
}

fn push_trimmed_dir_segment(raw: &str, out: &mut String) {
    let trimmed = raw.trim().trim_end_matches(['.', ' ']);
    if trimmed.is_empty() || trimmed == "." {
        return;
    }
    if is_windows_reserved_name(trimmed) {
        out.push('_');
    }
    out.push_str(trimmed);
}

fn is_windows_drive_prefix(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn normalize_dynamic_dir_path(raw: &str, out: &mut String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let start_len = out.len();
    let unc = trimmed.starts_with(r"\\");
    let sep = std::path::MAIN_SEPARATOR;
    if unc {
        out.push(sep);
        out.push(sep);
    }
    let body = if unc {
        trimmed.trim_start_matches(['\\', '/'])
    } else {
        trimmed
    };
    let mut first = true;
    for comp in body.split(['\\', '/']) {
        let seg = comp.trim();
        if seg.is_empty() || seg == "." || seg == ".." {
            continue;
        }
        if !first {
            out.push(sep);
        }
        let skip_reserved_check = first && (unc || is_windows_drive_prefix(seg));
        if !skip_reserved_check && is_windows_reserved_name(seg) {
            out.push('_');
        }
        out.push_str(seg);
        first = false;
    }
    let written = out.get(start_len..).unwrap_or("");
    if !unc && is_windows_drive_prefix(written) {
        out.push(sep);
    } else if trimmed.starts_with('/') && !unc && !written.starts_with('/') {
        out.insert(start_len, '/');
    }
}
