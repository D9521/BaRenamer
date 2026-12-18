//! 10-method Advanced Renamer compatible renaming pipeline with pre-compiled regex/templates
//! and reusable scratch buffers for sub-50ms recalculation on 50,000 files.

use crate::core::error::CoreError;
use crate::core::metadata::MetadataCache;
use crate::core::model::{
    ApplyTo, DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus, split_stem_ext,
};
use crate::core::regex_tools::{
    apply_regex_replace, format_regex_error_zh, wildcard_to_regex_pattern,
};
use crate::core::tags::{TagContext, TagRequirements, TagTemplate, unix_secs_to_local};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Replacement occurrence target for `Replace`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum ReplaceOccurrence {
    #[default]
    All,
    First,
    Last,
}

/// Case transformation mode for `NewCase`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaseMode {
    #[default]
    Lower,
    Upper,
    Title,
    Sentence,
    Invert,
}

/// Trim side selection for `Trim`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TrimMode {
    Start,
    End,
    #[default]
    Both,
}

/// Renumber calculation mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RenumberMode {
    Relative {
        offset: i64,
    },
    Sequential {
        start: i64,
        step: i64,
        reset_per_dir: bool,
    },
}

impl Default for RenumberMode {
    fn default() -> Self {
        Self::Sequential {
            start: 1,
            step: 1,
            reset_per_dir: false,
        }
    }
}

/// One find-and-replace pair for `ListReplace`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReplacePair {
    pub find: String,
    pub replace_with: String,
}

