//! Stackable Advanced Renamer compatible renaming pipeline with pre-compiled regex/templates,
//! per-method conditions, dynamic output folder tags, timestamp rules, and reusable scratch buffers
//! for sub-50ms recalculation on 50,000 files.

mod eval;
mod history;
mod pro_transforms;
mod transforms;
mod types;

pub use history::PipelineHistory;
pub use pro_transforms::parse_offset_secs;
pub use types::{
    CaseMode, CleanOptions, ConditionTarget, MethodCondition, MethodNode, RenameMethod,
    RenumberMode, ReplaceOccurrence, ReplacePair, TimestampMode, TimestampTarget, TrimMode,
};

use crate::core::csv_io::CsvTable;
use crate::core::error::CoreError;
use crate::core::metadata::MetadataCache;
use crate::core::model::{ApplyTo, DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus};
use crate::core::regex_tools::{format_regex_error_zh, wildcard_to_regex_pattern};
use crate::core::tags::{TagRequirements, TagTemplate};
use eval::{
    EvalBuffers, EvalEnv, SequenceTracker, apply_compiled_method, compose_full_name,
    condition_matches, load_lazy_metadata, load_timestamps,
};
use regex::{Regex, RegexBuilder};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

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

pub(super) enum CompiledMethod {
    NewName {
        template: TagTemplate,
        apply_to: ApplyTo,
    },
    Replace {
        matcher: Option<CompiledReplaceMatcher>,
        replace_with: String,
        replace_template: Option<TagTemplate>,
        is_regex: bool,
        occurrence: ReplaceOccurrence,
        apply_to: ApplyTo,
    },
    Remove {
        start: usize,
        count: usize,
        backwards: bool,
        apply_to: ApplyTo,
    },
    RemovePattern {
        matcher: Option<CompiledReplaceMatcher>,
        apply_to: ApplyTo,
    },
    Add {
        template: TagTemplate,
        position: usize,
        backwards: bool,
        apply_to: ApplyTo,
    },
    NewCase {
        mode: CaseMode,
        apply_to: ApplyTo,
    },
    Trim {
        mode: TrimMode,
        chars: Box<str>,
        apply_to: ApplyTo,
    },
    Renumber {
        number_index: i32,
        mode: RenumberMode,
        zero_pad: usize,
        apply_to: ApplyTo,
    },
    Move {
        start: usize,
        count: usize,
        dest: usize,
        backwards_src: bool,
        backwards_dest: bool,
        apply_to: ApplyTo,
    },
    ListReplace {
        pairs: Vec<CompiledPair>,
        has_any_tag: bool,
        is_regex: bool,
        apply_to: ApplyTo,
    },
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

/// Extended options for `CompiledPipeline::evaluate_batch_extended`.
#[derive(Default)]
pub struct EvalOptions<'a> {
    pub cancel_gen: Option<(&'a AtomicU64, u64)>,
    pub pair_renaming: bool,
    pub manual_overrides: Option<&'a HashMap<u32, String>>,
    pub dynamic_target_dir: Option<&'a str>,
    pub csv_table: Option<&'a CsvTable>,
}

/// Pre-compiled method pipeline ready for fast batch evaluation.
pub struct CompiledPipeline {
    nodes: Vec<CompiledNode>,
    requirements: TagRequirements,
    rand_seed: u64,
}

impl CompiledPipeline {
    /// Compiles all enabled methods once (regexes, conditions & tag templates cached).
    ///
    /// # Errors
    /// Returns `CoreError::InvalidRegex` if any enabled regex method or condition has invalid syntax.
    pub fn compile(nodes: &[MethodNode]) -> Result<Self, CoreError> {
        let mut compiled = Vec::with_capacity(nodes.len());
        let mut requirements = TagRequirements::default();

        for (idx, node) in nodes.iter().enumerate() {
            if !node.enabled {
                continue;
            }
            let condition = compile_condition(&node.condition, idx)?;
            let method = compile_method(&node.method, idx, &mut requirements)?;
            compiled.push(CompiledNode { condition, method });
        }

        Ok(Self {
            nodes: compiled,
            requirements,
            rand_seed: make_batch_rand_seed(),
        })
    }

