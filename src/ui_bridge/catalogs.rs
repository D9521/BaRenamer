//! Built-in Tag Browser and Regex Recipe catalogs for the UI dialogs.

use crate::{RegexRecipeItem, TagCatalogItem};
use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{CaseMode, MethodNode, RenameMethod, ReplaceOccurrence, TrimMode};
use slint::SharedString;

/// Built-in practical regex recipes for batch file renaming.
pub fn build_regex_recipes() -> Vec<RegexRecipeItem> {
    const RAW: &[(&str, &str, &str, &str)] = &[
        (
            "移除方括號 [...] 內容",
            r"\[[^\]]*\]",
            "",
            "[字幕組] 動畫_01 →  動畫_01",
        ),
        (
            "移除圓括號 (...) 內容",
            r"\([^)]*\)",
            "",
            "photo (copy) → photo ",
        ),
        (
            "前後對調：A - B → B - A",
            r"^(.+?)\s*-\s*(.+)$",
            "$2 - $1",
            "歌手 - 歌名 → 歌名 - 歌手",
        ),
        (
            "日期重排：MM-DD-YYYY → YYYY-MM-DD",
            r"(\d{2})-(\d{2})-(\d{4})",
            "$3-$1-$2",
            "08-14-2025 → 2025-08-14",
        ),
        (
            "移除開頭流水號（01_ / 001. / 1-）",
            r"^\d+[\s._-]+",
            "",
            "001_Report → Report",
        ),
        (
            "壓縮連續空白與底線為單一底線",
            r"[\s_]+",
            "_",
            "my   file__name → my_file_name",
        ),
        (
            "擷取檔名中的數字並轉大寫前綴",
            r"^([a-zA-Z]+)[_\-\s]*(\d+).*$",
            "${1:upper}_$2",
            "img-0042_edit → IMG_0042",
        ),
        (
            "移除特殊符號（僅保留中英數、空白、_-）",
            r"[^\p{L}\p{N}\s_-]+",
            "",
            "測試@#檔名! → 測試檔名",
        ),
    ];
    RAW.iter()
        .map(|&(title, pattern, replace_with, example)| RegexRecipeItem {
            title: SharedString::from(title),
            pattern: SharedString::from(pattern),
            replace_with: SharedString::from(replace_with),
            example: SharedString::from(example),
        })
        .collect()
}

/// Builds the Tag Browser items filtered strictly to `category` (`0..=3`) so `ScrollView`
/// receives only visible uniform-height items (smooth mouse-wheel and scrollbar behavior).
pub fn build_tag_catalog_for_category(category: i32) -> Vec<TagCatalogItem> {
    build_tag_catalog()
        .into_iter()
        .filter(|item| item.category == category)
        .collect()
}

const TAG_CATALOG_ENTRIES: &[(i32, &str, &str, &str)] = &[
    // 0: Name & Sequence
    (0, "<Name>", "原主檔名（不含副檔名）", "DSC_0001"),
    (0, "<Ext>", "原副檔名（不含句點）", "jpg"),
    (
        0,
        "<Inc Nr:1:1:3>",
        "遞增序號（起始:步進:補零）",
        "001, 002, 003",
    ),
    (
        0,
        "<Inc Nr:1:1:3:dir>",
        "遞增序號（依所在資料夾重置）",
        "每目錄從 001 起",
    ),
    (
        0,
        "<Dec Nr:100:1:3>",
        "遞減序號（起始:步進:補零，可加 :dir）",
        "100, 099, 098",
    ),
    (
        0,
        "<Inc Alpha:A>",
        "遞增英文字母（小寫改 a）",
        "A, B, ..., Z, AA",
    ),
    (
        0,
        "<DirName:1>",
        "上一層資料夾名稱（2 為上兩層）",
        "Trip2025",
    ),
    (0, "<Word:1>", "擷取檔名第 N 個單詞", "hello_world → hello"),
    (
        0,
        "<RWord:1>",
        "擷取檔名倒數第 N 個單詞",
        "hello_world → world",
    ),
    (
        0,
        "<Substr:1:4>",
        "擷取子字串（起點:長度，負數倒數）",
        "abcdef → abcd",
    ),
    // 1: Date & Time
    (1, "<Year>", "修改年份（4位）", "2025"),
    (1, "<Month>", "修改月份（補零2位）", "08"),
    (1, "<Day>", "修改日期（補零2位）", "14"),
    (1, "<Hour>", "修改小時（24小時制）", "15"),
    (1, "<Min>", "修改分鐘", "30"),
    (1, "<Sec>", "修改秒數", "05"),
    (
        1,
        "<Year:created>",
        "建立年份（Month/Day 皆可加 :created）",
        "2024",
    ),
    (
        1,
        "<Now Year>",
        "系統當下年份（另支援 Now Month/Day/Hour/Min/Sec）",
        "2026",
    ),
    (1, "<Now Month>", "系統當下月份（補零2位）", "12"),
    (1, "<Now Day>", "系統當下日期（補零2位）", "24"),
    // 2: Image EXIF (Lazy)
    (2, "<Img Year>", "相片拍攝年份（EXIF 惰性讀取）", "2025"),
    (2, "<Img Month>", "相片拍攝月份（EXIF）", "08"),
    (2, "<Img Day>", "相片拍攝日期（EXIF）", "14"),
    (2, "<Img Hour>", "相片拍攝小時（EXIF）", "15"),
    (2, "<Img Min>", "相片拍攝分鐘（EXIF）", "30"),
    (2, "<Img Sec>", "相片拍攝秒數（EXIF）", "05"),
    (2, "<Img CameraMake>", "相機廠牌（EXIF）", "Canon / Sony"),
    (
        2,
        "<Img CameraModel>",
        "相機機型（EXIF）",
        "EOS R5 / ILCE-7M4",
    ),
    // 3: Audio Tags (Lazy)
    (
        3,
        "<Audio Artist>",
        "音訊演出者（ID3/FLAC/MP4 惰性讀取）",
        "Artist",
    ),
    (3, "<Audio Title>", "音訊曲目標題", "Track Title"),
    (3, "<Audio Album>", "音訊專輯名稱", "Album Name"),
    (3, "<Audio Track>", "音訊音軌編號（補零2位）", "01"),
    // 4: Hash, Random, Size & CSV
    (
        4,
        "<Checksum:SHA256:8>",
        "檔案 SHA-256 前 8 碼雜湊（可改長度 1~64，惰性計算）",
        "a3f9c01b",
    ),
    (
        4,
        "<Checksum:SHA256>",
        "檔案完整 64 碼 SHA-256 雜湊",
        "a3f9c01b...9f02",
    ),
    (4, "<Rand:6>", "6 位隨機數字（可改位數 1~32）", "482910"),
    (
        4,
        "<RandAlpha:6>",
        "6 位隨機大寫字母（小寫加 :lower）",
        "KMXQTP",
    ),
    (4, "<RandAlpha:6:lower>", "6 位隨機小寫字母", "kmxqtp"),
    (4, "<FileSize>", "檔案大小（Bytes）", "1048576"),
    (4, "<FileSize:KB>", "檔案大小（KB，另支援 :MB）", "1024"),
    (
        4,
        "<CSV:1>",
        "匯入 CSV 的第 1 欄資料（2 為第 2 欄，依此類推）",
        "依匯入 CSV 內容",
    ),
    (4, "<CSV:2>", "匯入 CSV 的第 2 欄資料", "依匯入 CSV 內容"),
];