/// The 10 MVP renaming methods modeled on Advanced Renamer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum RenameMethod {
    NewName {
        pattern: String,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Replace {
        find: String,
        replace_with: String,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        is_wildcard: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        occurrence: ReplaceOccurrence,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Remove {
        /// 1-based character index (`1` = first character).
        start: usize,
        count: usize,
        #[serde(default)]
        backwards: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    RemovePattern {
        pattern: String,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        is_wildcard: bool,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Add {
        text: String,
        /// 0-based insertion index (`0` = start, or end when `backwards = true`).
        position: usize,
        #[serde(default)]
        backwards: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    NewCase {
        mode: CaseMode,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Trim {
        mode: TrimMode,
        /// Empty means trim Unicode whitespace; otherwise trims any character in this set.
        #[serde(default)]
        chars: String,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Renumber {
        /// 1-based number occurrence index; `-1` = last number; `0` = all numbers.
        number_index: i32,
        mode: RenumberMode,
        #[serde(default)]
        zero_pad: usize,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    Move {
        /// 1-based character start of slice to move.
        start: usize,
        count: usize,
        /// 0-based character insertion destination in the remaining string.
        dest: usize,
        #[serde(default)]
        backwards_src: bool,
        #[serde(default)]
        backwards_dest: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    ListReplace {
        pairs: Vec<ReplacePair>,
        #[serde(default)]
        case_sensitive: bool,
        #[serde(default)]
        is_regex: bool,
        #[serde(default)]
        apply_to: ApplyTo,
    },
    /// Assigns custom names line-by-line (blank lines keep original name).
    NameList {
        lines: Vec<String>,
        #[serde(default)]
        apply_to: ApplyTo,
    },
}

impl RenameMethod {
    /// Compact 1-line summary shown when a method card is collapsed.
    pub fn summary_zh_tw(&self) -> String {
        match self {
            Self::NewName { pattern, .. } => format!("模板: {pattern}"),
            Self::Replace {
                find, replace_with, ..
            } => format!("\"{find}\" → \"{replace_with}\""),
            Self::Remove {
                start,
                count,
                backwards,
                ..
            } => {
                if *backwards {
                    format!("倒數第 {start} 起刪 {count} 字")
                } else {
                    format!("第 {start} 起刪 {count} 字")
                }
            }
            Self::RemovePattern { pattern, .. } => format!("移除: \"{pattern}\""),
            Self::Add {
                text,
                position,
                backwards,
                ..
            } => {
                if *position == 0 && !*backwards {
                    format!("開頭加入 \"{text}\"")
                } else if *position == 0 && *backwards {
                    format!("結尾加入 \"{text}\"")
                } else if *backwards {
                    format!("尾端-{position} 插入 \"{text}\"")
                } else {
                    format!("位置 {position} 插入 \"{text}\"")
                }
            }
            Self::NewCase { mode, .. } => match mode {
                CaseMode::Lower => "全小寫".into(),
                CaseMode::Upper => "全大寫".into(),
                CaseMode::Title => "單詞首字大寫".into(),
                CaseMode::Sentence => "句首大寫".into(),
                CaseMode::Invert => "反轉大小寫".into(),
            },
            Self::Trim { mode, chars, .. } => {
                let side = match mode {
                    TrimMode::Start => "開頭",
                    TrimMode::End => "結尾",
                    TrimMode::Both => "兩端",
                };
                if chars.is_empty() {
                    format!("修剪{side}空白")
                } else {
                    format!("修剪{side} \"{chars}\"")
                }
            }
            Self::Renumber { mode, zero_pad, .. } => match mode {
                RenumberMode::Sequential { start, step, .. } => {
                    format!("序列 {start} ({step:+}, 補零 {zero_pad})")
                }
                RenumberMode::Relative { offset } => format!("偏移 {offset:+} (補零 {zero_pad})"),
            },
            Self::Move {
                start, count, dest, ..
            } => format!("第 {start} 取 {count} 字 → 位置 {dest}"),
            Self::ListReplace { pairs, .. } => format!("共 {} 組對照規則", pairs.len()),
            Self::NameList { lines, .. } => {
                let non_empty = lines.iter().filter(|l| !l.trim().is_empty()).count();
                format!("自訂清單：共 {non_empty} 列有效名稱")
            }
        }
    }
}

/// Wrapper for one method card in the stackable pipeline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MethodNode {
    pub id: u32,
    pub enabled: bool,
    #[serde(default)]
    pub collapsed: bool,
    pub method: RenameMethod,
}

impl MethodNode {
    pub fn new(id: u32, method: RenameMethod) -> Self {
        Self {
            id,
            enabled: true,
            collapsed: false,
            method,
        }
    }
}

enum CompiledReplaceMatcher {
    LiteralSensitive(String),
    Regex(Regex),
}

enum CompiledMethod {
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
        pairs: Vec<(CompiledReplaceMatcher, String, Option<TagTemplate>)>,
        is_regex: bool,
        apply_to: ApplyTo,
    },
    NameList {
        lines: Vec<String>,
        apply_to: ApplyTo,
    },
}

/// Pre-compiled method pipeline ready for fast batch evaluation.
pub struct CompiledPipeline {
    methods: Vec<CompiledMethod>,
    requirements: TagRequirements,
}

impl CompiledPipeline {
    /// Compiles all enabled methods once (regexes & tag templates cached).
    pub fn compile(nodes: &[MethodNode]) -> Result<Self, CoreError> {
        let mut methods = Vec::with_capacity(nodes.len());
        let mut requirements = TagRequirements::default();

        for (idx, node) in nodes.iter().enumerate() {
            if !node.enabled {
                continue;
            }
            let compiled = match &node.method {
                RenameMethod::NewName { pattern, apply_to } => {
                    let template = TagTemplate::parse(pattern);
                    requirements.merge(template.requirements());
                    CompiledMethod::NewName {
                        template,
                        apply_to: *apply_to,
                    }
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
                    let matcher =
                        build_matcher(find, *is_regex, *is_wildcard, *case_sensitive, idx)?;
                    let replace_template = if replace_with.contains('<') {
                        let tpl = TagTemplate::parse(replace_with);
                        if tpl.has_tags() {
                            requirements.merge(tpl.requirements());
                            Some(tpl)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    CompiledMethod::Replace {
                        matcher,
                        replace_with: replace_with.clone(),
                        replace_template,
                        is_regex: *is_regex,
                        occurrence: *occurrence,
                        apply_to: *apply_to,
                    }
                }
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
                RenameMethod::RemovePattern {
                    pattern,
                    is_regex,
                    is_wildcard,
                    case_sensitive,
                    apply_to,
                } => {
                    let matcher =
                        build_matcher(pattern, *is_regex, *is_wildcard, *case_sensitive, idx)?;
                    CompiledMethod::RemovePattern {
                        matcher,
                        apply_to: *apply_to,
                    }
                }
                RenameMethod::Add {
                    text,
                    position,
                    backwards,
                    apply_to,
                } => {
                    let template = TagTemplate::parse(text);
                    requirements.merge(template.requirements());
                    CompiledMethod::Add {
                        template,
                        position: *position,
                        backwards: *backwards,
                        apply_to: *apply_to,
                    }
                }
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
                RenameMethod::ListReplace {
                    pairs,
                    case_sensitive,
                    is_regex,
                    apply_to,
                } => {
                    let mut compiled_pairs = Vec::with_capacity(pairs.len());
                    for pair in pairs {
                        if let Some(m) =
                            build_matcher(&pair.find, *is_regex, false, *case_sensitive, idx)?
                        {
                            let repl_tpl = if pair.replace_with.contains('<') {
                                let tpl = TagTemplate::parse(&pair.replace_with);
                                if tpl.has_tags() {
                                    requirements.merge(tpl.requirements());
                                    Some(tpl)
                                } else {
                                    None
                                }
                            } else {
                                None
                            };
                            compiled_pairs.push((m, pair.replace_with.clone(), repl_tpl));
                        }
                    }
                    CompiledMethod::ListReplace {
                        pairs: compiled_pairs,
                        is_regex: *is_regex,
                        apply_to: *apply_to,
                    }
                }
                RenameMethod::NameList { lines, apply_to } => CompiledMethod::NameList {
                    lines: lines.clone(),
                    apply_to: *apply_to,
                },
            };
            methods.push(compiled);
        }

        Ok(Self {
            methods,
            requirements,
        })
    }

    #[inline]
    pub fn requirements(&self) -> TagRequirements {
        self.requirements
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.methods.is_empty()
    }

    /// Evaluates the compiled pipeline across `entries`, returning `None` if cancelled via `generation`.
    ///
    /// Lazily loads EXIF / audio metadata into `meta_cache` ONLY when `self.requirements()` demands it.
    pub fn evaluate_batch(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
    ) -> Option<Vec<PreviewResult>> {
        self.evaluate_batch_with_options(entries, dirs, meta_cache, cancel_gen, false)
    }

    /// Evaluates the compiled pipeline with optional companion-file pair renaming (`pair_renaming`).
    ///
    /// When `pair_renaming` is enabled, files in the same directory sharing the same lowercase stem
    /// (e.g. `DSC001.JPG` + `DSC001.RAW` + `DSC001.XMP`, or `movie.mp4` + `movie.srt`) share the
    /// exact same sequence indices so `<Inc Nr>` and `<Inc Alpha>` keep companion files paired.
    pub fn evaluate_batch_with_options(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
        pair_renaming: bool,
    ) -> Option<Vec<PreviewResult>> {
        self.evaluate_batch_full(entries, dirs, meta_cache, cancel_gen, pair_renaming, None)
    }

    /// Evaluates the compiled pipeline with optional pair renaming and per-entry manual overrides.
    ///
    /// Entries present in `manual_overrides` (keyed by `entry.id`) replace the pipeline output
    /// while still participating in downstream collision detection & filename validation.
    pub fn evaluate_batch_full(
        &self,
        entries: &[FileEntry],
        dirs: &DirPool,
        meta_cache: &mut MetadataCache,
        cancel_gen: Option<(&AtomicU64, u64)>,
        pair_renaming: bool,
        manual_overrides: Option<&HashMap<u32, String>>,
    ) -> Option<Vec<PreviewResult>> {
        let mut results = Vec::with_capacity(entries.len());
        let has_overrides = manual_overrides.is_some_and(|m| !m.is_empty());
        if self.methods.is_empty() && !has_overrides {
            results.resize_with(entries.len(), PreviewResult::default);
            return Some(results);
        }

        let mut stem_buf = String::with_capacity(128);
        let mut ext_buf = String::with_capacity(32);
        let mut full_buf = String::with_capacity(160);
        let mut scratch = String::with_capacity(160);
        let mut dir_counters: HashMap<u32, usize> = HashMap::new();
        let mut pair_seq_map: HashMap<(u32, String), (usize, usize)> = if pair_renaming {
            HashMap::with_capacity(entries.len())
        } else {
            HashMap::new()
        };
        let mut global_seq: usize = 0;

        for (i, entry) in entries.iter().enumerate() {
            if (i & 1023) == 0
                && let Some((atom, expected)) = cancel_gen
                && atom.load(Ordering::Relaxed) != expected
            {
                return None;
            }

            if !entry.is_enabled() {
                results.push(PreviewResult::default());
                continue;
            }

            let (current_global_seq, dir_seq) = if pair_renaming && !entry.is_dir() {
                let stem_key = if entry.stem().is_ascii() {
                    entry.stem().to_ascii_lowercase()
                } else {
                    entry.stem().to_lowercase()
                };
                if let Some(&cached_pair) = pair_seq_map.get(&(entry.dir_id, stem_key.clone())) {
                    cached_pair
                } else {
                    let dir_c = dir_counters.entry(entry.dir_id).or_insert(0);
                    let ds = *dir_c;
                    *dir_c += 1;
                    let gs = global_seq;
                    global_seq += 1;
                    pair_seq_map.insert((entry.dir_id, stem_key), (gs, ds));
                    (gs, ds)
                }
            } else {
                let counter = dir_counters.entry(entry.dir_id).or_insert(0);
                let ds = *counter;
                *counter += 1;
                let gs = global_seq;
                global_seq += 1;
                (gs, ds)
            };

            if let Some(custom_name) = manual_overrides.and_then(|m| m.get(&entry.id)) {
                if custom_name.as_str() == &*entry.name {
                    results.push(PreviewResult::default());
                } else {
                    results.push(PreviewResult {
                        new_name: Some(custom_name.as_str().into()),
                        status: RowStatus::Ready,
                        error: ErrorCode::None,
                    });
                }
                continue;
            }

            // On-demand lazy metadata loading — strictly skipped unless active tags require it.
            if self.requirements.needs_exif || self.requirements.needs_audio {
                let full_path = entry.full_path(dirs);
                if self.requirements.needs_exif {
                    meta_cache.ensure_exif(entry.id, &full_path);
                }
                if self.requirements.needs_audio {
                    meta_cache.ensure_audio(entry.id, &full_path);
                }
            }
            let meta = if self.requirements.needs_exif || self.requirements.needs_audio {
                meta_cache.get_cached(entry.id)
            } else {
                None
            };

            let (modified_dt, created_dt) = if self.requirements.needs_time {
                (
                    unix_secs_to_local(entry.modified_secs),
                    unix_secs_to_local(entry.created_secs),
                )
            } else {
                (None, None)
            };

            stem_buf.clear();
            stem_buf.push_str(entry.stem());
            ext_buf.clear();
            ext_buf.push_str(entry.ext());

            let eval_env = EvalEnv {
                entry,
                dirs,
                global_seq_index: current_global_seq,
                dir_seq_index: dir_seq,
                meta,
                modified_dt,
                created_dt,
            };

            for method in &self.methods {
                apply_compiled_method(
                    method,
                    &eval_env,
                    &mut stem_buf,
                    &mut ext_buf,
                    &mut full_buf,
                    &mut scratch,
                );
            }

            compose_full_name(&stem_buf, &ext_buf, entry.is_dir(), &mut full_buf);

            if full_buf.as_str() == &*entry.name {
                results.push(PreviewResult::default());
            } else {
                results.push(PreviewResult {
                    new_name: Some(full_buf.as_str().into()),
                    status: RowStatus::Ready,
                    error: ErrorCode::None,
                });
            }
        }

        Some(results)
    }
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

fn compose_full_name(stem: &str, ext: &str, is_dir: bool, out: &mut String) {
    out.clear();
    out.push_str(stem);
    let clean_ext = ext.trim_start_matches('.');
    if !is_dir && !clean_ext.is_empty() {
        out.push('.');
        out.push_str(clean_ext);
    }
}

fn apply_to_scope<F>(
    apply_to: ApplyTo,
    is_dir: bool,
    stem: &mut String,
    ext: &mut String,
    full_buf: &mut String,
    scratch: &mut String,
    mut transform: F,
) where
    F: FnMut(&str, &mut String),
{
    match apply_to {
        ApplyTo::Name => {
            scratch.clear();
            transform(stem, scratch);
            std::mem::swap(stem, scratch);
        }
        ApplyTo::Extension => {
            if !is_dir {
                scratch.clear();
                transform(ext, scratch);
                std::mem::swap(ext, scratch);
            }
        }
        ApplyTo::NameAndExtension => {
            compose_full_name(stem, ext, is_dir, full_buf);
            scratch.clear();
            transform(full_buf, scratch);
            let (new_stem, new_ext) = split_stem_ext(scratch, is_dir);
            stem.clear();
            stem.push_str(new_stem);
            ext.clear();
            ext.push_str(new_ext);
        }
    }
}

struct EvalEnv<'a> {
    entry: &'a FileEntry,
    dirs: &'a DirPool,
    global_seq_index: usize,
    dir_seq_index: usize,
    meta: Option<&'a crate::core::metadata::LazyMeta>,
    modified_dt: Option<chrono::DateTime<chrono::Local>>,
    created_dt: Option<chrono::DateTime<chrono::Local>>,
}

impl<'a> EvalEnv<'a> {
    #[inline]
    fn tag_ctx<'b>(&'b self, current_stem: &'b str, current_ext: &'b str) -> TagContext<'b> {
        TagContext {
            entry: self.entry,
            dirs: self.dirs,
            current_stem,
            current_ext,
            global_seq_index: self.global_seq_index,
            dir_seq_index: self.dir_seq_index,
            meta: self.meta,
            modified_dt: self.modified_dt,
            created_dt: self.created_dt,
        }
    }
}

fn apply_compiled_method(
    method: &CompiledMethod,
    env: &EvalEnv<'_>,
    stem: &mut String,
    ext: &mut String,
    full_buf: &mut String,
    scratch: &mut String,
) {
    let is_dir = env.entry.is_dir();
    match method {
        CompiledMethod::NewName { template, apply_to } => {
            scratch.clear();
            {
                let ctx = env.tag_ctx(stem, ext);
                template.render_into(&ctx, scratch);
            }
            match apply_to {
                ApplyTo::Name => {
                    stem.clear();
                    stem.push_str(scratch);
                }
                ApplyTo::Extension => {
                    if !is_dir {
                        ext.clear();
                        ext.push_str(scratch.trim_start_matches('.'));
                    }
                }
                ApplyTo::NameAndExtension => {
                    let (new_stem, new_ext) = split_stem_ext(scratch, is_dir);
                    stem.clear();
                    stem.push_str(new_stem);
                    ext.clear();
                    ext.push_str(new_ext);
                }
            }
        }
        CompiledMethod::Replace {
            matcher,
            replace_with,
            replace_template,
            is_regex,
            occurrence,
            apply_to,
        } => {
            let Some(matcher) = matcher else {
                return;
            };
            let mut rendered_repl = String::new();
            let effective_repl: &str = if let Some(tpl) = replace_template {
                let ctx = env.tag_ctx(stem, ext);
                tpl.render_into(&ctx, &mut rendered_repl);
                &rendered_repl
            } else {
                replace_with.as_str()
            };
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_replace(src, matcher, effective_repl, *is_regex, *occurrence, out);
            });
        }
        CompiledMethod::Remove {
            start,
            count,
            backwards,
            apply_to,
        } => {
            if *count == 0 {
                return;
            }
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_remove(src, *start, *count, *backwards, out);
            });
        }
        CompiledMethod::RemovePattern { matcher, apply_to } => {
            let Some(matcher) = matcher else {
                return;
            };
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_replace(src, matcher, "", false, ReplaceOccurrence::All, out);
            });
        }
        CompiledMethod::Add {
            template,
            position,
            backwards,
            apply_to,
        } => {
            let mut rendered = String::new();
            {
                let ctx = env.tag_ctx(stem, ext);
                template.render_into(&ctx, &mut rendered);
            }
            if rendered.is_empty() {
                return;
            }
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_add(src, &rendered, *position, *backwards, out);
            });
        }
        CompiledMethod::NewCase { mode, apply_to } => {
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_case(src, *mode, out);
            });
        }
        CompiledMethod::Trim {
            mode,
            chars,
            apply_to,
        } => {
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_trim(src, *mode, chars, out);
            });
        }
        CompiledMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => {
            let seq_idx = match mode {
                RenumberMode::Sequential { reset_per_dir, .. } => {
                    if *reset_per_dir {
                        env.dir_seq_index
                    } else {
                        env.global_seq_index
                    }
                }
                RenumberMode::Relative { .. } => 0,
            };
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_renumber(src, *number_index, *mode, *zero_pad, seq_idx, out);
            });
        }
        CompiledMethod::Move {
            start,
            count,
            dest,
            backwards_src,
            backwards_dest,
            apply_to,
        } => {
            if *count == 0 {
                return;
            }
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                apply_move(
                    src,
                    *start,
                    *count,
                    *dest,
                    *backwards_src,
                    *backwards_dest,
                    out,
                );
            });
        }
        CompiledMethod::ListReplace {
            pairs,
            is_regex,
            apply_to,
        } => {
            if pairs.is_empty() {
                return;
            }
            let mut rendered_repls: Vec<Option<String>> = Vec::with_capacity(pairs.len());
            for (_, _, tpl_opt) in pairs {
                if let Some(tpl) = tpl_opt {
                    let mut buf = String::new();
                    let ctx = env.tag_ctx(stem, ext);
                    tpl.render_into(&ctx, &mut buf);
                    rendered_repls.push(Some(buf));
                } else {
                    rendered_repls.push(None);
                }
            }
            apply_to_scope(*apply_to, is_dir, stem, ext, full_buf, scratch, |src, out| {
                let mut cur = String::from(src);
                let mut next = String::with_capacity(src.len());
                for ((matcher, repl, _), rendered_opt) in pairs.iter().zip(rendered_repls.iter()) {
                    let eff = rendered_opt.as_deref().unwrap_or(repl.as_str());
                    next.clear();
                    apply_replace(&cur, matcher, eff, *is_regex, ReplaceOccurrence::All, &mut next);
                    std::mem::swap(&mut cur, &mut next);
                }
                out.push_str(&cur);
            });
        }
        CompiledMethod::NameList { lines, apply_to } => {
            let Some(raw_line) = lines.get(env.global_seq_index) else {
                return;
            };
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                return;
            }
            match apply_to {
                ApplyTo::Name => {
                    stem.clear();
                    stem.push_str(trimmed);
                }
                ApplyTo::Extension => {
                    if !is_dir {
                        ext.clear();
                        ext.push_str(trimmed.trim_start_matches('.'));
                    }
                }
                ApplyTo::NameAndExtension => {
                    let (new_stem, new_ext) = split_stem_ext(trimmed, is_dir);
                    stem.clear();
                    stem.push_str(new_stem);
                    ext.clear();
                    ext.push_str(new_ext);
                }
            }
        }
    }
}