    #[inline]
    #[must_use]
    pub fn requirements(&self) -> TagRequirements {
        self.requirements
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Evaluates the compiled pipeline across `entries`, returning `None` if cancelled via `cancel_gen`.
    pub fn evaluate_batch(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
    ) -> Option<Vec<PreviewResult>> {
        self.evaluate_batch_extended(
            entries,
            dirs,
            meta_cache,
            &EvalOptions {
                cancel_gen,
                ..EvalOptions::default()
            },
        )
    }

    /// Evaluates the compiled pipeline with optional companion-file pair renaming (`pair_renaming`).
    pub fn evaluate_batch_with_options(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
        pair_renaming: bool,
    ) -> Option<Vec<PreviewResult>> {
        self.evaluate_batch_extended(
            entries,
            dirs,
            meta_cache,
            &EvalOptions {
                cancel_gen,
                pair_renaming,
                ..EvalOptions::default()
            },
        )
    }

    /// Evaluates the compiled pipeline with optional pair renaming and per-entry manual overrides.
    pub fn evaluate_batch_full(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
        pair_renaming: bool,
        manual_overrides: Option<&HashMap<u32, String>>,
    ) -> Option<Vec<PreviewResult>> {
        self.evaluate_batch_extended(
            entries,
            dirs,
            meta_cache,
            &EvalOptions {
                cancel_gen,
                pair_renaming,
                manual_overrides,
                ..EvalOptions::default()
            },
        )
    }

    /// Evaluates the compiled pipeline with all extended options (dynamic output folder tags & CSV data).
    pub fn evaluate_batch_extended(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        opts: &EvalOptions<'_>,
    ) -> Option<Vec<PreviewResult>> {
        let dynamic_dir_tpl = opts
            .dynamic_target_dir
            .filter(|s| s.contains('<'))
            .map(TagTemplate::parse)
            .filter(TagTemplate::has_tags);

        let mut req = self.requirements;
        if let Some(tpl) = &dynamic_dir_tpl {
            req.merge(tpl.requirements());
        }

        let has_overrides = opts.manual_overrides.is_some_and(|m| !m.is_empty());
        if self.nodes.is_empty() && !has_overrides && dynamic_dir_tpl.is_none() {
            return Some(vec![PreviewResult::default(); entries.len()]);
        }

        let now_dt = req.needs_now.then(chrono::Local::now);
        let mut results = Vec::with_capacity(entries.len());
        let mut bufs = EvalBuffers::new();
        let mut seq_tracker = SequenceTracker::new(opts.pair_renaming, entries.len());

        for (i, entry) in entries.iter().enumerate() {
            if is_cancelled(i, opts.cancel_gen) {
                return None;
            }
            if !entry.is_enabled() {
                results.push(PreviewResult::default());
                continue;
            }
            let (global_seq_index, dir_seq_index) = seq_tracker.next_for(entry);
            let meta = load_lazy_metadata(req, entry, dirs, meta_cache);
            let (modified_dt, created_dt) = load_timestamps(req, entry);
            bufs.reset_for(entry);

            let eval_env = EvalEnv {
                entry,
                dirs,
                global_seq_index,
                dir_seq_index,
                meta,
                modified_dt,
                created_dt,
                now_dt,
                csv_table: opts.csv_table,
                rand_seed: self.rand_seed,
            };

            let result = self.evaluate_single_entry(
                &eval_env,
                &mut bufs,
                opts.manual_overrides,
                dynamic_dir_tpl.as_ref(),
            );
            results.push(result);
        }

        Some(results)
    }

    fn evaluate_single_entry(
        &self,
        env: &EvalEnv<'_>,
        bufs: &mut EvalBuffers,
        manual_overrides: Option<&HashMap<u32, String>>,
        dynamic_dir_tpl: Option<&TagTemplate>,
    ) -> PreviewResult {
        let mut preview =
            if let Some(custom_name) = manual_overrides.and_then(|m| m.get(&env.entry.id)) {
                preview_from_candidate(custom_name, &env.entry.name)
            } else {
                for node in &self.nodes {
                    if condition_matches(&node.condition, env.entry) {
                        apply_compiled_method(&node.method, env, bufs);
                    }
                }
                compose_full_name(&bufs.stem, &bufs.ext, env.entry.is_dir(), &mut bufs.full);
                preview_from_candidate(&bufs.full, &env.entry.name)
            };

        attach_extended_preview(&mut preview, env, bufs, dynamic_dir_tpl);
        preview
    }
}

fn attach_extended_preview(
    preview: &mut PreviewResult,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
    dynamic_dir_tpl: Option<&TagTemplate>,
) {
    let mut has_extra_change = false;
    if let Some(tpl) = dynamic_dir_tpl {
        bufs.scratch.clear();
        let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
        tpl.render_target_dir_into(&ctx, &mut bufs.scratch);
        if !bufs.scratch.is_empty() {
            preview.extra_mut().target_dir = Some(bufs.scratch.as_str().into());
            has_extra_change = true;
        }
    }

    if let Some(m) = bufs.new_modified_secs
        && m != env.entry.modified_secs
    {
        preview.extra_mut().new_modified_secs = Some(m);
        has_extra_change = true;
    }
    if let Some(c) = bufs.new_created_secs
        && c != env.entry.created_secs
    {
        preview.extra_mut().new_created_secs = Some(c);
        has_extra_change = true;
    }

    if has_extra_change && preview.status == RowStatus::Unchanged {
        preview.status = RowStatus::Ready;
    }
}

fn make_batch_rand_seed() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x5A17_9E37_79B9_7F4A, |d| {
            u64::try_from(d.as_nanos() & u128::from(u64::MAX)).unwrap_or(0x5A17)
        });
    nanos ^ 0xA076_1D64_78BD_642F
}

