//! Per-entry evaluation state, sequence tracking, condition guards, and compiled method dispatch.

use super::pro_transforms::{apply_clean, resolve_timestamp_secs};
use super::transforms::{
    apply_add, apply_case, apply_move, apply_remove, apply_renumber, apply_replace, apply_trim,
};
use super::{CompiledCondition, CompiledMethod, CompiledPair, CompiledReplaceMatcher};
use crate::core::csv_io::CsvTable;
use crate::core::metadata::{LazyMeta, MetadataCache};
use crate::core::model::{ApplyTo, DirPool, FileEntry, split_stem_ext};
use crate::core::pipeline::{RenumberMode, ReplaceOccurrence, TimestampMode, TimestampTarget};
use crate::core::tags::{TagContext, TagRequirements, TagTemplate, unix_secs_to_local};
use std::collections::HashMap;

pub(super) struct SequenceTracker {
    pair_renaming: bool,
    global_seq: usize,
    dir_counters: HashMap<u32, usize>,
    pair_seq_map: HashMap<(u32, String), (usize, usize)>,
}

impl SequenceTracker {
    pub(super) fn new(pair_renaming: bool, capacity: usize) -> Self {
        Self {
            pair_renaming,
            global_seq: 0,
            dir_counters: HashMap::new(),
            pair_seq_map: if pair_renaming {
                HashMap::with_capacity(capacity)
            } else {
                HashMap::new()
            },
        }
    }

    pub(super) fn next_for(&mut self, entry: &FileEntry) -> (usize, usize) {
        if self.pair_renaming && !entry.is_dir() {
            let stem_key = if entry.stem().is_ascii() {
                entry.stem().to_ascii_lowercase()
            } else {
                entry.stem().to_lowercase()
            };
            return *self
                .pair_seq_map
                .entry((entry.dir_id, stem_key))
                .or_insert_with(|| {
                    let dir_c = self.dir_counters.entry(entry.dir_id).or_insert(0);
                    let ds = *dir_c;
                    *dir_c += 1;
                    let gs = self.global_seq;
                    self.global_seq += 1;
                    (gs, ds)
                });
        }
        let dir_c = self.dir_counters.entry(entry.dir_id).or_insert(0);
        let ds = *dir_c;
        *dir_c += 1;
        let gs = self.global_seq;
        self.global_seq += 1;
        (gs, ds)
    }
}

pub(super) struct EvalBuffers {
    pub(super) stem: String,
    pub(super) ext: String,
    pub(super) full: String,
    pub(super) scratch: String,
    pub(super) new_modified_secs: Option<i64>,
    pub(super) new_created_secs: Option<i64>,
}

impl EvalBuffers {
    pub(super) fn new() -> Self {
        Self {
            stem: String::with_capacity(128),
            ext: String::with_capacity(32),
            full: String::with_capacity(160),
            scratch: String::with_capacity(160),
            new_modified_secs: None,
            new_created_secs: None,
        }
    }

    pub(super) fn reset_for(&mut self, entry: &FileEntry) {
        self.stem.clear();
        self.stem.push_str(entry.stem());
        self.ext.clear();
        self.ext.push_str(entry.ext());
        self.new_modified_secs = None;
        self.new_created_secs = None;
    }

    fn apply_to_scope<F>(&mut self, apply_to: ApplyTo, is_dir: bool, mut transform: F)
    where
        F: FnMut(&str, &mut String),
    {
        match apply_to {
            ApplyTo::Name => {
                self.scratch.clear();
                transform(&self.stem, &mut self.scratch);
                std::mem::swap(&mut self.stem, &mut self.scratch);
            }
            ApplyTo::Extension => {
                if !is_dir {
                    self.scratch.clear();
                    transform(&self.ext, &mut self.scratch);
                    std::mem::swap(&mut self.ext, &mut self.scratch);
                }
            }
            ApplyTo::NameAndExtension => {
                compose_full_name(&self.stem, &self.ext, is_dir, &mut self.full);
                self.scratch.clear();
                transform(&self.full, &mut self.scratch);
                let (new_stem, new_ext) = split_stem_ext(&self.scratch, is_dir);
                self.stem.clear();
                self.stem.push_str(new_stem);
                self.ext.clear();
                self.ext.push_str(new_ext);
            }
        }
    }

    fn assign_to_scope(&mut self, apply_to: ApplyTo, is_dir: bool, value: &str) {
        match apply_to {
            ApplyTo::Name => {
                self.stem.clear();
                self.stem.push_str(value);
            }
            ApplyTo::Extension => {
                if !is_dir {
                    self.ext.clear();
                    self.ext.push_str(value.trim_start_matches('.'));
                }
            }
            ApplyTo::NameAndExtension => {
                let (new_stem, new_ext) = split_stem_ext(value, is_dir);
                self.stem.clear();
                self.stem.push_str(new_stem);
                self.ext.clear();
                self.ext.push_str(new_ext);
            }
        }
    }
}