fn apply_replace(
    src: &str,
    matcher: &CompiledReplaceMatcher,
    replace_with: &str,
    is_regex: bool,
    occurrence: ReplaceOccurrence,
    out: &mut String,
) {
    match matcher {
        CompiledReplaceMatcher::LiteralSensitive(needle) => match occurrence {
            ReplaceOccurrence::All => {
                let mut last = 0;
                for (idx, _) in src.match_indices(needle.as_str()) {
                    out.push_str(&src[last..idx]);
                    out.push_str(replace_with);
                    last = idx + needle.len();
                }
                out.push_str(&src[last..]);
            }
            ReplaceOccurrence::First => {
                if let Some(idx) = src.find(needle.as_str()) {
                    out.push_str(&src[..idx]);
                    out.push_str(replace_with);
                    out.push_str(&src[idx + needle.len()..]);
                } else {
                    out.push_str(src);
                }
            }
            ReplaceOccurrence::Last => {
                if let Some(idx) = src.rfind(needle.as_str()) {
                    out.push_str(&src[..idx]);
                    out.push_str(replace_with);
                    out.push_str(&src[idx + needle.len()..]);
                } else {
                    out.push_str(src);
                }
            }
        },
        CompiledReplaceMatcher::Regex(re) => {
            if is_regex {
                apply_regex_replace(src, re, replace_with, occurrence, out);
            } else {
                // Non-regex (Plain case-insensitive or Wildcard): no $1 expansion, and skip
                // trailing zero-length match after a non-empty match so `*` -> `zip` yields `zip`!
                match occurrence {
                    ReplaceOccurrence::All => {
                        let mut last_end = 0usize;
                        let mut prev_was_non_empty = false;
                        for m in re.find_iter(src) {
                            if m.start() == m.end() && prev_was_non_empty && m.start() == last_end {
                                prev_was_non_empty = false;
                                continue;
                            }
                            out.push_str(&src[last_end..m.start()]);
                            out.push_str(replace_with);
                            prev_was_non_empty = m.end() > m.start();
                            last_end = m.end();
                        }
                        out.push_str(&src[last_end..]);
                    }
                    ReplaceOccurrence::First => {
                        if let Some(m) = re.find(src) {
                            out.push_str(&src[..m.start()]);
                            out.push_str(replace_with);
                            out.push_str(&src[m.end()..]);
                        } else {
                            out.push_str(src);
                        }
                    }
                    ReplaceOccurrence::Last => {
                        if let Some(last_m) = re.find_iter(src).last() {
                            out.push_str(&src[..last_m.start()]);
                            out.push_str(replace_with);
                            out.push_str(&src[last_m.end()..]);
                        } else {
                            out.push_str(src);
                        }
                    }
                }
            }
        }
    }
}