#[inline]
fn is_cancelled(index: usize, cancel_gen: Option<(&AtomicU64, u64)>) -> bool {
    index.trailing_zeros() >= 10
        && cancel_gen.is_some_and(|(atom, expected)| atom.load(Ordering::Relaxed) != expected)
}

#[inline]
fn preview_from_candidate(candidate: &str, original: &str) -> PreviewResult {
    if candidate == original {
        PreviewResult::default()
    } else {
        PreviewResult {
            new_name: Some(candidate.into()),
            status: RowStatus::Ready,
            error: ErrorCode::None,
            extra: None,
        }
    }
}

fn compile_condition(cond: &MethodCondition, idx: usize) -> Result<CompiledCondition, CoreError> {
    match cond.target {
        ConditionTarget::Always => Ok(CompiledCondition::Always),
        ConditionTarget::NameContains | ConditionTarget::NameNotContains => {
            if cond.value.is_empty() {
                return Ok(CompiledCondition::Always);
            }
            let needle = if cond.case_sensitive {
                cond.value.clone()
            } else {
                cond.value.to_lowercase()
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
            let re = RegexBuilder::new(&cond.value)
                .case_insensitive(!cond.case_sensitive)
                .build()
                .map_err(|e| CoreError::InvalidRegex {
                    method_index: idx,
                    message: format!("條件正則錯誤：{}", format_regex_error_zh(&e)),
                })?;
            Ok(CompiledCondition::NameRegex(re))
        }
        ConditionTarget::ExtEquals => {
            let exts: Vec<String> = cond
                .value
                .split([',', ';', ' '])
                .map(|s| s.trim().trim_start_matches('.').to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect();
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

fn compile_method(
    method: &RenameMethod,
    idx: usize,
    requirements: &mut TagRequirements,
) -> Result<CompiledMethod, CoreError> {
    match method {
        RenameMethod::NewName { pattern, apply_to } => {
            let template = TagTemplate::parse(pattern);
            requirements.merge(template.requirements());
            Ok(CompiledMethod::NewName {
                template,
                apply_to: *apply_to,
            })
        }
        RenameMethod::Add {
            text,
            position,
            backwards,
            apply_to,
        } => {
            let template = TagTemplate::parse(text);
            requirements.merge(template.requirements());
            Ok(CompiledMethod::Add {
                template,
                position: *position,
                backwards: *backwards,
                apply_to: *apply_to,
            })
        }
        RenameMethod::Timestamp { target, mode } => {
            if matches!(mode, TimestampMode::FromExif) {
                requirements.needs_exif = true;
            }
            Ok(CompiledMethod::Timestamp {
                target: *target,
                mode: mode.clone(),
            })
        }
        RenameMethod::Replace { .. }
        | RenameMethod::RemovePattern { .. }
        | RenameMethod::ListReplace { .. } => compile_pattern_method(method, idx, requirements),
        other => Ok(compile_stateless_method(other)),
    }
}

fn compile_pattern_method(
    method: &RenameMethod,
    idx: usize,
    requirements: &mut TagRequirements,
) -> Result<CompiledMethod, CoreError> {
    match method {
        RenameMethod::Replace {
            find,
            replace_with,
            is_regex,
            is_wildcard,
            case_sensitive,
            occurrence,
            apply_to,
        } => Ok(CompiledMethod::Replace {
            matcher: build_matcher(find, *is_regex, *is_wildcard, *case_sensitive, idx)?,
            replace_with: replace_with.clone(),
            replace_template: compile_optional_template(replace_with, requirements),
            is_regex: *is_regex,
            occurrence: *occurrence,
            apply_to: *apply_to,
        }),
        RenameMethod::RemovePattern {
            pattern,
            is_regex,
            is_wildcard,
            case_sensitive,
            apply_to,
        } => Ok(CompiledMethod::RemovePattern {
            matcher: build_matcher(pattern, *is_regex, *is_wildcard, *case_sensitive, idx)?,
            apply_to: *apply_to,
        }),
        RenameMethod::ListReplace {
            pairs,
            case_sensitive,
            is_regex,
            apply_to,
        } => compile_list_replace(
            pairs,
            *case_sensitive,
            *is_regex,
            *apply_to,
            idx,
            requirements,
        ),
        other => Ok(compile_stateless_method(other)),
    }
}

fn compile_stateless_method(method: &RenameMethod) -> CompiledMethod {
    match method {
        RenameMethod::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => CompiledMethod::Remove {
            start: *start,
            count: *count,
            backwards: *backwards,
            apply_to: *apply_to,
        },
        RenameMethod::NewCase { mode, apply_to } => CompiledMethod::NewCase {
            mode: *mode,
            apply_to: *apply_to,
        },
        RenameMethod::Trim {
            mode,
            chars,
            apply_to,
        } => CompiledMethod::Trim {
            mode: *mode,
            chars: chars.as_str().into(),
            apply_to: *apply_to,
        },
        RenameMethod::Clean { options, apply_to } => CompiledMethod::Clean {
            options: *options,
            apply_to: *apply_to,
        },
        other => compile_structural_method(other),
    }
}

fn compile_structural_method(method: &RenameMethod) -> CompiledMethod {
    match method {
        RenameMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => CompiledMethod::Renumber {
            number_index: *number_index,
            mode: *mode,
            zero_pad: *zero_pad,
            apply_to: *apply_to,
        },
        RenameMethod::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => CompiledMethod::Move {
            start: *start,
            count: *count,
            dest: *dest,
            backwards_src: *backwards_src,
            backwards_dest: *backwards_dest,
            apply_to: *apply_to,
        },
        RenameMethod::NameList { lines, apply_to } => CompiledMethod::NameList {
            lines: lines.clone(),
            apply_to: *apply_to,
        },
        _ => CompiledMethod::NameList {
            lines: Vec::new(),
            apply_to: ApplyTo::Name,
        },
    }
}

fn compile_list_replace(
    pairs: &[ReplacePair],
    case_sensitive: bool,
    is_regex: bool,
    apply_to: ApplyTo,
    idx: usize,
    requirements: &mut TagRequirements,
) -> Result<CompiledMethod, CoreError> {
    let mut compiled_pairs = Vec::with_capacity(pairs.len());
    let mut has_any_tag = false;
    for pair in pairs {
        if let Some(matcher) = build_matcher(&pair.find, is_regex, false, case_sensitive, idx)? {
            let replace_template = compile_optional_template(&pair.replace_with, requirements);
            has_any_tag |= replace_template.is_some();
            compiled_pairs.push(CompiledPair {
                matcher,
                replace_with: pair.replace_with.clone(),
                replace_template,
            });
        }
    }
    Ok(CompiledMethod::ListReplace {
        pairs: compiled_pairs,
        has_any_tag,
        is_regex,
        apply_to,
    })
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
    let re = RegexBuilder::new(&expr)
        .case_insensitive(!case_sensitive)
        .build()
        .map_err(|e| CoreError::InvalidRegex {
            method_index,
            message: format_regex_error_zh(&e),
        })?;
    Ok(Some(CompiledReplaceMatcher::Regex(re)))
}
