//! Compilation of user-facing `MethodNode`s into pre-compiled pipeline IR (`CompiledNode`,
//! `CompiledMethod`, `CompiledCondition`, `CompiledReplaceMatcher`).

use super::types::{
    CaseMode, CleanOptions, ConditionTarget, MethodCondition, RenameMethod, RenumberMode,
    ReplaceOccurrence, ReplacePair, TimestampMode, TimestampTarget, TrimMode,
};
use crate::core::error::CoreError;
use crate::core::model::ApplyTo;
use crate::core::regex_tools::{
    compile_bounded_regex, format_regex_error_zh, wildcard_to_regex_pattern,
};
use crate::core::scanner::ScanOptions;
use crate::core::tags::{TagRequirements, TagTemplate};
use crate::core::util::to_lowercase_fast;
use regex::Regex;

pub(super) enum CompiledReplaceMatcher {
    LiteralSensitive(String),
    Regex(Regex),
}

pub(super) struct CompiledPair {
    pub(super) matcher: CompiledReplaceMatcher,
    pub(super) replace_with: String,
    pub(super) replace_template: Option<TagTemplate>,
}

pub(super) enum CompiledCondition {
    Always,
    NameContains {
        needle: String,
        case_sensitive: bool,
        negate: bool,
    },
    NameRegex(Regex),
    ExtEquals(Vec<String>),
    FilesOnly,
    DirsOnly,
}

pub(super) struct CompiledNode {
    pub(super) condition: CompiledCondition,
    pub(super) method: CompiledMethod,
}

pub(super) struct CompiledReplaceSpec {
    pub(super) matcher: Option<CompiledReplaceMatcher>,
    pub(super) replace_with: String,
    pub(super) replace_template: Option<TagTemplate>,
    pub(super) is_regex: bool,
    pub(super) occurrence: ReplaceOccurrence,
    pub(super) apply_to: ApplyTo,
}

pub(super) struct CompiledRemoveSpec {
    pub(super) start: usize,
    pub(super) count: usize,
    pub(super) backwards: bool,
    pub(super) apply_to: ApplyTo,
}

pub(super) struct CompiledAddSpec {
    pub(super) template: TagTemplate,
    pub(super) position: usize,
    pub(super) backwards: bool,
    pub(super) apply_to: ApplyTo,
}

pub(super) struct CompiledRenumberSpec {
    pub(super) number_index: i32,
    pub(super) mode: RenumberMode,
    pub(super) zero_pad: usize,
    pub(super) apply_to: ApplyTo,
}

pub(super) struct CompiledMoveSpec {
    pub(super) start: usize,
    pub(super) count: usize,
    pub(super) dest: usize,
    pub(super) backwards_src: bool,
    pub(super) backwards_dest: bool,
    pub(super) apply_to: ApplyTo,
}

pub(super) struct CompiledListReplaceSpec {
    pub(super) pairs: Vec<CompiledPair>,
    pub(super) has_any_tag: bool,
    pub(super) is_regex: bool,
    pub(super) apply_to: ApplyTo,
}

pub(super) enum CompiledMethod {
    NewName {
        template: TagTemplate,
        apply_to: ApplyTo,
    },
    Replace(CompiledReplaceSpec),
    Remove(CompiledRemoveSpec),
    RemovePattern {
        matcher: Option<CompiledReplaceMatcher>,
        apply_to: ApplyTo,
    },
    Add(CompiledAddSpec),
    NewCase {
        mode: CaseMode,
        apply_to: ApplyTo,
    },
    Trim {
        mode: TrimMode,
        chars: Box<str>,
        apply_to: ApplyTo,
    },
    Renumber(CompiledRenumberSpec),
    Move(CompiledMoveSpec),
    ListReplace(CompiledListReplaceSpec),
    NameList {
        lines: Vec<String>,
        apply_to: ApplyTo,
    },
    Clean {
        options: CleanOptions,
        apply_to: ApplyTo,
    },
    Timestamp {
        target: TimestampTarget,
        mode: TimestampMode,
    },
}