fn apply_remove(src: &str, start: usize, count: usize, backwards: bool, out: &mut String) {
    let total = src.chars().count();
    if total == 0 || count == 0 {
        out.push_str(src);
        return;
    }
    let start_1 = start.max(1);
    let (remove_start, remove_end) = if !backwards {
        let s = start_1 - 1;
        if s >= total {
            out.push_str(src);
            return;
        }
        (s, (s + count).min(total))
    } else {
        // Backwards 1-based: start=1 means the last character is the right edge of the removed slice.
        if start_1 > total {
            out.push_str(src);
            return;
        }
        let end_excl = total - (start_1 - 1);
        let s = end_excl.saturating_sub(count);
        (s, end_excl)
    };

    for (idx, ch) in src.chars().enumerate() {
        if idx < remove_start || idx >= remove_end {
            out.push(ch);
        }
    }
}

fn apply_add(src: &str, insert: &str, position: usize, backwards: bool, out: &mut String) {
    let total = src.chars().count();
    let insert_at = if !backwards {
        position.min(total)
    } else {
        total.saturating_sub(position)
    };

    let mut inserted = false;
    for (idx, ch) in src.chars().enumerate() {
        if idx == insert_at {
            out.push_str(insert);
            inserted = true;
        }
        out.push(ch);
    }
    if !inserted {
        out.push_str(insert);
    }
}