/// Builds the full categorized Tag Browser catalog.
pub fn build_tag_catalog() -> Vec<TagCatalogItem> {
    TAG_CATALOG_ENTRIES
        .iter()
        .map(|&(category, syntax, title, example)| TagCatalogItem {
            category,
            syntax: SharedString::from(syntax),
            title: SharedString::from(title),
            example: SharedString::from(example),
        })
        .collect()
}

/// Builds a 1-click quick starter pipeline for common everyday renaming tasks.
pub fn build_quick_starter(starter_id: i32, next_id: &mut u32) -> (&'static str, Vec<MethodNode>) {
    let (label, methods) = quick_starter_methods(starter_id);
    let nodes = methods
        .into_iter()
        .map(|m| {
            let id = *next_id;
            *next_id = next_id.saturating_add(1);
            MethodNode::new(id, m)
        })
        .collect();
    (label, nodes)
}

fn quick_starter_methods(starter_id: i32) -> (&'static str, Vec<RenameMethod>) {
    match starter_id {
        0 => (
            "加前綴 / 後綴",
            vec![RenameMethod::Add {
                text: "新前綴_".to_string(),
                position: 0,
                backwards: false,
                apply_to: ApplyTo::Name,
            }],
        ),
        1 => (
            "批次替換文字",
            vec![RenameMethod::Replace {
                find: " ".to_string(),
                replace_with: "_".to_string(),
                is_regex: false,
                is_wildcard: false,
                case_sensitive: false,
                occurrence: ReplaceOccurrence::All,
                apply_to: ApplyTo::Name,
            }],
        ),
        2 => (
            "流水號重新命名",
            vec![RenameMethod::NewName {
                pattern: "<DirName:1>_<Inc Nr:1:1:3>".to_string(),
                apply_to: ApplyTo::Name,
            }],
        ),
        3 => (
            "照片按拍攝日期命名",
            vec![RenameMethod::NewName {
                pattern: "<Img Year>-<Img Month>-<Img Day>_<Inc Nr:1:1:3>".to_string(),
                apply_to: ApplyTo::Name,
            }],
        ),
        4 => ("移除括號雜訊（正則）", starter_strip_brackets()),
        _ => (
            "副檔名統一小寫",
            vec![RenameMethod::NewCase {
                mode: CaseMode::Lower,
                apply_to: ApplyTo::Extension,
            }],
        ),
    }
}

fn starter_strip_brackets() -> Vec<RenameMethod> {
    vec![
        RenameMethod::RemovePattern {
            pattern: r"[\[\(][^\]\)]*[\]\)]".to_string(),
            is_regex: true,
            is_wildcard: false,
            case_sensitive: false,
            apply_to: ApplyTo::Name,
        },
        RenameMethod::Trim {
            mode: TrimMode::Both,
            chars: " _-".to_string(),
            apply_to: ApplyTo::Name,
        },
    ]
}