pub(super) fn compile_condition(
    cond: &MethodCondition,
    idx: usize,
) -> Result<CompiledCondition, CoreError> {
    match cond.target {
        ConditionTarget::Always => Ok(CompiledCondition::Always),
        ConditionTarget::NameContains | ConditionTarget::NameNotContains => {
            if cond.value.is_empty() {
                return Ok(CompiledCondition::Always);
            }
            let needle = if cond.case_sensitive {
                cond.value.clone()
            } else {
                to_lowercase_fast(&cond.value)
            };
            Ok(CompiledCondition::NameContains {
                needle,
                case_sensitive: cond.case_sensitive,
                negate: cond.target == ConditionTarget::NameNotContains,
            })
        }
        ConditionTarget::NameRegex => {
            if cond.value.is_empty() {
                return Ok(CompiledCondition::Always);
            }
            let re = compile_bounded_regex(&cond.value, cond.case_sensitive).map_err(|e| {
                CoreError::InvalidRegex {
                    method_index: idx,
                    message: format!("條件正則錯誤：{}", format_regex_error_zh(&e)),
                }
            })?;
            Ok(CompiledCondition::NameRegex(re))
        }
        ConditionTarget::ExtEquals => {
            let exts = ScanOptions::parse_extensions(&cond.value);
            if exts.is_empty() {
                Ok(CompiledCondition::Always)
            } else {
                Ok(CompiledCondition::ExtEquals(exts))
            }
        }
        ConditionTarget::FilesOnly => Ok(CompiledCondition::FilesOnly),
        ConditionTarget::DirsOnly => Ok(CompiledCondition::DirsOnly),
    }
}

struct MethodCompiler<'a> {
    idx: usize,
    reqs: &'a mut TagRequirements,
}