fn apply_case(src: &str, mode: CaseMode, out: &mut String) {
    match mode {
        CaseMode::Lower => {
            if src.is_ascii() {
                for b in src.bytes() {
                    out.push(b.to_ascii_lowercase() as char);
                }
            } else {
                for ch in src.chars() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        }
        CaseMode::Upper => {
            if src.is_ascii() {
                for b in src.bytes() {
                    out.push(b.to_ascii_uppercase() as char);
                }
            } else {
                for ch in src.chars() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                }
            }
        }
        CaseMode::Title => {
            let mut at_word_start = true;
            for ch in src.chars() {
                if ch.is_alphanumeric() {
                    if at_word_start {
                        for uc in ch.to_uppercase() {
                            out.push(uc);
                        }
                        at_word_start = false;
                    } else {
                        for lc in ch.to_lowercase() {
                            out.push(lc);
                        }
                    }
                } else {
                    out.push(ch);
                    at_word_start = true;
                }
            }
        }
        CaseMode::Sentence => {
            let mut capitalized = false;
            for ch in src.chars() {
                if !capitalized && ch.is_alphabetic() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                    capitalized = true;
                } else {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                }
            }
        }
        CaseMode::Invert => {
            for ch in src.chars() {
                if ch.is_uppercase() {
                    for lc in ch.to_lowercase() {
                        out.push(lc);
                    }
                } else if ch.is_lowercase() {
                    for uc in ch.to_uppercase() {
                        out.push(uc);
                    }
                } else {
                    out.push(ch);
                }
            }
        }
    }
}

