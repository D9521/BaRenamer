//! Dialog projection helpers: CSV preview, extension chips, saved presets, and live regex tester.

use super::AppState;
use crate::{AppWindow, CsvPreviewRow, ExtChipItem, RegexCaptureRow, SavedPresetItem};
use barenamer::core::pipeline::{RenameMethod, ReplaceOccurrence};
use barenamer::core::preset::list_saved_presets;
use barenamer::core::regex_tools::inspect_regex_match;
use slint::{ModelRc, SharedString, VecModel};

impl AppState {
    pub fn sync_csv_to_ui(&self, window: &AppWindow) {
        if let Some(tbl) = self.csv_table.as_deref() {
            window.set_csv_source_name(SharedString::from(tbl.source_name.as_str()));
            window.set_csv_row_count(i32::try_from(tbl.row_count()).unwrap_or(i32::MAX));
            window.set_csv_col_count(i32::try_from(tbl.col_count()).unwrap_or(i32::MAX));
            let hints: Vec<String> = tbl
                .headers
                .iter()
                .enumerate()
                .take(8)
                .map(|(i, h)| format!("<CSV:{}>={}", i + 1, h.trim()))
                .collect();
            window.set_csv_headers_hint(SharedString::from(hints.join("  ")));
            let preview_rows: Vec<CsvPreviewRow> = tbl
                .rows
                .iter()
                .enumerate()
                .take(50)
                .map(|(i, row)| CsvPreviewRow {
                    line_no: i32::try_from(i + 1).unwrap_or(i32::MAX),
                    summary: SharedString::from(row.join("  |  ")),
                })
                .collect();
            window.set_csv_preview_rows(ModelRc::new(VecModel::from(preview_rows)));
        } else {
            window.set_csv_source_name(SharedString::default());
            window.set_csv_row_count(0);
            window.set_csv_col_count(0);
            window.set_csv_headers_hint(SharedString::default());
            window.set_csv_preview_rows(ModelRc::default());
        }
    }

    pub fn sync_ext_chips_to_ui(&self, window: &AppWindow) {
        let chips: Vec<ExtChipItem> = self
            .store
            .borrow()
            .top_extensions(7)
            .into_iter()
            .map(|(ext, count)| ExtChipItem {
                ext: SharedString::from(ext),
                count: i32::try_from(count).unwrap_or(i32::MAX),
            })
            .collect();
        window.set_ext_chips(ModelRc::new(VecModel::from(chips)));
    }

    pub fn refresh_saved_presets_ui(&mut self, window: &AppWindow) {
        let dir = self.storage.presets_dir();
        let list = list_saved_presets(&dir);
        let ui_items: Vec<SavedPresetItem> = list
            .iter()
            .map(|p| SavedPresetItem {
                name: SharedString::from(p.name.as_str()),
                count: i32::try_from(p.method_count).unwrap_or(i32::MAX),
                summary: SharedString::from(p.summary.as_str()),
            })
            .collect();
        self.saved_presets_cache = list;
        window.set_saved_presets(ModelRc::new(VecModel::from(ui_items)));
    }

    pub fn update_regex_tester_ui(
        &self,
        window: &AppWindow,
        pattern: &str,
        repl: &str,
        sample: &str,
    ) {
        let (case_sensitive, occurrence) = self
            .regex_helper_target
            .and_then(|idx| self.methods.get(idx))
            .map_or((false, ReplaceOccurrence::All), |m| match &m.method {
                RenameMethod::Replace {
                    case_sensitive,
                    occurrence,
                    ..
                } => (*case_sensitive, *occurrence),
                RenameMethod::RemovePattern { case_sensitive, .. } => {
                    (*case_sensitive, ReplaceOccurrence::All)
                }
                _ => (false, ReplaceOccurrence::All),
            });

        match inspect_regex_match(pattern, repl, case_sensitive, occurrence, sample) {
            Ok(info) => {
                window.set_regex_test_error(SharedString::default());
                window.set_regex_test_match_count(
                    i32::try_from(info.match_count).unwrap_or(i32::MAX),
                );
                window.set_regex_test_result(SharedString::from(info.result_preview));
                let rows: Vec<RegexCaptureRow> = info
                    .captures
                    .into_iter()
                    .map(|c| RegexCaptureRow {
                        token: SharedString::from(c.token),
                        value: SharedString::from(c.value),
                    })
                    .collect();
                window.set_regex_test_captures(ModelRc::new(VecModel::from(rows)));
            }
            Err(err_msg) => {
                window.set_regex_test_error(SharedString::from(err_msg));
                window.set_regex_test_match_count(0);
                window.set_regex_test_result(SharedString::from(sample));
                window
                    .set_regex_test_captures(ModelRc::new(VecModel::<RegexCaptureRow>::default()));
            }
        }
    }
}
