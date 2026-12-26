//! Stackable Advanced Renamer compatible renaming pipeline with pre-compiled regex/templates,
//! per-method conditions, dynamic output folder tags, timestamp rules, and reusable scratch buffers
//! for sub-50ms recalculation on 50,000 files.

mod compile;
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
use crate::core::model::{DirPool, ErrorCode, FileEntry, PreviewResult, RowStatus};
use crate::core::tags::{TagRequirements, TagTemplate};
use crate::core::util::time_entropy_u64;
use compile::{
    CompiledAddSpec, CompiledCondition, CompiledListReplaceSpec, CompiledMethod, CompiledMoveSpec,
    CompiledNode, CompiledRemoveSpec, CompiledRenumberSpec, CompiledReplaceMatcher,
    CompiledReplaceSpec, compile_condition, compile_method,
};
use eval::{
    EvalBuffers, EvalEnv, SequenceTracker, apply_compiled_method, compose_full_name,
    condition_matches, load_lazy_metadata, load_timestamps,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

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
            rand_seed: time_entropy_u64(0x5A17_9E37_79B9_7F4A, 0xA076_1D64_78BD_642F),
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
        let (dynamic_dir_tpl, req) = self.prepare_eval_requirements(opts.dynamic_target_dir);
        let has_overrides = opts.manual_overrides.is_some_and(|m| !m.is_empty());
        if self.nodes.is_empty() && !has_overrides && dynamic_dir_tpl.is_none() {
            return Some(vec![PreviewResult::default(); entries.len()]);
        }

        let now_dt = req.needs_now.then(chrono::Local::now);
        let mut results = Vec::with_capacity(entries.len());
        let mut bufs = EvalBuffers::new();
        let mut seq_tracker = SequenceTracker::new(opts.pair_renaming, entries.len());

        let has_disk_io = req.needs_exif || req.needs_audio || req.needs_hash;
        for (i, entry) in entries.iter().enumerate() {
            if is_cancelled(i, has_disk_io, opts.cancel_gen) {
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
            results.push(self.evaluate_single_entry(
                &eval_env,
                &mut bufs,
                opts.manual_overrides,
                dynamic_dir_tpl.as_ref(),
            ));
        }

        Some(results)
    }

    fn prepare_eval_requirements(
        &self,
        dynamic_target_dir: Option<&str>,
    ) -> (Option<TagTemplate>, TagRequirements) {
        let dynamic_dir_tpl = dynamic_target_dir
            .filter(|s| s.contains('<'))
            .map(TagTemplate::parse)
            .filter(TagTemplate::has_tags);

        let mut req = self.requirements;
        if let Some(tpl) = &dynamic_dir_tpl {
            req.merge(tpl.requirements());
        }
        (dynamic_dir_tpl, req)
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
        tpl.render_target_dir_with_bufs(
            &ctx,
            &mut bufs.aux,
            &mut bufs.tag_scratch,
            &mut bufs.scratch,
        );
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

#[inline]
fn is_cancelled(index: usize, has_disk_io: bool, cancel_gen: Option<(&AtomicU64, u64)>) -> bool {
    (has_disk_io || index.trailing_zeros() >= 10)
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