fn apply_trim(src: &str, mode: TrimMode, chars: &str, out: &mut String) {
    let trimmed = if chars.is_empty() {
        match mode {
            TrimMode::Start => src.trim_start(),
            TrimMode::End => src.trim_end(),
            TrimMode::Both => src.trim(),
        }
    } else {
        let pred = |c: char| chars.contains(c);
        match mode {
            TrimMode::Start => src.trim_start_matches(pred),
            TrimMode::End => src.trim_end_matches(pred),
            TrimMode::Both => src.trim_matches(pred),
        }
    };
    out.push_str(trimmed);
}

fn apply_renumber(
    src: &str,
    number_index: i32,
    mode: RenumberMode,
    zero_pad: usize,
    seq_idx: usize,
    out: &mut String,
) {
    use std::fmt::Write as _;

    // Collect byte spans of all contiguous ASCII digit runs.
    let bytes = src.as_bytes();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            spans.push((start, i));
        } else {
            i += 1;
        }
    }

    if spans.is_empty() {
        out.push_str(src);
        return;
    }

    let target_span_idx: Option<usize> = if number_index == 0 {
        None // Replace ALL digit runs
    } else if number_index > 0 {
        let idx = (number_index - 1) as usize;
        if idx >= spans.len() {
            out.push_str(src);
            return;
        }
        Some(idx)
    } else {
        let from_end = number_index.unsigned_abs() as usize;
        if from_end > spans.len() {
            out.push_str(src);
            return;
        }
        Some(spans.len() - from_end)
    };

    let mut cursor = 0usize;
    for (span_idx, &(s, e)) in spans.iter().enumerate() {
        let should_replace = match target_span_idx {
            None => true,
            Some(target) => span_idx == target,
        };
        if !should_replace {
            continue;
        }
        out.push_str(&src[cursor..s]);
        let new_val: i64 = match mode {
            RenumberMode::Relative { offset } => {
                let orig = src[s..e].parse::<i64>().unwrap_or(0);
                orig.saturating_add(offset).max(0)
            }
            RenumberMode::Sequential { start, step, .. } => {
                start.saturating_add(step.saturating_mul(seq_idx as i64))
            }
        };

        let width = if zero_pad > 0 { zero_pad } else { 1 };
        if new_val < 0 {
            let _ = write!(out, "-{:0w$}", new_val.unsigned_abs(), w = width);
        } else {
            let _ = write!(out, "{:0w$}", new_val, w = width);
        }
        cursor = e;
    }
    out.push_str(&src[cursor..]);
}