pub(super) struct EvalEnv<'a> {
    pub(super) entry: &'a FileEntry,
    pub(super) dirs: &'a DirPool,
    pub(super) global_seq_index: usize,
    pub(super) dir_seq_index: usize,
    pub(super) meta: Option<&'a LazyMeta>,
    pub(super) modified_dt: Option<chrono::DateTime<chrono::Local>>,
    pub(super) created_dt: Option<chrono::DateTime<chrono::Local>>,
    pub(super) now_dt: Option<chrono::DateTime<chrono::Local>>,
    pub(super) csv_table: Option<&'a CsvTable>,
    pub(super) rand_seed: u64,
}

impl EvalEnv<'_> {
    #[inline]
    pub(super) fn tag_ctx<'b>(
        &'b self,
        current_stem: &'b str,
        current_ext: &'b str,
    ) -> TagContext<'b> {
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
            now_dt: self.now_dt,
            csv_table: self.csv_table,
            rand_seed: self.rand_seed,
        }
    }
}

pub(super) fn condition_matches(cond: &CompiledCondition, entry: &FileEntry) -> bool {
    match cond {
        CompiledCondition::Always => true,
        CompiledCondition::NameContains {
            needle,
            case_sensitive,
            negate,
        } => {
            let matched = if *case_sensitive {
                entry.name.contains(needle.as_str())
            } else {
                entry.name.to_lowercase().contains(needle.as_str())
            };
            if *negate { !matched } else { matched }
        }
        CompiledCondition::NameRegex(re) => re.is_match(&entry.name),
        CompiledCondition::ExtEquals(exts) => {
            !entry.is_dir() && exts.iter().any(|e| entry.ext().eq_ignore_ascii_case(e))
        }
        CompiledCondition::FilesOnly => !entry.is_dir(),
        CompiledCondition::DirsOnly => entry.is_dir(),
    }
}

pub(super) fn load_lazy_metadata<'a>(
    req: TagRequirements,
    entry: &FileEntry,
    dirs: &DirPool,
    meta_cache: &'a mut MetadataCache,
) -> Option<&'a LazyMeta> {
    if !req.needs_exif && !req.needs_audio && !req.needs_hash {
        return None;
    }
    let full_path = entry.full_path(dirs);
    if req.needs_exif {
        meta_cache.ensure_exif(entry.id, &full_path);
    }
    if req.needs_audio {
        meta_cache.ensure_audio(entry.id, &full_path);
    }
    if req.needs_hash && !entry.is_dir() {
        meta_cache.ensure_hash(entry.id, &full_path);
    }
    meta_cache.get_cached(entry.id)
}

pub(super) fn load_timestamps(
    req: TagRequirements,
    entry: &FileEntry,
) -> (
    Option<chrono::DateTime<chrono::Local>>,
    Option<chrono::DateTime<chrono::Local>>,
) {
    if req.needs_time {
        (
            unix_secs_to_local(entry.modified_secs),
            unix_secs_to_local(entry.created_secs),
        )
    } else {
        (None, None)
    }
}

pub(super) fn compose_full_name(stem: &str, ext: &str, is_dir: bool, out: &mut String) {
    out.clear();
    out.push_str(stem);
    let clean_ext = ext.trim_start_matches('.');
    if !is_dir && !clean_ext.is_empty() {
        out.push('.');
        out.push_str(clean_ext);
    }
}

pub(super) fn apply_compiled_method(
    method: &CompiledMethod,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    let is_dir = env.entry.is_dir();
    match method {
        CompiledMethod::NewName { template, apply_to } => {
            apply_new_name(template, *apply_to, is_dir, env, bufs);
        }
        CompiledMethod::Replace {
            matcher,
            replace_with,
            replace_template,
            is_regex,
            occurrence,
            apply_to,
        } => {
            apply_replace_method(
                matcher.as_ref(),
                replace_with,
                replace_template.as_ref(),
                *is_regex,
                *occurrence,
                *apply_to,
                is_dir,
                env,
                bufs,
            );
        }
        CompiledMethod::Add {
            template,
            position,
            backwards,
            apply_to,
        } => {
            apply_add_method(
                template, *position, *backwards, *apply_to, is_dir, env, bufs,
            );
        }
        CompiledMethod::ListReplace {
            pairs,
            has_any_tag,
            is_regex,
            apply_to,
        } => apply_list_replace(pairs, *has_any_tag, *is_regex, *apply_to, env, bufs),
        other => apply_simple_method(other, is_dir, env, bufs),
    }
}

fn apply_simple_method(
    method: &CompiledMethod,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    match method {
        CompiledMethod::Remove {
            start,
            count,
            backwards,
            apply_to,
        } if *count > 0 => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_remove(src, *start, *count, *backwards, out);
            });
        }
        CompiledMethod::RemovePattern {
            matcher: Some(matcher),
            apply_to,
        } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_replace(src, matcher, "", false, ReplaceOccurrence::All, out);
            });
        }
        CompiledMethod::NewCase { mode, apply_to } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| apply_case(src, *mode, out));
        }
        CompiledMethod::Trim {
            mode,
            chars,
            apply_to,
        } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_trim(src, *mode, chars, out);
            });
        }
        CompiledMethod::Clean { options, apply_to } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_clean(src, *options, out);
            });
        }
        other => apply_structural_method(other, is_dir, env, bufs),
    }
}

