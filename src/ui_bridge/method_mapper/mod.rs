//! Bidirectional mapping between `core::pipeline::MethodNode` and Slint `MethodCardData`.

mod apply_edits;
mod codecs;
mod to_card;

pub use crate::ui_bridge::catalogs::{
    build_quick_starter, build_regex_recipes, build_tag_catalog_for_category,
};
pub use apply_edits::{
    append_tag_to_field, apply_flag_edit, apply_int_edit, apply_regex_recipe_to_node,
    apply_text_edit,
};
pub use to_card::to_card_data;

use barenamer::core::model::ApplyTo;
use barenamer::core::pipeline::{
    CaseMode, CleanOptions, MethodNode, RenameMethod, RenumberMode, ReplaceOccurrence,
    TimestampMode, TimestampTarget, TrimMode,
};

/// Creates a sensible default `MethodNode` for one of the renaming method kinds (`0..=12`).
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
        5..=12 => default_secondary_method(kind),
        _ => RenameMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    };
    MethodNode::new(id, method)
}

fn default_secondary_method(kind: i32) -> RenameMethod {
    match kind {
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
        11 => RenameMethod::Clean {
            options: CleanOptions::default(),
            apply_to: ApplyTo::Name,
        },
        12 => RenameMethod::Timestamp {
            target: TimestampTarget::Modified,
            mode: TimestampMode::FromExif,
        },
        _ => RenameMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    }
}
