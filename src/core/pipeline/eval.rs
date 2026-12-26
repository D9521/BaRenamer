//! Per-entry evaluation state, sequence tracking, condition guards, and compiled method dispatch.

use super::pro_transforms::{apply_clean, resolve_timestamp_secs};
use super::transforms::{
    apply_add, apply_case, apply_move, apply_remove, apply_renumber, apply_replace, apply_trim,
};
use super::{
    CompiledAddSpec, CompiledCondition, CompiledListReplaceSpec, CompiledMethod, CompiledMoveSpec,
    CompiledRemoveSpec, CompiledRenumberSpec, CompiledReplaceSpec,
};
use crate::core::csv_io::CsvTable;
use crate::core::metadata::{LazyMeta, MetadataCache};
use crate::core::model::{ApplyTo, DirPool, FileEntry, split_stem_ext};
use crate::core::pipeline::{RenumberMode, ReplaceOccurrence, TimestampMode, TimestampTarget};
use crate::core::tags::{TagContext, TagRequirements, TagTemplate, unix_secs_to_local};
use crate::core::util::to_lowercase_fast;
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
            let stem_key = to_lowercase_fast(entry.stem());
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
    pub(super) aux: String,
    pub(super) tag_scratch: String,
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
            aux: String::with_capacity(64),
            tag_scratch: String::with_capacity(32),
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
                to_lowercase_fast(&entry.name).contains(needle.as_str())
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
    use CompiledMethod as C;
    let is_dir = env.entry.is_dir();
    match method {
        C::NewName { template, apply_to } => apply_new_name(template, *apply_to, is_dir, env, bufs),
        C::Replace(spec) => apply_replace_method(spec, is_dir, env, bufs),
        C::Add(spec) => apply_add_method(spec, is_dir, env, bufs),
        C::ListReplace(spec) => apply_list_replace(spec, env, bufs),
        C::Remove(spec) => apply_remove_method(spec, is_dir, bufs),
        C::RemovePattern { matcher, apply_to } => {
            apply_remove_pattern_method(matcher.as_ref(), *apply_to, is_dir, bufs);
        }
        C::NewCase { mode, apply_to } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| apply_case(src, *mode, out));
        }
        C::Trim {
            mode,
            chars,
            apply_to,
        } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_trim(src, *mode, chars, out);
            });
        }
        C::Clean { options, apply_to } => {
            bufs.apply_to_scope(*apply_to, is_dir, |src, out| {
                apply_clean(src, *options, out);
            });
        }
        C::Renumber(spec) => apply_renumber_method(spec, is_dir, env, bufs),
        C::Move(spec) => apply_move_method(spec, is_dir, bufs),
        C::NameList { lines, apply_to } => {
            apply_name_list(lines, *apply_to, is_dir, env.global_seq_index, bufs);
        }
        C::Timestamp { target, mode } => apply_timestamp_method(*target, mode, env, bufs),
    }
}

fn apply_remove_method(spec: &CompiledRemoveSpec, is_dir: bool, bufs: &mut EvalBuffers) {
    if spec.count == 0 {
        return;
    }
    bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
        apply_remove(src, spec.start, spec.count, spec.backwards, out);
    });
}

fn apply_remove_pattern_method(
    matcher: Option<&super::CompiledReplaceMatcher>,
    apply_to: ApplyTo,
    is_dir: bool,
    bufs: &mut EvalBuffers,
) {
    let Some(m) = matcher else { return };
    bufs.apply_to_scope(apply_to, is_dir, |src, out| {
        apply_replace(src, m, "", false, ReplaceOccurrence::All, out);
    });
}

fn apply_renumber_method(
    spec: &CompiledRenumberSpec,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    let seq_idx = renumber_seq_index(spec.mode, env);
    bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
        apply_renumber(
            src,
            spec.number_index,
            spec.mode,
            spec.zero_pad,
            seq_idx,
            out,
        );
    });
}

fn apply_move_method(spec: &CompiledMoveSpec, is_dir: bool, bufs: &mut EvalBuffers) {
    if spec.count == 0 {
        return;
    }
    bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
        apply_move(
            src,
            spec.start,
            spec.count,
            spec.dest,
            spec.backwards_src,
            spec.backwards_dest,
            out,
        );
    });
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

fn apply_replace_method(
    spec: &CompiledReplaceSpec,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    let Some(matcher) = spec.matcher.as_ref() else {
        return;
    };
    if let Some(tpl) = spec.replace_template.as_ref() {
        bufs.aux.clear();
        let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
        tpl.render_into(&ctx, &mut bufs.aux);
        let rendered = std::mem::take(&mut bufs.aux);
        bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
            apply_replace(src, matcher, &rendered, spec.is_regex, spec.occurrence, out);
        });
        bufs.aux = rendered;
    } else {
        bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
            apply_replace(
                src,
                matcher,
                &spec.replace_with,
                spec.is_regex,
                spec.occurrence,
                out,
            );
        });
    }
}

fn apply_add_method(
    spec: &CompiledAddSpec,
    is_dir: bool,
    env: &EvalEnv<'_>,
    bufs: &mut EvalBuffers,
) {
    bufs.aux.clear();
    let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
    spec.template.render_into(&ctx, &mut bufs.aux);
    if bufs.aux.is_empty() {
        return;
    }
    let rendered = std::mem::take(&mut bufs.aux);
    bufs.apply_to_scope(spec.apply_to, is_dir, |src, out| {
        apply_add(src, &rendered, spec.position, spec.backwards, out);
    });
    bufs.aux = rendered;
}

fn apply_list_replace(spec: &CompiledListReplaceSpec, env: &EvalEnv<'_>, bufs: &mut EvalBuffers) {
    if spec.pairs.is_empty() {
        return;
    }
    let rendered_repls: Vec<Option<String>> = if spec.has_any_tag {
        let ctx = env.tag_ctx(&bufs.stem, &bufs.ext);
        spec.pairs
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

    bufs.apply_to_scope(spec.apply_to, env.entry.is_dir(), |src, out| {
        let mut cur = String::from(src);
        let mut next = String::with_capacity(src.len());
        for (idx, pair) in spec.pairs.iter().enumerate() {
            let eff = rendered_repls
                .get(idx)
                .and_then(Option::as_deref)
                .unwrap_or(pair.replace_with.as_str());
            next.clear();
            apply_replace(
                &cur,
                &pair.matcher,
                eff,
                spec.is_regex,
                ReplaceOccurrence::All,
                &mut next,
            );
            std::mem::swap(&mut cur, &mut next);
        }
        out.push_str(&cur);
    });
}