fn apply_move(
    src: &str,
    start: usize,
    count: usize,
    dest: usize,
    backwards_src: bool,
    backwards_dest: bool,
    out: &mut String,
) {
    let chars: Vec<char> = src.chars().collect();
    let total = chars.len();
    if total == 0 || count == 0 {
        out.push_str(src);
        return;
    }

    let start_1 = start.max(1);
    let (s, e) = if !backwards_src {
        let s = start_1 - 1;
        if s >= total {
            out.push_str(src);
            return;
        }
        (s, (s + count).min(total))
    } else {
        if start_1 > total {
            out.push_str(src);
            return;
        }
        let end_excl = total - (start_1 - 1);
        let s = end_excl.saturating_sub(count);
        (s, end_excl)
    };

    let moved = &chars[s..e];
    let mut remainder = Vec::with_capacity(total - moved.len());
    remainder.extend_from_slice(&chars[..s]);
    remainder.extend_from_slice(&chars[e..]);

    let insert_at = if !backwards_dest {
        dest.min(remainder.len())
    } else {
        remainder.len().saturating_sub(dest)
    };

    for &ch in &remainder[..insert_at] {
        out.push(ch);
    }
    for &ch in moved {
        out.push(ch);
    }
    for &ch in &remainder[insert_at..] {
        out.push(ch);
    }
}
