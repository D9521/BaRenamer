//! Status bar projection, selected-row diff inspector sync, and human-readable size/time formatting.

use super::store::TableStore;
use crate::{AppWindow, DiffSpanItem};
use barenamer::core::diff::{DiffKind, diff_filenames};
use chrono::{Local, TimeZone};
use slint::{ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// Updates status bar properties on `AppWindow`.
pub fn apply_stats_to_window(
    window: &AppWindow,
    total: usize,
    visible: usize,
    changed: usize,
    issues: usize,
    elapsed_ms: f64,
    has_methods: bool,
) {
    window.set_stat_total(i32::try_from(total).unwrap_or(i32::MAX));
    window.set_stat_visible(i32::try_from(visible).unwrap_or(i32::MAX));
    window.set_stat_changed(i32::try_from(changed).unwrap_or(i32::MAX));
    window.set_stat_issues(i32::try_from(issues).unwrap_or(i32::MAX));
    window.set_stat_elapsed(SharedString::from(format!("{elapsed_ms:.1} ms")));

    let hint = if total == 0 {
        "拖放檔案或按 Ctrl+O / Ctrl+V 加入檔案"
    } else if !has_methods && changed == 0 {
        "尚未加入重命名規則（左側可點快速範本或「+ 新增規則」）"
    } else if issues > 0 {
        "有衝突或非法檔名，點擊左側「衝突／錯誤」可快速篩選"
    } else if changed == 0 {
        "目前規則未產生檔名變更"
    } else {
        "已就緒，按 Ctrl+Enter 或點擊「開始批處理」"
    };
    window.set_status_hint(SharedString::from(hint));
}

pub fn sync_inspector_to_window(window: &AppWindow, store: &TableStore) {
    if let Some(vis) = store.selected_visual_row()
        && let Some((orig, new, dir, meta)) = store.selected_inspector_details()
    {
        let diff = diff_filenames(&orig, &new);
        let orig_spans: Vec<DiffSpanItem> = diff
            .orig_spans
            .into_iter()
            .map(|s| DiffSpanItem {
                kind: diff_kind_int(s.kind),
                text: SharedString::from(s.text),
            })
            .collect();
        let new_spans: Vec<DiffSpanItem> = diff
            .new_spans
            .into_iter()
            .map(|s| DiffSpanItem {
                kind: diff_kind_int(s.kind),
                text: SharedString::from(s.text),
            })
            .collect();
        window.set_selected_row(i32::try_from(vis).unwrap_or(i32::MAX));
        window.set_inspector_orig(SharedString::from(orig));
        window.set_inspector_new(SharedString::from(new));
        window.set_inspector_dir(SharedString::from(dir));
        window.set_inspector_meta(SharedString::from(meta));
        window.set_inspector_manual(store.selected_has_manual_override());
        window.set_inspector_diff_orig(ModelRc::from(Rc::new(VecModel::from(orig_spans))));
        window.set_inspector_diff_new(ModelRc::from(Rc::new(VecModel::from(new_spans))));
    } else {
        window.set_selected_row(-1);
        window.set_inspector_orig(SharedString::default());
        window.set_inspector_new(SharedString::default());
        window.set_inspector_dir(SharedString::default());
        window.set_inspector_meta(SharedString::default());
        window.set_inspector_manual(false);
        window.set_inspector_diff_orig(ModelRc::default());
        window.set_inspector_diff_new(ModelRc::default());
    }
}

fn diff_kind_int(kind: DiffKind) -> i32 {
    match kind {
        DiffKind::Equal => 0,
        DiffKind::Removed => 1,
        DiffKind::Added => 2,
    }
}

/// Formats a Unix timestamp in local time using `fmt`, falling back to `fallback` if invalid.
pub fn format_unix_time_with_fmt(unix_secs: i64, fmt: &str, fallback: &str) -> String {
    Local
        .timestamp_opt(unix_secs, 0)
        .single()
        .map_or_else(|| fallback.to_string(), |dt| dt.format(fmt).to_string())
}

pub(super) fn format_timestamp(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    format_unix_time_with_fmt(unix_secs, "%Y-%m-%d %H:%M", "-")
}

pub(super) fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    #[expect(
        clippy::cast_precision_loss,
        reason = "1-decimal human-readable file size display tolerates f64 rounding above 2^53 bytes"
    )]
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}