fn apply_structural_method(
    method: &CompiledMethod,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    match method {
        CompiledMethod::Renumber {
            number_index,
            mode,
            zero_pad,
            apply_to,
        } => {
            let seq_idx = renumber_seq_index(*mode, env);
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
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
        } if *count > 0 => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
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
        CompiledMethod::NameList { lines, apply_to } => {
            apply_name_list(lines, *apply_to, is_dir, env.global_seq_index, bufs);
        }
        CompiledMethod::Timestamp { target, mode } => {
            apply_timestamp_method(*target, mode, env, bufs);
        }
        _ => {}
    }
}

fn apply_timestamp_method(
    target: TimestampTarget,
    mode: &TimestampMode,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    if matches!(target, TimestampTarget::Modified | TimestampTarget::Both) {
        let base = bufs.new_modified_secs.unwrap_or(env.entry.modified_secs);
        if let Some(ts) = resolve_timestamp_secs(mode, base, &bufs.stem, env.meta) {
            bufs.new_modified_secs = Some(ts);
        }
    }
    if matches!(target, TimestampTarget::Created | TimestampTarget::Both) {
        let base = bufs.new_created_secs.unwrap_or(env.entry.created_secs);
        if let Some(ts) = resolve_timestamp_secs(mode, base, &bufs.stem, env.meta) {
            bufs.new_created_secs = Some(ts);
        }
    }
}

fn renumber_seq_index(mode: RenumberMode, env: &EvalEnv<'_>) -> usize {
    match mode {
        RenumberMode::Sequential {
            reset_per_dir: true,
            ..
        } => env.dir_seq_index,
        RenumberMode::Sequential {
            reset_per_dir: false,
            ..
        } => env.global_seq_index,
        RenumberMode::Relative { .. } => 0,
    }
}

fn apply_name_list(
    lines: &[String],
    apply_to: ApplyTo,
    is_dir: bool,
    seq_index: usize,
    bufs: &mut EvalBuffers,
) {
    if let Some(trimmed) = lines
        .get(seq_index)
        .map(|l| l.trim())
        .filter(|t| !t.is_empty())
    {
        bufs.assign_to_scope(apply_to, is_dir, trimmed);
    }
}

fn apply_new_name(
    template: &TagTemplate,
    apply_to: ApplyTo,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    bufs.scratch.clear();
    let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
    template.render_into(&ctx, &mut bufs.scratch);
    let rendered = std::mem::take(&mut bufs.scratch);
    bufs.assign_to_scope(apply_to, is_dir, &rendered);
    bufs.scratch = rendered;
}

#[expect(
    clippy::too_many_arguments,
    reason = "private method helper separating Replace evaluation from dispatch table"
)]
fn apply_replace_method(
    matcher: Option<&CompiledReplaceMatcher>,
    replace_with: &str,
    replace_template: Option<&TagTemplate>,
    is_regex: bool,
    occurrence: ReplaceOccurrence,
    apply_to: ApplyTo,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    let Some(matcher) = matcher else { return };
    let mut rendered_repl = String::new();
    let effective_repl = if let Some(tpl) = replace_template {
        let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
        tpl.render_into(&ctx, &mut rendered_repl);
        rendered_repl.as_str()
    } else {
        replace_with
    };
    bufs.apply_to_scope(apply_to, is_dir, |src, out| {
        apply_replace(src, matcher, effective_repl, is_regex, occurrence, out);
    });
}

fn apply_add_method(
    template: &TagTemplate,
    position: usize,
    backwards: bool,
    apply_to: ApplyTo,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    let mut rendered = String::new();
    let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
    template.render_into(&ctx, &mut rendered);
    if rendered.is_empty() {
        return;
    }
    bufs.apply_to_scope(apply_to, is_dir, |src, out| {
        apply_add(src, &rendered, position, backwards, out);
    });
}

fn apply_list_replace(
    pairs: &[CompiledPair],
    has_any_tag: bool,
    is_regex: bool,
    apply_to: ApplyTo,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    if pairs.is_empty() {
        return;
    }
    let rendered_repls: Vec<Option<String>> = if has_any_tag {
        let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
        pairs
            .iter()
            .map(|p| {
                p.replace_template.as_ref().map(|tpl| {
                    let mut buf = String::new();
                    tpl.render_into(&ctx, &mut buf);
                    buf
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    bufs.apply_to_scope(apply_to, env.entry.is_dir(), |src, out| {
        let mut cur = String::from(src);
        let mut next = String::with_capacity(src.len());
        for (idx, pair) in pairs.iter().enumerate() {
            let eff = rendered_repls
                .get(idx)
                .and_then(Option::as_deref)
                .unwrap_or(pair.replace_with.as_str());
            next.clear();
            apply_replace(
                &cur,
                &pair.matcher,
                eff,
                is_regex,
                ReplaceOccurrence::All,
                &mut next,
            );
            std::mem::swap(&mut cur, &mut next);
        }
        out.push_str(&cur);
    });
}
