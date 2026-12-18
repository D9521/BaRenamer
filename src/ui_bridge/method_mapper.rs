//! Bidirectional mapping between `core::pipeline::MethodNode` and Slint `MethodCardData`,
//! plus categorized Tag Browser catalog builder.

use crate::{MethodCardData, RegexRecipeItem, TagCatalogItem};
use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    CaseMode, MethodNode, RenameMethod, RenumberMode, ReplaceOccurrence, ReplacePair, TrimMode,
};
use slint::SharedString;

/// Creates a sensible default `MethodNode` for one of the 10 MVP method kinds (`0..=9`).
pub fn default_method_node(id: u32, kind: i32) -> MethodNode {
    let method = match kind {
        0 => RenameMethod::NewName {
            pattern: "<Name>_<Inc Nr:1:1:3>".to_string(),
            apply_to: ApplyTo::Name,
        },
        1 => RenameMethod::Replace {
            find: String::new(),
            replace_with: String::new(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: false,
            occurrence: ReplaceOccurrence::All,
            apply_to: ApplyTo::Name,
        },
        2 => RenameMethod::Remove {
            start: 1,
            count: 1,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
        3 => RenameMethod::RemovePattern {
            pattern: String::new(),
            is_regex: false,
            is_wildcard: false,
            case_sensitive: false,
            apply_to: ApplyTo::Name,
        },
        4 => RenameMethod::Add {
            text: String::new(),
            position: 0,
            backwards: false,
            apply_to: ApplyTo::Name,
        },
        5 => RenameMethod::NewCase {
            mode: CaseMode::Lower,
            apply_to: ApplyTo::Name,
        },
        6 => RenameMethod::Trim {
            mode: TrimMode::Both,
            chars: String::new(),
            apply_to: ApplyTo::Name,
        },
        7 => RenameMethod::Renumber {
            number_index: 1,
            mode: RenumberMode::Sequential {
                start: 1,
                step: 1,
                reset_per_dir: false,
            },
            zero_pad: 3,
            apply_to: ApplyTo::Name,
        },
        8 => RenameMethod::Move {
            start: 1,
            count: 3,
            dest: 0,
            backwards_src: false,
            backwards_dest: true,
            apply_to: ApplyTo::Name,
        },
        9 => RenameMethod::ListReplace {
            pairs: Vec::new(),
            case_sensitive: false,
            is_regex: false,
            apply_to: ApplyTo::Name,
        },
        _ => RenameMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    };
    MethodNode::new(id, method)
}

/// Projects a `MethodNode` into Slint's `MethodCardData` struct.
pub fn to_card_data(node: &MethodNode) -> MethodCardData {
    let mut card = MethodCardData {
        id: node.id as i32,
        kind: 0,
        title: SharedString::default(),
        summary: SharedString::from(node.method.summary_zh_tw()),
        enabled: node.enabled,
        collapsed: node.collapsed,
        apply_to: 0,
        text_a: SharedString::default(),
        text_b: SharedString::default(),
        num_a: SharedString::default(),
        num_b: SharedString::default(),
        num_c: SharedString::default(),
        num_d: SharedString::default(),
        flag_a: false,
        flag_b: false,
        mode_idx: 0,
        match_mode: 0,
    };

    match &node.method {
        RenameMethod::NewName { pattern, apply_to } => {
            card.kind = 0;
            card.title = SharedString::from("新建名稱");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(pattern.as_str());
        }
        RenameMethod::Replace {
            find,
            replace_with,
            is_regex,
            is_wildcard,
            case_sensitive,
            occurrence,
            apply_to,
        } => {
            card.kind = 1;
            card.title = SharedString::from("替換");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(find.as_str());
            card.text_b = SharedString::from(replace_with.as_str());
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
            card.match_mode = if *is_regex {
                2
            } else if *is_wildcard {
                1
            } else {
                0
            };
            card.mode_idx = match occurrence {
                ReplaceOccurrence::All => 0,
                ReplaceOccurrence::First => 1,
                ReplaceOccurrence::Last => 2,
            };
        }
        RenameMethod::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => {
            card.kind = 2;
            card.title = SharedString::from("移除");
            card.apply_to = apply_to_int(*apply_to);
            card.num_a = SharedString::from(start.to_string());
            card.num_b = SharedString::from(count.to_string());
            card.flag_a = *backwards;
        }
        RenameMethod::RemovePattern {
            pattern,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => {
            card.kind = 3;
            card.title = SharedString::from("移除模式");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(pattern.as_str());
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
            card.match_mode = if *is_regex {
                2
            } else if *is_wildcard {
                1
            } else {
                0
            };
        }
        RenameMethod::Add {
            text,
            position,
            backwards,
            apply_to,
        } => {
            card.kind = 4;
            card.title = SharedString::from("新增");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(text.as_str());
            card.num_a = SharedString::from(position.to_string());
            card.flag_a = *backwards;
            card.mode_idx = if *position == 0 && !*backwards {
                0
            } else if *position == 0 && *backwards {
                1
            } else {
                2
            };
        }
        RenameMethod::NewCase { mode, apply_to } => {
            card.kind = 5;
            card.title = SharedString::from("大小寫轉換");
            card.apply_to = apply_to_int(*apply_to);
            card.mode_idx = match mode {
                CaseMode::Lower => 0,
                CaseMode::Upper => 1,
                CaseMode::Title => 2,
                CaseMode::Sentence => 3,
                CaseMode::Invert => 4,
            };
        }
        RenameMethod::Trim {
            mode,
            chars,
            apply_to,
        } => {
            card.kind = 6;
            card.title = SharedString::from("修剪");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(chars.as_str());
            card.mode_idx = match mode {
                TrimMode::Start => 0,
                TrimMode::End => 1,
                TrimMode::Both => 2,
            };
        }
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => {
            card.kind = 7;
            card.title = SharedString::from("重新編號");
            card.apply_to = apply_to_int(*apply_to);
            card.num_a = SharedString::from(number_index.to_string());
            card.num_d = SharedString::from(zero_pad.to_string());
            match mode {
                RenumberMode::Sequential {
                    start,
                    step,
                    reset_per_dir,
                } => {
                    card.mode_idx = 0;
                    card.num_b = SharedString::from(start.to_string());
                    card.num_c = SharedString::from(step.to_string());
                    card.flag_a = *reset_per_dir;
                }
                RenumberMode::Relative { offset } => {
                    card.mode_idx = 1;
                    card.num_b = SharedString::from(offset.to_string());
                }
            }
        }
        RenameMethod::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => {
            card.kind = 8;
            card.title = SharedString::from("移動片段");
            card.apply_to = apply_to_int(*apply_to);
            card.num_a = SharedString::from(start.to_string());
            card.num_b = SharedString::from(count.to_string());
            card.num_c = SharedString::from(dest.to_string());
            card.flag_a = *backwards_src;
            card.flag_b = *backwards_dest;
        }
        RenameMethod::ListReplace {
            pairs,
            case_sensitive,
            is_regex,
            apply_to,
        } => {
            card.kind = 9;
            card.title = SharedString::from("批量對照");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(format_replace_pairs(pairs));
            card.flag_a = *is_regex;
            card.flag_b = *case_sensitive;
        }
        RenameMethod::NameList { lines, apply_to } => {
            card.kind = 10;
            card.title = SharedString::from("自訂清單");
            card.apply_to = apply_to_int(*apply_to);
            card.text_a = SharedString::from(lines.join("\n"));
        }
    }

    card
}

/// Applies a text field edit to `node`.
pub fn apply_text_edit(node: &mut MethodNode, field: &str, value: &str) {
    match &mut node.method {
        RenameMethod::NewName { pattern, .. } if field == "text_a" => {
            *pattern = value.to_string();
        }
        RenameMethod::Replace {
            find, replace_with, ..
        } => match field {
            "text_a" => *find = value.to_string(),
            "text_b" => *replace_with = value.to_string(),
            _ => {}
        },
        RenameMethod::Remove { start, count, .. } => match field {
            "num_a" => *start = value.trim().parse().unwrap_or(1),
            "num_b" => *count = value.trim().parse().unwrap_or(0),
            _ => {}
        },
        RenameMethod::RemovePattern { pattern, .. } if field == "text_a" => {
            *pattern = value.to_string();
        }
        RenameMethod::Add { text, position, .. } => match field {
            "text_a" => *text = value.to_string(),
            "num_a" => {
                // Keep >= 1 when editing custom position so temporarily clearing the input
                // does not snap `mode_idx` back to Prefix/Suffix when toggling checkboxes!
                let parsed = value.trim().parse::<usize>().unwrap_or(1);
                *position = parsed.max(1);
            }
            _ => {}
        },
        RenameMethod::Trim { chars, .. } if field == "text_a" => {
            *chars = value.to_string();
        }
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            ..
        } => match field {
            "num_a" => *number_index = value.trim().parse().unwrap_or(1),
            "num_d" => *zero_pad = value.trim().parse().unwrap_or(0),
            "num_b" => match mode {
                RenumberMode::Sequential { start, .. } => {
                    *start = value.trim().parse().unwrap_or(1);
                }
                RenumberMode::Relative { offset } => {
                    *offset = value.trim().parse().unwrap_or(0);
                }
            },
            "num_c" => {
                if let RenumberMode::Sequential { step, .. } = mode {
                    *step = value.trim().parse().unwrap_or(1);
                }
            }
            _ => {}
        },
        RenameMethod::Move {
            start, count, dest, ..
        } => match field {
            "num_a" => *start = value.trim().parse().unwrap_or(1),
            "num_b" => *count = value.trim().parse().unwrap_or(0),
            "num_c" => *dest = value.trim().parse().unwrap_or(0),
            _ => {}
        },
        RenameMethod::ListReplace { pairs, .. } if field == "text_a" => {
            *pairs = parse_replace_pairs(value);
        }
        RenameMethod::NameList { lines, .. } if field == "text_a" => {
            *lines = value
                .lines()
                .map(|l| l.trim_end_matches('\r').to_string())
                .collect();
        }
        _ => {}
    }
}

/// Applies a boolean flag edit to `node`.
pub fn apply_flag_edit(node: &mut MethodNode, field: &str, value: bool) {
    match &mut node.method {
        RenameMethod::Replace {
            is_regex,
            case_sensitive,
            ..
        }
        | RenameMethod::RemovePattern {
            is_regex,
            case_sensitive,
            ..
        }
        | RenameMethod::ListReplace {
            is_regex,
            case_sensitive,
            ..
        } => match field {
            "flag_a" => *is_regex = value,
            "flag_b" => *case_sensitive = value,
            _ => {}
        },
        RenameMethod::Remove { backwards, .. } | RenameMethod::Add { backwards, .. } => {
            if field == "flag_a" {
                *backwards = value;
            }
        }
        RenameMethod::Renumber {
            mode: RenumberMode::Sequential { reset_per_dir, .. },
            ..
        } => {
            if field == "flag_a" {
                *reset_per_dir = value;
            }
        }
        RenameMethod::Move {
            backwards_src,
            backwards_dest,
            ..
        } => match field {
            "flag_a" => *backwards_src = value,
            "flag_b" => *backwards_dest = value,
            _ => {}
        },
        _ => {}
    }
}

/// Applies an integer selector edit (`apply_to` or `mode_idx`) to `node`.
pub fn apply_int_edit(node: &mut MethodNode, field: &str, value: i32) {
    if field == "apply_to" {
        let scope = int_to_apply_to(value);
        match &mut node.method {
            RenameMethod::NewName { apply_to, .. }
            | RenameMethod::Replace { apply_to, .. }
            | RenameMethod::Remove { apply_to, .. }
            | RenameMethod::RemovePattern { apply_to, .. }
            | RenameMethod::Add { apply_to, .. }
            | RenameMethod::NewCase { apply_to, .. }
            | RenameMethod::Trim { apply_to, .. }
            | RenameMethod::Renumber { apply_to, .. }
            | RenameMethod::Move { apply_to, .. }
            | RenameMethod::ListReplace { apply_to, .. }
            | RenameMethod::NameList { apply_to, .. } => *apply_to = scope,
        }
        return;
    }

    if field == "match_mode" {
        match &mut node.method {
            RenameMethod::Replace {
                is_regex,
                is_wildcard,
                ..
            }
            | RenameMethod::RemovePattern {
                is_regex,
                is_wildcard,
                ..
            } => {
                *is_wildcard = value == 1;
                *is_regex = value == 2;
            }
            _ => {}
        }
        return;
    }

    if field == "mode_idx" {
        match &mut node.method {
            RenameMethod::Add {
                position,
                backwards,
                ..
            } => match value {
                0 => {
                    *position = 0;
                    *backwards = false;
                }
                1 => {
                    *position = 0;
                    *backwards = true;
                }
                _ => {
                    if *position == 0 {
                        *position = 1;
                    }
                }
            },
            RenameMethod::Replace { occurrence, .. } => {
                *occurrence = match value {
                    1 => ReplaceOccurrence::First,
                    2 => ReplaceOccurrence::Last,
                    _ => ReplaceOccurrence::All,
                };
            }
            RenameMethod::NewCase { mode, .. } => {
                *mode = match value {
                    1 => CaseMode::Upper,
                    2 => CaseMode::Title,
                    3 => CaseMode::Sentence,
                    4 => CaseMode::Invert,
                    _ => CaseMode::Lower,
                };
            }
            RenameMethod::Trim { mode, .. } => {
                *mode = match value {
                    0 => TrimMode::Start,
                    1 => TrimMode::End,
                    _ => TrimMode::Both,
                };
            }
            RenameMethod::Renumber { mode, .. } => {
                *mode = if value == 1 {
                    RenumberMode::Relative { offset: 1 }
                } else {
                    RenumberMode::Sequential {
                        start: 1,
                        step: 1,
                        reset_per_dir: false,
                    }
                };
            }
            _ => {}
        }
    }
}

/// Appends a tag or regex token to a specific field (`text_a` or `text_b`) on `node`.
pub fn append_tag_to_field(node: &mut MethodNode, field: &str, tag: &str) {
    match &mut node.method {
        RenameMethod::NewName { pattern, .. } => pattern.push_str(tag),
        RenameMethod::Add { text, .. } => text.push_str(tag),
        RenameMethod::RemovePattern { pattern, .. } => pattern.push_str(tag),
        RenameMethod::Replace {
            find, replace_with, ..
        } => {
            if field == "text_b" {
                replace_with.push_str(tag);
            } else {
                find.push_str(tag);
            }
        }
        _ => {}
    }
}

/// Applies a regex recipe `(pattern, replace_with)` to a `Replace` or `RemovePattern` method card.
/// If a recipe specifies a non-empty `replace_with` on a `RemovePattern` card, upgrades the card
/// cleanly into `Replace` so the result matches the recipe's promised output!
pub fn apply_regex_recipe_to_node(node: &mut MethodNode, pattern: &str, replace_with: &str) {
    match &mut node.method {
        RenameMethod::Replace {
            find,
            replace_with: repl,
            is_regex,
            is_wildcard,
            ..
        } => {
            *find = pattern.to_string();
            *repl = replace_with.to_string();
            *is_regex = true;
            *is_wildcard = false;
        }
        RenameMethod::RemovePattern {
            pattern: pat,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => {
            if replace_with.is_empty() {
                *pat = pattern.to_string();
                *is_regex = true;
                *is_wildcard = false;
            } else {
                let cs = *case_sensitive;
                let scope = *apply_to;
                node.method = RenameMethod::Replace {
                    find: pattern.to_string(),
                    replace_with: replace_with.to_string(),
                    is_regex: true,
                    is_wildcard: false,
                    case_sensitive: cs,
                    occurrence: ReplaceOccurrence::All,
                    apply_to: scope,
                };
            }
        }
        _ => {}
    }
}

/// Builds a 1-click quick starter pipeline for common everyday renaming tasks.
pub fn build_quick_starter(starter_id: i32, next_id: &mut u32) -> (&'static str, Vec<MethodNode>) {
    let mut alloc = || {
        let id = *next_id;
        *next_id += 1;
        id
    };
    match starter_id {
        0 => (
            "加前綴 / 後綴",
            vec![MethodNode::new(
                alloc(),
                RenameMethod::Add {
                    text: "新前綴_".to_string(),
                    position: 0,
                    backwards: false,
                    apply_to: ApplyTo::Name,
                },
            )],
        ),
        1 => (
            "批次替換文字",
            vec![MethodNode::new(
                alloc(),
                RenameMethod::Replace {
                    find: " ".to_string(),
                    replace_with: "_".to_string(),
                    is_regex: false,
                    is_wildcard: false,
                    case_sensitive: false,
                    occurrence: ReplaceOccurrence::All,
                    apply_to: ApplyTo::Name,
                },
            )],
        ),
        2 => (
            "流水號重新命名",
            vec![MethodNode::new(
                alloc(),
                RenameMethod::NewName {
                    pattern: "<DirName:1>_<Inc Nr:1:1:3>".to_string(),
                    apply_to: ApplyTo::Name,
                },
            )],
        ),
        3 => (
            "照片按拍攝日期命名",
            vec![MethodNode::new(
                alloc(),
                RenameMethod::NewName {
                    pattern: "<Img Year>-<Img Month>-<Img Day>_<Inc Nr:1:1:3>".to_string(),
                    apply_to: ApplyTo::Name,
                },
            )],
        ),
        4 => (
            "移除括號雜訊（正則）",
            vec![
                MethodNode::new(
                    alloc(),
                    RenameMethod::RemovePattern {
                        pattern: r"[\[\(][^\]\)]*[\]\)]".to_string(),
                        is_regex: true,
                        is_wildcard: false,
                        case_sensitive: false,
                        apply_to: ApplyTo::Name,
                    },
                ),
                MethodNode::new(
                    alloc(),
                    RenameMethod::Trim {
                        mode: TrimMode::Both,
                        chars: " _-".to_string(),
                        apply_to: ApplyTo::Name,
                    },
                ),
            ],
        ),
        _ => (
            "副檔名統一小寫",
            vec![MethodNode::new(
                alloc(),
                RenameMethod::NewCase {
                    mode: CaseMode::Lower,
                    apply_to: ApplyTo::Extension,
                },
            )],
        ),
    }
}

/// Built-in practical regex recipes for batch file renaming.
pub fn build_regex_recipes() -> Vec<RegexRecipeItem> {
    let raw: &[(&str, &str, &str, &str)] = &[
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
    raw.iter()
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

/// Builds the full categorized Tag Browser catalog.
pub fn build_tag_catalog() -> Vec<TagCatalogItem> {
    let raw: &[(i32, &str, &str, &str)] = &[
        // 0: Name & Sequence
        (0, "<Name>", "原主檔名（不含副檔名）", "DSC_0001"),
        (0, "<Ext>", "原副檔名（不含句點）", "jpg"),
        (0, "<Inc Nr:1:1:3>", "遞增序號（起始:步進:補零）", "001, 002, 003"),
        (0, "<Inc Nr:1:1:3:dir>", "遞增序號（依所在資料夾重置）", "每目錄從 001 起"),
        (0, "<Inc Alpha:A>", "遞增英文字母（小寫改 a）", "A, B, ..., Z, AA"),
        (0, "<DirName:1>", "上一層資料夾名稱（2 為上兩層）", "Trip2025"),
        (0, "<Word:1>", "擷取檔名第 N 個單詞", "hello_world → hello"),
        (0, "<Substr:1:4>", "擷取子字串（起點:長度，負數倒數）", "abcdef → abcd"),
        // 1: Date & Time
        (1, "<Year>", "修改年份（4位）", "2025"),
        (1, "<Month>", "修改月份（補零2位）", "08"),
        (1, "<Day>", "修改日期（補零2位）", "14"),
        (1, "<Hour>", "修改小時（24小時制）", "15"),
        (1, "<Min>", "修改分鐘", "30"),
        (1, "<Sec>", "修改秒數", "05"),
        (1, "<Year:created>", "建立年份（Month/Day 皆可加 :created）", "2024"),
        // 2: Image EXIF (Lazy)
        (2, "<Img Year>", "相片拍攝年份（EXIF 惰性讀取）", "2025"),
        (2, "<Img Month>", "相片拍攝月份（EXIF）", "08"),
        (2, "<Img Day>", "相片拍攝日期（EXIF）", "14"),
        (2, "<Img CameraMake>", "相機廠牌（EXIF）", "Canon / Sony"),
        (2, "<Img CameraModel>", "相機機型（EXIF）", "EOS R5 / ILCE-7M4"),
        // 3: Audio Tags (Lazy)
        (3, "<Audio Artist>", "音訊演出者（ID3/FLAC/MP4 惰性讀取）", "Artist"),
        (3, "<Audio Title>", "音訊曲目標題", "Track Title"),
        (3, "<Audio Album>", "音訊專輯名稱", "Album Name"),
        (3, "<Audio Track>", "音訊音軌編號（補零2位）", "01"),
    ];
    raw.iter()
        .map(|&(category, syntax, title, example)| TagCatalogItem {
            category,
            syntax: SharedString::from(syntax),
            title: SharedString::from(title),
            example: SharedString::from(example),
        })
        .collect()
}

fn apply_to_int(scope: ApplyTo) -> i32 {
    match scope {
        ApplyTo::Name => 0,
        ApplyTo::Extension => 1,
        ApplyTo::NameAndExtension => 2,
    }
}

fn int_to_apply_to(val: i32) -> ApplyTo {
    match val {
        1 => ApplyTo::Extension,
        2 => ApplyTo::NameAndExtension,
        _ => ApplyTo::Name,
    }
}

/// Serializes `ListReplace` pairs as clean multi-line `find => replace`.
fn format_replace_pairs(pairs: &[ReplacePair]) -> String {
    pairs
        .iter()
        .filter(|p| !p.find.is_empty() || !p.replace_with.is_empty())
        .map(|p| format!("{} => {}", p.find, p.replace_with))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Parses multi-line `find => replace` pairs (also falls back to `;`-separated single line).
fn parse_replace_pairs(raw: &str) -> Vec<ReplacePair> {
    let chunks: Vec<&str> = if raw.contains('\n') {
        raw.lines().collect()
    } else if raw.contains(';') {
        raw.split(';').collect()
    } else {
        vec![raw]
    };

    chunks
        .into_iter()
        .filter_map(|line| {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                return None;
            }
            let (find, repl) = trimmed.split_once("=>")?;
            Some(ReplacePair {
                find: find.trim().to_string(),
                replace_with: repl.trim().to_string(),
            })
        })
        .collect()
}