impl MethodCompiler<'_> {
    fn new_name(&mut self, pattern: &str, apply_to: ApplyTo) -> CompiledMethod {
        let template = TagTemplate::parse(pattern);
        self.reqs.merge(template.requirements());
        CompiledMethod::NewName { template, apply_to }
    }

    fn add(
        &mut self,
        text: &str,
        position: usize,
        backwards: bool,
        apply_to: ApplyTo,
    ) -> CompiledMethod {
        let template = TagTemplate::parse(text);
        self.reqs.merge(template.requirements());
        CompiledMethod::Add(CompiledAddSpec {
            template,
            position,
            backwards,
            apply_to,
        })
    }

    fn timestamp(&mut self, target: TimestampTarget, mode: &TimestampMode) -> CompiledMethod {
        if matches!(mode, TimestampMode::FromExif) {
            self.reqs.needs_exif = true;
        }
        CompiledMethod::Timestamp {
            target,
            mode: mode.clone(),
        }
    }

    fn replace(
        &mut self,
        texts: (&str, &str),
        flags: (bool, bool, bool),
        occurrence: ReplaceOccurrence,
        apply_to: ApplyTo,
    ) -> Result<CompiledMethod, CoreError> {
        let (find, replace_with) = texts;
        let (is_regex, is_wildcard, case_sensitive) = flags;
        Ok(CompiledMethod::Replace(CompiledReplaceSpec {
            matcher: build_matcher(find, is_regex, is_wildcard, case_sensitive, self.idx)?,
            replace_with: replace_with.to_string(),
            replace_template: compile_optional_template(replace_with, self.reqs),
            is_regex,
            occurrence,
            apply_to,
        }))
    }

    fn remove_pattern(
        &self,
        pattern: &str,
        flags: (bool, bool, bool),
        apply_to: ApplyTo,
    ) -> Result<CompiledMethod, CoreError> {
        let (is_regex, is_wildcard, case_sensitive) = flags;
        Ok(CompiledMethod::RemovePattern {
            matcher: build_matcher(pattern, is_regex, is_wildcard, case_sensitive, self.idx)?,
            apply_to,
        })
    }

    fn list_replace(
        &mut self,
        pairs: &[ReplacePair],
        case_sensitive: bool,
        is_regex: bool,
        apply_to: ApplyTo,
    ) -> Result<CompiledMethod, CoreError> {
        let mut compiled_pairs = Vec::with_capacity(pairs.len());
        let mut has_any_tag = false;
        for pair in pairs {
            if let Some(matcher) =
                build_matcher(&pair.find, is_regex, false, case_sensitive, self.idx)?
            {
                let replace_template = compile_optional_template(&pair.replace_with, self.reqs);
                has_any_tag |= replace_template.is_some();
                compiled_pairs.push(CompiledPair {
                    matcher,
                    replace_with: pair.replace_with.clone(),
                    replace_template,
                });
            }
        }
        Ok(CompiledMethod::ListReplace(CompiledListReplaceSpec {
            pairs: compiled_pairs,
            has_any_tag,
            is_regex,
            apply_to,
        }))
    }
    fn remove(start: usize, count: usize, backwards: bool, apply_to: ApplyTo) -> CompiledMethod {
        CompiledMethod::Remove(CompiledRemoveSpec {
            start,
            count,
            backwards,
            apply_to,
        })
    }

    fn trim(mode: TrimMode, chars: &str, apply_to: ApplyTo) -> CompiledMethod {
        CompiledMethod::Trim {
            mode,
            chars: chars.into(),
            apply_to,
        }
    }

    fn renumber(
        number_index: i32,
        mode: RenumberMode,
        zero_pad: usize,
        apply_to: ApplyTo,
    ) -> CompiledMethod {
        CompiledMethod::Renumber(CompiledRenumberSpec {
            number_index,
            mode,
            zero_pad,
            apply_to,
        })
    }

    fn move_slice(
        indices: (usize, usize, usize),
        backwards: (bool, bool),
        apply_to: ApplyTo,
    ) -> CompiledMethod {
        let (start, count, dest) = indices;
        let (backwards_src, backwards_dest) = backwards;
        CompiledMethod::Move(CompiledMoveSpec {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        })
    }

    fn new_case(mode: CaseMode, apply_to: ApplyTo) -> CompiledMethod {
        CompiledMethod::NewCase { mode, apply_to }
    }

    fn clean(options: CleanOptions, apply_to: ApplyTo) -> CompiledMethod {
        CompiledMethod::Clean { options, apply_to }
    }

    fn name_list(lines: &[String], apply_to: ApplyTo) -> CompiledMethod {
        CompiledMethod::NameList {
            lines: lines.to_vec(),
            apply_to,
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "13-arm exhaustive dispatch over public RenameMethod struct variants without wildcard fallback"
)]
pub(super) fn compile_method(
    method: &RenameMethod,
    idx: usize,
    reqs: &mut TagRequirements,
) -> Result<CompiledMethod, CoreError> {
    use RenameMethod as M;
    let mut mc = MethodCompiler { idx, reqs };
    match method {
        M::NewName { pattern, apply_to } => Ok(mc.new_name(pattern, *apply_to)),
        M::Timestamp { target, mode } => Ok(mc.timestamp(*target, mode)),
        M::NewCase { mode, apply_to } => Ok(MethodCompiler::new_case(*mode, *apply_to)),
        M::Clean { options, apply_to } => Ok(MethodCompiler::clean(*options, *apply_to)),
        M::NameList { lines, apply_to } => Ok(MethodCompiler::name_list(lines, *apply_to)),
        M::Trim {
            mode,
            chars,
            apply_to,
        } => Ok(MethodCompiler::trim(*mode, chars, *apply_to)),
        M::Add {
            text,
            position,
            backwards,
            apply_to,
        } => Ok(mc.add(text, *position, *backwards, *apply_to)),
        M::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => Ok(MethodCompiler::remove(
            *start, *count, *backwards, *apply_to,
        )),
        M::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => Ok(MethodCompiler::renumber(
            *number_index,
            *mode,
            *zero_pad,
            *apply_to,
        )),
        M::ListReplace {
            pairs,
            case_sensitive,
            is_regex,
            apply_to,
        } => mc.list_replace(pairs, *case_sensitive, *is_regex, *apply_to),
        M::RemovePattern {
            pattern,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => mc.remove_pattern(
            pattern,
            (*is_regex, *is_wildcard, *case_sensitive),
            *apply_to,
        ),
        M::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => Ok(MethodCompiler::move_slice(
            (*start, *count, *dest),
            (*backwards_src, *backwards_dest),
            *apply_to,
        )),
        M::Replace {
            find,
            replace_with,
            is_regex,
            is_wildcard,
            case_sensitive,
            occurrence,
            apply_to,
        } => mc.replace(
            (find, replace_with),
            (*is_regex, *is_wildcard, *case_sensitive),
            *occurrence,
            *apply_to,
        ),
    }
}

fn compile_optional_template(raw: &str, requirements: &mut TagRequirements) -> Option<TagTemplate> {
    if !raw.contains('<') {
        return None;
    }
    let tpl = TagTemplate::parse(raw);
    if !tpl.has_tags() {
        return None;
    }
    requirements.merge(tpl.requirements());
    Some(tpl)
}

fn build_matcher(
    pattern: &str,
    is_regex: bool,
    is_wildcard: bool,
    case_sensitive: bool,
    method_index: usize,
) -> Result<Option<CompiledReplaceMatcher>, CoreError> {
    if pattern.is_empty() {
        return Ok(None);
    }
    if !is_regex && !is_wildcard && case_sensitive {
        return Ok(Some(CompiledReplaceMatcher::LiteralSensitive(
            pattern.to_string(),
        )));
    }
    let expr = if is_regex {
        pattern.to_string()
    } else if is_wildcard {
        wildcard_to_regex_pattern(pattern)
    } else {
        regex::escape(pattern)
    };
    let re = compile_bounded_regex(&expr, case_sensitive).map_err(|e| CoreError::InvalidRegex {
        method_index,
        message: format_regex_error_zh(&e),
    })?;
    Ok(Some(CompiledReplaceMatcher::Regex(re)))
}
